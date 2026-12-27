// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Framebuffer objects, renderbuffers, plane sync, blits, and readback.

use super::prelude::*;
use std::rc::Rc;

/// Runtime table so wasm-opt keeps the top-down float install out of `sync_fbo_mask`.
type InstallRgba32fTopdownFn = fn(&mut Texture, usize, usize, u32, u32, TexFormat, &Rc<Vec<f32>>);

fn install_rgba32f_topdown_copy(
    texture: &mut Texture,
    face: usize,
    level: usize,
    width: u32,
    height: u32,
    format: TexFormat,
    buf: &Rc<Vec<f32>>,
) {
    texture.upload_rgba32f_topdown(face, level, width, height, format, buf);
}

fn install_rgba32f_topdown_shared(
    texture: &mut Texture,
    face: usize,
    level: usize,
    width: u32,
    height: u32,
    format: TexFormat,
    buf: &Rc<Vec<f32>>,
) {
    texture.install_rgba32f_topdown_shared(face, level, width, height, format, Rc::clone(buf));
}

const INSTALL_RGBA32F_TOPDOWN: [InstallRgba32fTopdownFn; 2] =
    [install_rgba32f_topdown_copy, install_rgba32f_topdown_shared];

/// Runtime table so wasm-opt keeps flipped uploads out of `sync_fbo_mask`.
type UploadFlippedFn = fn(&mut Texture, usize, usize, u32, u32, &[f32]);

const UPLOAD_FLIPPED_2D: [UploadFlippedFn; 2] = [
    Texture::upload_rgba32f_flipped,
    Texture::upload_rgba16f_flipped,
];

const UPLOAD_FLIPPED_LAYER: [UploadFlippedFn; 2] = [
    Texture::upload_layer_rgba32f_flipped,
    Texture::upload_layer_rgba16f_flipped,
];

/// True when an attachment plane needs alpha/channel masking or format quantization.
fn attachment_rgba8_needs_adjust(gl_ifmt: u32) -> bool {
    gl_ifmt != 0
        && (!format_validation::gl_internal_format_has_alpha(gl_ifmt)
            || matches!(
                gl_ifmt,
                constants::RGB565
                    | constants::RGBA4
                    | constants::RGB5_A1
                    | constants::RGB10_A2
                    | constants::RGB10_A2UI
                    | constants::R11F_G11F_B10F
                    | constants::RGB9_E5
                    | constants::R8I
                    | constants::R8UI
                    | constants::R16I
                    | constants::R16UI
                    | constants::R32I
                    | constants::R32UI
                    | constants::RG8I
                    | constants::RG8UI
                    | constants::RG16I
                    | constants::RG16UI
                    | constants::RG32I
                    | constants::RG32UI
                    | constants::RGB8I
                    | constants::RGB8UI
                    | constants::RGB16I
                    | constants::RGB16UI
                    | constants::RGB32I
                    | constants::RGB32UI
                    | constants::RGBA8I
                    | constants::RGBA8UI
                    | constants::RGBA16I
                    | constants::RGBA16UI
                    | constants::RGBA32I
                    | constants::RGBA32UI
            ))
}

/// Rounds an 8-bit normalized value into a `bits`-wide field and bit-replicates back.
fn quantize_expand_u8(value: u8, bits: u32) -> u8 {
    let max = (1u32 << bits) - 1;
    let q = ((u32::from(value) * max + 127) / 255).min(max);
    if bits == 1 {
        return if q == 0 { 0 } else { 255 };
    }
    let shift = 8 - bits;
    let low_shift = (2 * bits).saturating_sub(8);
    ((q << shift) | (q >> low_shift)) as u8
}

/// Forces alpha to opaque, masks absent channels and quantizes packed formats on one RGBA8
/// attachment pixel.
fn adjust_attachment_pixel_rgba8(px: &mut [u8], gl_ifmt: u32) {
    match gl_ifmt {
        constants::R8 => {
            px[1] = 0;
            px[2] = 0;
            px[3] = 255;
        }
        constants::RG8 => {
            px[2] = 0;
            px[3] = 255;
        }
        constants::RGB8 | constants::RGB | constants::SRGB8 | constants::SRGB_EXT => {
            px[3] = 255;
        }
        constants::RGB565 => {
            px[0] = quantize_expand_u8(px[0], 5);
            px[1] = quantize_expand_u8(px[1], 6);
            px[2] = quantize_expand_u8(px[2], 5);
            px[3] = 255;
        }
        constants::RGBA4 => {
            for slot in px.iter_mut() {
                *slot = quantize_expand_u8(*slot, 4);
            }
        }
        constants::RGB5_A1 => {
            px[0] = quantize_expand_u8(px[0], 5);
            px[1] = quantize_expand_u8(px[1], 5);
            px[2] = quantize_expand_u8(px[2], 5);
            px[3] = quantize_expand_u8(px[3], 1);
        }
        _ => {
            if !format_validation::gl_internal_format_has_alpha(gl_ifmt) {
                px[3] = 255;
            }
        }
    }
}

/// Applies attachment masking and packed quantization to every RGBA8 pixel in a slice.
#[inline(never)]
fn adjust_rgba8_slice(values: &mut [u8], gl_ifmt: u32) {
    match gl_ifmt {
        constants::R8 => {
            for px in values.chunks_exact_mut(4) {
                px[1] = 0;
                px[2] = 0;
                px[3] = 255;
            }
        }
        constants::RG8 => {
            for px in values.chunks_exact_mut(4) {
                px[2] = 0;
                px[3] = 255;
            }
        }
        constants::RGB8 | constants::RGB | constants::SRGB8 | constants::SRGB_EXT => {
            for px in values.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
        constants::RGB565 => {
            for px in values.chunks_exact_mut(4) {
                px[0] = quantize_expand_u8(px[0], 5);
                px[1] = quantize_expand_u8(px[1], 6);
                px[2] = quantize_expand_u8(px[2], 5);
                px[3] = 255;
            }
        }
        constants::RGBA4 => {
            for px in values.chunks_exact_mut(4) {
                for slot in px.iter_mut() {
                    *slot = quantize_expand_u8(*slot, 4);
                }
            }
        }
        constants::RGB5_A1 => {
            for px in values.chunks_exact_mut(4) {
                px[0] = quantize_expand_u8(px[0], 5);
                px[1] = quantize_expand_u8(px[1], 5);
                px[2] = quantize_expand_u8(px[2], 5);
                px[3] = quantize_expand_u8(px[3], 1);
            }
        }
        _ => {
            if !format_validation::gl_internal_format_has_alpha(gl_ifmt) {
                for px in values.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }
    }
}

/// Quantizes one normalized f32 channel into a `bits`-wide field.
fn quantize_f32(value: f32, bits: u32) -> f32 {
    let max = ((1u32 << bits) - 1) as f32;
    (value.clamp(0.0, 1.0) * max).round() / max
}

/// Rounds a non-negative f32 to the nearest representable unsigned float with `mantissa_bits`.
fn quantize_unsigned_float(value: f32, mantissa_bits: u32) -> f32 {
    if value.is_nan() || value <= 0.0 {
        return 0.0;
    }
    let scale = (1u32 << mantissa_bits) as f32;
    let max_value = (2.0 - 1.0 / scale) * 32768.0;
    let clamped = value.min(max_value);
    let step = if clamped < 2f32.powi(-14) {
        2f32.powi(-14 - mantissa_bits as i32)
    } else {
        let exponent = (clamped.log2().floor() as i32).min(15);
        2f32.powi(exponent - mantissa_bits as i32)
    };
    ((clamped / step).round() * step).min(max_value)
}

/// Quantizes R11F_G11F_B10F as unsigned 11/11/10-bit floats and forces alpha opaque.
fn quantize_r11f_g11f_b10f(px: &mut [f32]) {
    px[0] = quantize_unsigned_float(px[0], 6);
    px[1] = quantize_unsigned_float(px[1], 6);
    px[2] = quantize_unsigned_float(px[2], 5);
    px[3] = 1.0;
}

/// Clamps one integer attachment pixel's raw 32-bit lanes, masking absent channels and alpha.
fn adjust_integer_attachment_rgba32f(px: &mut [f32], gl_ifmt: u32) -> bool {
    let channels = match gl_ifmt {
        constants::R8I
        | constants::R8UI
        | constants::R16I
        | constants::R16UI
        | constants::R32I
        | constants::R32UI => 1,
        constants::RG8I
        | constants::RG8UI
        | constants::RG16I
        | constants::RG16UI
        | constants::RG32I
        | constants::RG32UI => 2,
        constants::RGB8I
        | constants::RGB8UI
        | constants::RGB16I
        | constants::RGB16UI
        | constants::RGB32I
        | constants::RGB32UI => 3,
        constants::RGB10_A2UI
        | constants::RGBA8I
        | constants::RGBA8UI
        | constants::RGBA16I
        | constants::RGBA16UI
        | constants::RGBA32I
        | constants::RGBA32UI => 4,
        _ => return false,
    };
    for slot in px.iter_mut().take(channels) {
        let bits = slot.to_bits();
        let clamped = match gl_ifmt {
            constants::R8I | constants::RG8I | constants::RGB8I | constants::RGBA8I => {
                (bits as i32).clamp(-128, 127) as u32
            }
            constants::R8UI | constants::RG8UI | constants::RGB8UI | constants::RGBA8UI => {
                bits.min(255)
            }
            constants::R16I | constants::RG16I | constants::RGB16I | constants::RGBA16I => {
                (bits as i32).clamp(-32768, 32767) as u32
            }
            constants::R16UI | constants::RG16UI | constants::RGB16UI | constants::RGBA16UI => {
                bits.min(65535)
            }
            _ => bits,
        };
        *slot = f32::from_bits(clamped);
    }
    if gl_ifmt == constants::RGB10_A2UI {
        for slot in px.iter_mut().take(3) {
            *slot = f32::from_bits(slot.to_bits().min(1023));
        }
        px[3] = f32::from_bits(px[3].to_bits().min(3));
    }
    match channels {
        1 => {
            px[1] = f32::from_bits(0);
            px[2] = f32::from_bits(0);
            px[3] = f32::from_bits(1);
        }
        2 => {
            px[2] = f32::from_bits(0);
            px[3] = f32::from_bits(1);
        }
        3 => px[3] = f32::from_bits(1),
        _ => {}
    }
    true
}

/// Forces alpha, masks absent channels and quantizes packed/integer formats on one RGBA f32
/// attachment pixel.
fn adjust_attachment_pixel_rgba32f(px: &mut [f32], gl_ifmt: u32) {
    if adjust_integer_attachment_rgba32f(px, gl_ifmt) {
        return;
    }
    match gl_ifmt {
        constants::R16F => {
            px[0] = f16_to_f32(crate::texture::f32_to_f16(px[0]));
            px[1] = 0.0;
            px[2] = 0.0;
            px[3] = 1.0;
        }
        constants::R32F => {
            px[1] = 0.0;
            px[2] = 0.0;
            px[3] = 1.0;
        }
        constants::RG16F => {
            px[0] = f16_to_f32(crate::texture::f32_to_f16(px[0]));
            px[1] = f16_to_f32(crate::texture::f32_to_f16(px[1]));
            px[2] = 0.0;
            px[3] = 1.0;
        }
        constants::RG32F => {
            px[2] = 0.0;
            px[3] = 1.0;
        }
        constants::RGB16F => {
            for slot in px.iter_mut().take(3) {
                *slot = f16_to_f32(crate::texture::f32_to_f16(*slot));
            }
            px[3] = 1.0;
        }
        constants::RGB32F => px[3] = 1.0,
        constants::R11F_G11F_B10F => quantize_r11f_g11f_b10f(px),
        constants::RGB9_E5 => {
            for slot in px.iter_mut().take(3) {
                *slot = if slot.is_nan() { 0.0 } else { slot.max(0.0) };
            }
            px[3] = 1.0;
        }
        constants::RGB10_A2 => {
            for slot in px.iter_mut().take(3) {
                *slot = quantize_f32(*slot, 10);
            }
            px[3] = quantize_f32(px[3], 2);
        }
        constants::RGB565 => {
            px[0] = quantize_f32(px[0], 5);
            px[1] = quantize_f32(px[1], 6);
            px[2] = quantize_f32(px[2], 5);
            px[3] = 1.0;
        }
        constants::RGBA4 => {
            for slot in px.iter_mut() {
                *slot = quantize_f32(*slot, 4);
            }
        }
        constants::RGB5_A1 => {
            px[0] = quantize_f32(px[0], 5);
            px[1] = quantize_f32(px[1], 5);
            px[2] = quantize_f32(px[2], 5);
            px[3] = quantize_f32(px[3], 1);
        }
        _ => {
            if !format_validation::gl_internal_format_has_alpha(gl_ifmt) {
                px[3] = 1.0;
            }
        }
    }
}

/// Integer channel clamp rules for [`adjust_rgba32f_slice`], fixed per call.
const INT_CLAMP_RAW: u8 = 0;
const INT_CLAMP_I8: u8 = 1;
const INT_CLAMP_U8: u8 = 2;
const INT_CLAMP_I16: u8 = 3;
const INT_CLAMP_U16: u8 = 4;

/// Clamps each present integer lane and fills absent channels; `CHANNELS` and the clamp rule
/// are compile-time constants, so the pixel loop has no format dispatch.
#[inline(always)]
fn adjust_integer_slice<const CHANNELS: usize, const CLAMP: u8>(values: &mut [f32]) {
    for px in values.chunks_exact_mut(4) {
        for slot in px.iter_mut().take(CHANNELS) {
            let bits = slot.to_bits();
            let clamped = match CLAMP {
                INT_CLAMP_I8 => (bits as i32).clamp(-128, 127) as u32,
                INT_CLAMP_U8 => bits.min(255),
                INT_CLAMP_I16 => (bits as i32).clamp(-32768, 32767) as u32,
                INT_CLAMP_U16 => bits.min(65535),
                _ => bits,
            };
            *slot = f32::from_bits(clamped);
        }
        if CHANNELS < 3 {
            px[2] = f32::from_bits(0);
        }
        if CHANNELS < 2 {
            px[1] = f32::from_bits(0);
        }
        if CHANNELS < 4 {
            px[3] = f32::from_bits(1);
        }
    }
}

/// Applies attachment masking and quantization to every RGBA32F pixel, dispatching once.
#[inline(never)]
fn adjust_rgba32f_slice(values: &mut [f32], gl_ifmt: u32) {
    match gl_ifmt {
        constants::R8I => adjust_integer_slice::<1, INT_CLAMP_I8>(values),
        constants::RG8I => adjust_integer_slice::<2, INT_CLAMP_I8>(values),
        constants::RGB8I => adjust_integer_slice::<3, INT_CLAMP_I8>(values),
        constants::RGBA8I => adjust_integer_slice::<4, INT_CLAMP_I8>(values),
        constants::R8UI => adjust_integer_slice::<1, INT_CLAMP_U8>(values),
        constants::RG8UI => adjust_integer_slice::<2, INT_CLAMP_U8>(values),
        constants::RGB8UI => adjust_integer_slice::<3, INT_CLAMP_U8>(values),
        constants::RGBA8UI => adjust_integer_slice::<4, INT_CLAMP_U8>(values),
        constants::R16I => adjust_integer_slice::<1, INT_CLAMP_I16>(values),
        constants::RG16I => adjust_integer_slice::<2, INT_CLAMP_I16>(values),
        constants::RGB16I => adjust_integer_slice::<3, INT_CLAMP_I16>(values),
        constants::RGBA16I => adjust_integer_slice::<4, INT_CLAMP_I16>(values),
        constants::R16UI => adjust_integer_slice::<1, INT_CLAMP_U16>(values),
        constants::RG16UI => adjust_integer_slice::<2, INT_CLAMP_U16>(values),
        constants::RGB16UI => adjust_integer_slice::<3, INT_CLAMP_U16>(values),
        constants::RGBA16UI => adjust_integer_slice::<4, INT_CLAMP_U16>(values),
        constants::R32I | constants::R32UI => adjust_integer_slice::<1, INT_CLAMP_RAW>(values),
        constants::RG32I | constants::RG32UI => adjust_integer_slice::<2, INT_CLAMP_RAW>(values),
        constants::RGB32I | constants::RGB32UI => adjust_integer_slice::<3, INT_CLAMP_RAW>(values),
        constants::RGBA32I | constants::RGBA32UI => {
            adjust_integer_slice::<4, INT_CLAMP_RAW>(values)
        }
        constants::RGB10_A2UI => {
            for px in values.chunks_exact_mut(4) {
                for slot in px.iter_mut().take(3) {
                    *slot = f32::from_bits(slot.to_bits().min(1023));
                }
                px[3] = f32::from_bits(px[3].to_bits().min(3));
            }
        }
        constants::R16F => {
            for px in values.chunks_exact_mut(4) {
                px[0] = f16_to_f32(crate::texture::f32_to_f16(px[0]));
                px[1] = 0.0;
                px[2] = 0.0;
                px[3] = 1.0;
            }
        }
        constants::R32F => {
            for px in values.chunks_exact_mut(4) {
                px[1] = 0.0;
                px[2] = 0.0;
                px[3] = 1.0;
            }
        }
        constants::RG16F => {
            for px in values.chunks_exact_mut(4) {
                px[0] = f16_to_f32(crate::texture::f32_to_f16(px[0]));
                px[1] = f16_to_f32(crate::texture::f32_to_f16(px[1]));
                px[2] = 0.0;
                px[3] = 1.0;
            }
        }
        constants::RG32F => {
            for px in values.chunks_exact_mut(4) {
                px[2] = 0.0;
                px[3] = 1.0;
            }
        }
        constants::RGB16F => {
            for px in values.chunks_exact_mut(4) {
                for slot in px.iter_mut().take(3) {
                    *slot = f16_to_f32(crate::texture::f32_to_f16(*slot));
                }
                px[3] = 1.0;
            }
        }
        constants::RGB32F => {
            for px in values.chunks_exact_mut(4) {
                px[3] = 1.0;
            }
        }
        constants::R11F_G11F_B10F => {
            for px in values.chunks_exact_mut(4) {
                quantize_r11f_g11f_b10f(px);
            }
        }
        constants::RGB9_E5 => {
            for px in values.chunks_exact_mut(4) {
                for slot in px.iter_mut().take(3) {
                    *slot = if slot.is_nan() { 0.0 } else { slot.max(0.0) };
                }
                px[3] = 1.0;
            }
        }
        constants::RGB10_A2 => {
            for px in values.chunks_exact_mut(4) {
                for slot in px.iter_mut().take(3) {
                    *slot = quantize_f32(*slot, 10);
                }
                px[3] = quantize_f32(px[3], 2);
            }
        }
        constants::RGB565 => {
            for px in values.chunks_exact_mut(4) {
                px[0] = quantize_f32(px[0], 5);
                px[1] = quantize_f32(px[1], 6);
                px[2] = quantize_f32(px[2], 5);
                px[3] = 1.0;
            }
        }
        constants::RGBA4 => {
            for px in values.chunks_exact_mut(4) {
                for slot in px.iter_mut() {
                    *slot = quantize_f32(*slot, 4);
                }
            }
        }
        constants::RGB5_A1 => {
            for px in values.chunks_exact_mut(4) {
                px[0] = quantize_f32(px[0], 5);
                px[1] = quantize_f32(px[1], 5);
                px[2] = quantize_f32(px[2], 5);
                px[3] = quantize_f32(px[3], 1);
            }
        }
        _ => {
            if !format_validation::gl_internal_format_has_alpha(gl_ifmt) {
                for px in values.chunks_exact_mut(4) {
                    px[3] = 1.0;
                }
            }
        }
    }
}

/// Applies attachment channel masking to every RGBA16F pixel in a slice.
#[inline(never)]
fn adjust_rgba16f_slice(values: &mut [u16], gl_ifmt: u32) {
    let keep = match gl_ifmt {
        constants::R16F => 1usize,
        constants::RG16F => 2,
        constants::RGB16F => 3,
        _ => return,
    };
    for px in values.chunks_exact_mut(4) {
        for slot in px.iter_mut().take(keep) {
            *slot = crate::texture::f32_to_f16(f16_to_f32(*slot));
        }
        px[keep..3].fill(0);
        px[3] = 0x3C00;
    }
}

impl GlContext {
    pub(super) fn fbo_for_target(&self, target_gl: u32) -> Option<u32> {
        match target_gl {
            constants::FRAMEBUFFER => Some(self.bound_draw_fbo),
            constants::DRAW_FRAMEBUFFER if self.api == GlApi::WebGl2 => Some(self.bound_draw_fbo),
            constants::READ_FRAMEBUFFER if self.api == GlApi::WebGl2 => Some(self.bound_read_fbo),
            _ => None,
        }
    }

    pub fn create_framebuffer(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<FramebufferObject>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.framebuffers.insert(id, FramebufferObject::new());
        id
    }

    pub fn delete_framebuffer(&mut self, id: u32) {
        self.sync_framebuffer(id);
        self.forget_dirty_fbo(id);
        let removed = self
            .framebuffers
            .remove(&id)
            .map_or(0, |f| framebuffer_bytes(&f));
        self.adjust_memory(removed, 0);
        if self.bound_read_fbo == id {
            self.bound_read_fbo = 0;
        }
        if self.bound_draw_fbo == id {
            self.bound_draw_fbo = 0;
        }
    }

    pub fn bind_framebuffer(&mut self, target_gl: u32, id: u32) {
        if id != 0 && !self.framebuffers.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let prev_draw = self.bound_draw_fbo;
        let prev_read = self.bound_read_fbo;
        match target_gl {
            constants::FRAMEBUFFER => {
                self.bound_read_fbo = id;
                self.bound_draw_fbo = id;
            }
            constants::READ_FRAMEBUFFER if self.api == GlApi::WebGl2 => self.bound_read_fbo = id,
            constants::DRAW_FRAMEBUFFER if self.api == GlApi::WebGl2 => self.bound_draw_fbo = id,
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        }
        self.touch_fbo(id);
        if (prev_draw != 0 && prev_draw != self.bound_draw_fbo)
            || (prev_read != 0 && prev_read != self.bound_read_fbo)
        {
            self.evict_excess_inactive_fbo_targets();
        }
    }

    pub fn framebuffer_texture_2d(
        &mut self,
        target_gl: u32,
        attachment: u32,
        textarget: u32,
        tex_id: u32,
        level: i32,
    ) {
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if fbo_id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if level < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if tex_id != 0 && !self.textures.contains_key(&tex_id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let color_index = if (constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3)
            .contains(&attachment)
        {
            Some((attachment - constants::COLOR_ATTACHMENT0) as usize)
        } else {
            None
        };
        let is_depth = matches!(
            attachment,
            constants::DEPTH_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        let is_stencil = matches!(
            attachment,
            constants::STENCIL_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        if color_index.is_none() && !is_depth && !is_stencil {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if color_index.is_some_and(|index| index > 0)
            && self.api == GlApi::WebGl1
            && !self.enabled_extensions.webgl_draw_buffers
        {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let (face, expected_target) = match textarget {
            constants::TEXTURE_2D => (0, TextureTarget::Tex2D),
            constants::TEXTURE_CUBE_MAP_POSITIVE_X..=constants::TEXTURE_CUBE_MAP_NEGATIVE_Z => (
                (textarget - constants::TEXTURE_CUBE_MAP_POSITIVE_X) as usize,
                TextureTarget::CubeMap,
            ),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        if tex_id != 0 {
            if self.api == GlApi::WebGl1 && level != 0 {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
            if level >= self.max_texture_levels(expected_target) {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
        }
        if tex_id != 0 {
            let Some(tex) = self.textures.get(&tex_id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if !tex.ever_bound || tex.target != expected_target {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        // `textarget` must name the bound texture's own target; a layered texture attaches
        // through `framebufferTextureLayer` instead of a 2D face.
        if tex_id != 0 {
            let expected = if textarget == constants::TEXTURE_2D {
                TextureTarget::Tex2D
            } else {
                TextureTarget::CubeMap
            };
            if self
                .textures
                .get(&tex_id)
                .is_some_and(|t| t.target != expected)
            {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        let attachment_value = if tex_id == 0 {
            None
        } else {
            Some(Attachment::Texture {
                id: tex_id,
                level,
                face,
                layer: 0,
            })
        };
        let unchanged = self
            .framebuffers
            .get(&fbo_id)
            .is_some_and(|fbo| match color_index {
                Some(index) => fbo.colors[index] == attachment_value,
                None => {
                    (!is_depth || fbo.depth == attachment_value)
                        && (!is_stencil || fbo.stencil == attachment_value)
                }
            });
        let partial_color_sync = color_index.is_some_and(|index| {
            let Some(fbo) = self.framebuffers.get(&fbo_id) else {
                return false;
            };
            match (fbo.colors[index], attachment_value) {
                (Some(old), Some(new)) if old != new => {
                    self.attachment_dims(&old) == self.attachment_dims(&new)
                        && self.attachment_color_format(&old) == self.attachment_color_format(&new)
                }
                _ => false,
            }
        }) && self.framebuffer_target_matches_attachments(fbo_id);
        if partial_color_sync {
            if let Some(index) = color_index {
                let bit = 1u8 << index;
                if self
                    .framebuffers
                    .get(&fbo_id)
                    .is_some_and(|fbo| fbo.fbo_dirty_mask & bit != 0)
                {
                    self.sync_fbo_mask(fbo_id, bit);
                }
            }
        } else {
            self.sync_framebuffer(fbo_id);
        }
        if let Some(index) = color_index {
            if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
                fbo.colors[index] = attachment_value;
            }
        } else {
            self.update_depth_stencil_attachment(
                fbo_id,
                attachment,
                attachment_value,
                is_depth,
                is_stencil,
            );
        }
        if unchanged && self.framebuffer_target_usable(fbo_id) {
            return;
        }
        self.refresh_after_attachment_change(fbo_id);
    }

    /// True when `attachment` names a combined depth-stencil image.
    fn is_combined_depth_stencil_attachment(&self, attachment: &Attachment) -> bool {
        match *attachment {
            Attachment::Texture {
                id, level, face, ..
            } => self.textures.get(&id).is_some_and(|t| {
                t.level_format(face, level.max(0) as usize) == Some(TexFormat::Depth24Stencil8)
            }),
            Attachment::Renderbuffer { id } => self
                .renderbuffers
                .get(&id)
                .is_some_and(|r| r.is_depth && r.is_stencil),
        }
    }

    /// Stores a depth/stencil attachment change. WebGL 1 treats `DEPTH_STENCIL_ATTACHMENT`
    /// as an independent point, so a conflicting depth or stencil point stays conflicting
    /// until it is detached; WebGL 2 aliases it to both points.
    fn update_depth_stencil_attachment(
        &mut self,
        fbo_id: u32,
        attachment: u32,
        value: Option<Attachment>,
        is_depth: bool,
        is_stencil: bool,
    ) {
        let Some((old_depth, old_stencil)) = self
            .framebuffers
            .get(&fbo_id)
            .map(|fbo| (fbo.depth, fbo.stencil))
        else {
            return;
        };
        let mut depth = old_depth;
        let mut stencil = old_stencil;
        if self.api == GlApi::WebGl1 {
            if attachment == constants::DEPTH_STENCIL_ATTACHMENT {
                match value {
                    Some(x) => {
                        if (depth.is_none() && stencil.is_none()) || depth == stencil {
                            depth = Some(x);
                            stencil = Some(x);
                        } else if depth.is_none() {
                            depth = Some(x);
                        } else if stencil.is_none() {
                            stencil = Some(x);
                        }
                    }
                    None => match (depth, stencil) {
                        (Some(d), Some(s)) if d == s => {
                            depth = None;
                            stencil = None;
                        }
                        (Some(d), Some(s)) => {
                            let d_combined = self.is_combined_depth_stencil_attachment(&d);
                            let s_combined = self.is_combined_depth_stencil_attachment(&s);
                            if d_combined && !s_combined {
                                depth = None;
                            } else {
                                stencil = None;
                            }
                        }
                        (Some(d), None) => {
                            if self.is_combined_depth_stencil_attachment(&d) {
                                depth = None;
                            }
                        }
                        (None, Some(s)) => {
                            if self.is_combined_depth_stencil_attachment(&s) {
                                stencil = None;
                            }
                        }
                        (None, None) => {}
                    },
                }
            } else {
                if is_depth {
                    depth = value;
                }
                if is_stencil {
                    stencil = value;
                }
                if is_depth && depth.is_none() {
                    if let Some(s) = stencil {
                        if self.is_combined_depth_stencil_attachment(&s) {
                            depth = Some(s);
                        }
                    }
                }
                if is_stencil && stencil.is_none() {
                    if let Some(d) = depth {
                        if self.is_combined_depth_stencil_attachment(&d) {
                            stencil = Some(d);
                        }
                    }
                }
            }
        } else {
            if is_depth {
                depth = value;
            }
            if is_stencil {
                stencil = value;
            }
        }
        if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
            fbo.depth = depth;
            fbo.stencil = stencil;
        }
    }

    /// `glFramebufferTextureLayer`: attaches one image of a 2D-array or 3D texture.
    pub fn framebuffer_texture_layer(
        &mut self,
        target_gl: u32,
        attachment: u32,
        tex_id: u32,
        level: i32,
        layer: i32,
    ) {
        if self.lost() {
            return;
        }
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if fbo_id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if level < 0 || layer < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if tex_id != 0 && !self.textures.contains_key(&tex_id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let color_index = if (constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3)
            .contains(&attachment)
        {
            Some((attachment - constants::COLOR_ATTACHMENT0) as usize)
        } else {
            None
        };
        let is_depth = matches!(
            attachment,
            constants::DEPTH_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        let is_stencil = matches!(
            attachment,
            constants::STENCIL_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        if color_index.is_none() && !is_depth && !is_stencil {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if color_index.is_some_and(|index| index > 0)
            && self.api == GlApi::WebGl1
            && !self.enabled_extensions.webgl_draw_buffers
        {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let attachment_value = if tex_id == 0 {
            None
        } else {
            let Some(tex) = self.textures.get(&tex_id) else {
                return;
            };
            if !matches!(tex.target, TextureTarget::Tex2DArray | TextureTarget::Tex3D) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            if level >= self.max_texture_levels(tex.target) {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
            let layer_limit = if tex.target == TextureTarget::Tex2DArray {
                MAX_ARRAY_TEXTURE_LAYERS
            } else {
                self.max_allocatable_3d_side()
            };
            if layer as u32 >= layer_limit {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
            Some(Attachment::Texture {
                id: tex_id,
                level,
                face: 0,
                layer: layer as usize,
            })
        };
        let unchanged = self
            .framebuffers
            .get(&fbo_id)
            .is_some_and(|fbo| match color_index {
                Some(index) => fbo.colors[index] == attachment_value,
                None => {
                    (!is_depth || fbo.depth == attachment_value)
                        && (!is_stencil || fbo.stencil == attachment_value)
                }
            });
        self.sync_framebuffer(fbo_id);
        if let Some(index) = color_index {
            if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
                fbo.colors[index] = attachment_value;
            }
        } else {
            self.update_depth_stencil_attachment(
                fbo_id,
                attachment,
                attachment_value,
                is_depth,
                is_stencil,
            );
        }
        if unchanged && self.framebuffer_target_usable(fbo_id) {
            return;
        }
        self.refresh_after_attachment_change(fbo_id);
    }

    pub fn framebuffer_renderbuffer(
        &mut self,
        target_gl: u32,
        attachment: u32,
        rb_target: u32,
        rb_id: u32,
    ) {
        if rb_target != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if fbo_id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if rb_id != 0 {
            let Some(rb) = self.renderbuffers.get(&rb_id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if !rb.ever_bound {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        let color_index = if (constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3)
            .contains(&attachment)
        {
            Some((attachment - constants::COLOR_ATTACHMENT0) as usize)
        } else {
            None
        };
        let is_depth = matches!(
            attachment,
            constants::DEPTH_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        let is_stencil = matches!(
            attachment,
            constants::STENCIL_ATTACHMENT | constants::DEPTH_STENCIL_ATTACHMENT
        );
        if color_index.is_none() && !is_depth && !is_stencil {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if color_index.is_some_and(|index| index > 0)
            && self.api == GlApi::WebGl1
            && !self.enabled_extensions.webgl_draw_buffers
        {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let attachment_value = if rb_id == 0 {
            None
        } else {
            Some(Attachment::Renderbuffer { id: rb_id })
        };
        let unchanged = self
            .framebuffers
            .get(&fbo_id)
            .is_some_and(|fbo| match color_index {
                Some(index) => fbo.colors[index] == attachment_value,
                None => {
                    (!is_depth || fbo.depth == attachment_value)
                        && (!is_stencil || fbo.stencil == attachment_value)
                }
            });
        self.sync_framebuffer(fbo_id);
        if let Some(index) = color_index {
            if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
                fbo.colors[index] = attachment_value;
            }
        } else {
            self.update_depth_stencil_attachment(
                fbo_id,
                attachment,
                attachment_value,
                is_depth,
                is_stencil,
            );
        }
        if unchanged && self.framebuffer_target_usable(fbo_id) {
            return;
        }
        self.refresh_after_attachment_change(fbo_id);
    }

    /// Maximum mip level count for one texture target, from the advertised size limit.
    fn max_texture_levels(&self, target: TextureTarget) -> i32 {
        let max_size = match target {
            TextureTarget::Tex2D | TextureTarget::Tex2DArray => self.max_allocatable_side(),
            TextureTarget::CubeMap => self.max_cube_side(),
            TextureTarget::Tex3D => self.max_allocatable_3d_side(),
        };
        (u32::BITS - max_size.leading_zeros()) as i32
    }

    pub(super) fn attachment_dims(&self, attachment: &Attachment) -> Option<(u32, u32)> {
        match *attachment {
            Attachment::Texture {
                id, level, face, ..
            } => {
                // Stored level dims are authoritative: `base_dims >> level` invents a size for
                // a level-only upload and truncates any chain that does not halve exactly.
                let tex = self.textures.get(&id)?;
                tex.level_dims(face, level.max(0) as usize)
            }
            Attachment::Renderbuffer { id } => {
                self.renderbuffers.get(&id).map(|r| (r.width, r.height))
            }
        }
    }

    /// Exact GL internal format of one attachment, or `0` when it cannot be resolved.
    pub(super) fn attachment_gl_internal_format(&self, attachment: Attachment) -> u32 {
        match attachment {
            Attachment::Texture {
                id, level, face, ..
            } => self
                .attachment_texture_gl_internal_format(id, face, level)
                .unwrap_or(0),
            Attachment::Renderbuffer { id } => self
                .renderbuffers
                .get(&id)
                .map_or(0, |renderbuffer| renderbuffer.internal_fmt),
        }
    }

    /// True when a texture level carries a float or half-float pixel type, including WebGL 1
    /// unsized formats (for example `RGBA` with `FLOAT`) whose storage format is normalized.
    pub(super) fn attachment_texture_is_float(&self, id: u32, face: usize, level: i32) -> bool {
        if level < 0 {
            return false;
        }
        let level = level as usize;
        self.textures.get(&id).is_some_and(|tex| {
            tex.level_format(face, level)
                .is_some_and(TexFormat::is_float)
                || tex.level_gl_format(face, level).is_some_and(|(_, ty)| {
                    matches!(
                        ty,
                        constants::FLOAT | constants::HALF_FLOAT | constants::HALF_FLOAT_OES
                    )
                })
        })
    }

    /// Storage format of one color attachment: float, sRGB, or normalized 8-bit.
    pub(super) fn attachment_color_format(&self, attachment: &Attachment) -> ColorFormat {
        match *attachment {
            Attachment::Texture {
                id, level, face, ..
            } => {
                let level = level.max(0) as usize;
                let gl_ifmt = self.attachment_gl_internal_format(*attachment);
                let float_level = self.attachment_texture_is_float(id, face, level as i32);
                match self
                    .textures
                    .get(&id)
                    .and_then(|t| t.level_format(face, level))
                {
                    Some(TexFormat::Rgba16F)
                        if matches!(
                            gl_ifmt,
                            constants::RGBA16F
                                | constants::RGB16F
                                | constants::RG16F
                                | constants::R16F
                        ) =>
                    {
                        ColorFormat::Rgba16F
                    }
                    Some(fmt)
                        if float_level
                            || fmt.is_float()
                            || fmt.is_integer()
                            || is_wide_color_internal_format(gl_ifmt) =>
                    {
                        ColorFormat::Rgba32F
                    }
                    Some(fmt) if fmt.is_srgb() => ColorFormat::Srgb8Alpha8,
                    _ => ColorFormat::Rgba8,
                }
            }
            Attachment::Renderbuffer { id } => {
                let Some(r) = self.renderbuffers.get(&id) else {
                    return ColorFormat::Rgba8;
                };
                if r.is_float || is_wide_color_internal_format(r.internal_fmt) {
                    ColorFormat::Rgba32F
                } else if r.internal_fmt == constants::SRGB8_ALPHA8 {
                    ColorFormat::Srgb8Alpha8
                } else {
                    ColorFormat::Rgba8
                }
            }
        }
    }

    pub(super) fn attachment_exists(&self, attachment: &Attachment) -> bool {
        match *attachment {
            Attachment::Texture {
                id, level, face, ..
            } => self
                .textures
                .get(&id)
                .is_some_and(|t| t.has_level(face, level.max(0) as usize)),
            Attachment::Renderbuffer { id } => self.renderbuffers.contains_key(&id),
        }
    }

    /// Multisample count of one attachment image; textures are always single-sample.
    pub(super) fn attachment_samples(&self, attachment: &Attachment) -> u32 {
        match *attachment {
            Attachment::Texture { .. } => 0,
            Attachment::Renderbuffer { id } => self
                .renderbuffers
                .get(&id)
                .map_or(0, |renderbuffer| renderbuffer.samples),
        }
    }

    /// Maximum sample count across one FBO's attached color, depth, and stencil images.
    pub(super) fn fbo_attachment_samples(&self, id: u32) -> u32 {
        let Some(fbo) = self.framebuffers.get(&id) else {
            return 0;
        };
        fbo.colors
            .iter()
            .flatten()
            .copied()
            .chain(fbo.depth)
            .chain(fbo.stencil)
            .map(|attachment| self.attachment_samples(&attachment))
            .max()
            .unwrap_or(0)
    }

    /// Color attachment bound to `plane` of `fbo_id`, or `None` for the default framebuffer.
    pub(super) fn plane_attachment(&self, fbo_id: u32, plane: usize) -> Option<Attachment> {
        if fbo_id == 0 {
            return None;
        }
        self.framebuffers
            .get(&fbo_id)
            .and_then(|fbo| fbo.colors.get(plane).copied().flatten())
    }

    /// True when a depth attachment stores depth data in a depth or depth-stencil format.
    pub(super) fn depth_attachment_valid(&self, attachment: &Attachment) -> bool {
        match *attachment {
            Attachment::Texture {
                id, level, face, ..
            } => {
                let level = level.max(0) as usize;
                self.textures
                    .get(&id)
                    .is_some_and(|t| t.level_format(face, level).is_some_and(TexFormat::is_depth))
            }
            Attachment::Renderbuffer { id } => {
                self.renderbuffers.get(&id).is_some_and(|r| r.is_depth)
            }
        }
    }

    /// True when a stencil attachment stores stencil data in a stencil or depth-stencil format.
    pub(super) fn stencil_attachment_valid(&self, attachment: &Attachment) -> bool {
        match *attachment {
            Attachment::Texture {
                id, level, face, ..
            } => {
                let level = level.max(0) as usize;
                self.textures.get(&id).is_some_and(|t| {
                    t.level_format(face, level) == Some(TexFormat::Depth24Stencil8)
                })
            }
            Attachment::Renderbuffer { id } => {
                self.renderbuffers.get(&id).is_some_and(|r| r.is_stencil)
            }
        }
    }

    /// Stamps `id` as the most recently used FBO target for eviction ordering.
    pub(super) fn touch_fbo(&mut self, id: u32) {
        if id == 0 {
            return;
        }
        if self.fbo_use_clock == u32::MAX {
            for fbo in self.framebuffers.values_mut() {
                fbo.last_use = 0;
            }
            self.fbo_use_clock = 0;
        }
        self.fbo_use_clock = self.fbo_use_clock.saturating_add(1);
        let clock = self.fbo_use_clock;
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.last_use = clock;
        }
    }

    /// Another live FBO whose dirty color plane holds newer bytes for `attachment`.
    #[inline(never)]
    pub(super) fn dirty_color_writer(
        &self,
        reader_id: u32,
        attachment: Attachment,
    ) -> Option<(u32, usize)> {
        for (&fbo_id, fbo) in self.framebuffers.iter() {
            if fbo_id == reader_id || fbo.target_evicted {
                continue;
            }
            for (index, shared) in fbo.colors.iter().enumerate() {
                if fbo.fbo_dirty_mask & (1u8 << index) != 0
                    && shared.is_some_and(|a| Self::same_attachment_image(a, attachment))
                    && fbo.target.colors.get(index).is_some_and(Option::is_some)
                {
                    return Some((fbo_id, index));
                }
            }
        }
        None
    }

    /// Another live FBO whose dirty depth plane holds newer bytes for `attachment`.
    #[inline(never)]
    pub(super) fn dirty_depth_writer(
        &self,
        reader_id: u32,
        attachment: Option<Attachment>,
    ) -> Option<u32> {
        let attachment = attachment?;
        for (&fbo_id, fbo) in self.framebuffers.iter() {
            if fbo_id != reader_id
                && !fbo.target_evicted
                && fbo.fbo_dirty_mask & FBO_DEPTH_DIRTY_BIT != 0
                && fbo
                    .depth
                    .is_some_and(|a| Self::same_attachment_image(a, attachment))
                && fbo.target.depth.is_some()
            {
                return Some(fbo_id);
            }
        }
        None
    }

    /// Another live FBO whose dirty stencil plane holds newer bytes for `attachment`.
    #[inline(never)]
    pub(super) fn dirty_stencil_writer(
        &self,
        reader_id: u32,
        attachment: Option<Attachment>,
    ) -> Option<u32> {
        let attachment = attachment?;
        for (&fbo_id, fbo) in self.framebuffers.iter() {
            if fbo_id != reader_id
                && !fbo.target_evicted
                && fbo.fbo_dirty_mask & FBO_STENCIL_DIRTY_BIT != 0
                && fbo
                    .stencil
                    .is_some_and(|a| Self::same_attachment_image(a, attachment))
                && fbo.target.stencil.is_some()
            {
                return Some(fbo_id);
            }
        }
        None
    }

    /// Hydrates one color, depth or stencil plane from a dirty writer or its attachment.
    #[inline(never)]
    pub(super) fn hydrate_plane(
        &mut self,
        reader_id: u32,
        plane: HydratePlane<'_>,
        reuse: bool,
        width: u32,
        height: u32,
    ) {
        match plane {
            HydratePlane::Color { attachment, plane } => {
                self.hydrate_color_plane(reader_id, attachment, plane, reuse, width, height);
            }
            HydratePlane::Depth { attachment, plane } => {
                self.hydrate_depth_plane(reader_id, attachment, plane, reuse);
            }
            HydratePlane::Stencil { attachment, plane } => {
                self.hydrate_stencil_plane(reader_id, attachment, plane, reuse);
            }
        }
    }

    /// Hydrates one color plane from a dirty writer target or its attachment.
    pub(super) fn hydrate_color_plane(
        &mut self,
        reader_id: u32,
        attachment: Attachment,
        plane: &mut ColorPlane,
        reuse: bool,
        width: u32,
        height: u32,
    ) {
        let gl_ifmt = self.attachment_gl_internal_format(attachment);
        let writer = self.dirty_color_writer(reader_id, attachment);
        if writer.is_none() && self.attachment_is_zero(attachment) {
            if reuse {
                zero_color_plane(plane);
            }
            Self::adjust_color_plane_for_attachment(plane, gl_ifmt);
            return;
        }
        #[cfg(test)]
        {
            self.fbo_hydrate_copies += 1;
        }
        let mut hydrated = false;
        if let Some((writer_id, writer_index)) = writer {
            let src = self
                .framebuffers
                .get(&writer_id)
                .and_then(|fbo| fbo.target.colors.get(writer_index))
                .and_then(Option::as_ref);
            if let Some(src) = src {
                hydrated = copy_color_plane_into(plane, src, reuse);
            }
        }
        if !hydrated {
            match attachment {
                Attachment::Texture {
                    id: tex_id,
                    level,
                    face,
                    layer,
                } => {
                    if let Some(tex) = self.textures.get(&tex_id) {
                        let level = level.max(0) as usize;
                        let layered = layer > 0
                            || matches!(
                                tex.target,
                                TextureTarget::Tex2DArray | TextureTarget::Tex3D
                            );
                        if !layered {
                            if let Some(shared) = tex.shared_topdown_f32(face, level, width, height)
                            {
                                if let ColorPlane::Rgba32F(plane_rc) = plane {
                                    *plane_rc = Rc::clone(shared);
                                    hydrated = true;
                                }
                            }
                            if !hydrated {
                                if let Some(shared) =
                                    tex.shared_topdown_f16(face, level, width, height)
                                {
                                    if let ColorPlane::Rgba16F(plane_rc) = plane {
                                        *plane_rc = Rc::clone(shared);
                                        hydrated = true;
                                    }
                                }
                            }
                        }
                        if !hydrated {
                            hydrated = match plane {
                                ColorPlane::Rgba8(buf) => {
                                    if layered {
                                        tex.copy_layer_rgba8_flipped(level, layer, buf)
                                    } else {
                                        tex.copy_level_rgba8_flipped(face, level, buf)
                                    }
                                }
                                ColorPlane::Rgba16F(buf) => {
                                    let buf = Rc::make_mut(buf).as_mut_slice();
                                    if layered {
                                        let mut floats = vec![0.0f32; buf.len()];
                                        let ok = tex.copy_layer_rgba32f_flipped(
                                            level,
                                            layer,
                                            &mut floats,
                                        );
                                        for (slot, value) in buf.iter_mut().zip(floats) {
                                            *slot = crate::texture::f32_to_f16(value);
                                        }
                                        ok
                                    } else {
                                        tex.copy_level_rgba16f_flipped(face, level, buf)
                                    }
                                }
                                ColorPlane::Rgba32F(buf) => {
                                    let buf = Rc::make_mut(buf).as_mut_slice();
                                    if layered {
                                        tex.copy_layer_rgba32f_flipped(level, layer, buf)
                                    } else {
                                        tex.copy_level_rgba32f_flipped(face, level, buf)
                                    }
                                }
                            };
                        }
                    }
                }
                Attachment::Renderbuffer { id: rb_id } => {
                    if let Some(rb) = self.renderbuffers.get(&rb_id) {
                        match plane {
                            ColorPlane::Rgba8(buf) => {
                                let count = buf.bytes.len().min(rb.data.len());
                                buf.bytes[..count].copy_from_slice(&rb.data[..count]);
                                if reuse && count < buf.bytes.len() {
                                    buf.bytes[count..].fill(0);
                                }
                            }
                            // Renderbuffer attachments allocate Rgba32F planes, not half-float.
                            ColorPlane::Rgba16F(_) => {}
                            ColorPlane::Rgba32F(buf) => {
                                let buf = Rc::make_mut(buf);
                                let count = buf.len().min(rb.data.len() / 4);
                                for (slot, bytes) in
                                    buf.iter_mut().take(count).zip(rb.data.chunks_exact(4))
                                {
                                    *slot = f32::from_le_bytes([
                                        bytes[0], bytes[1], bytes[2], bytes[3],
                                    ]);
                                }
                                if reuse && count < buf.len() {
                                    buf[count..].fill(0.0);
                                }
                            }
                        }
                        hydrated = true;
                    }
                }
            }
        }
        if reuse && !hydrated {
            zero_color_plane(plane);
        }
        Self::adjust_color_plane_for_attachment(plane, gl_ifmt);
    }

    /// Applies attachment channel masking and quantization to one hydrated color plane.
    fn adjust_color_plane_for_attachment(plane: &mut ColorPlane, gl_ifmt: u32) {
        if !attachment_rgba8_needs_adjust(gl_ifmt) {
            return;
        }
        match plane {
            ColorPlane::Rgba8(buf) => adjust_rgba8_slice(&mut buf.bytes, gl_ifmt),
            ColorPlane::Rgba16F(values) => {
                adjust_rgba16f_slice(Rc::make_mut(values).as_mut_slice(), gl_ifmt)
            }
            ColorPlane::Rgba32F(values) => {
                adjust_rgba32f_slice(Rc::make_mut(values).as_mut_slice(), gl_ifmt)
            }
        }
    }

    /// Hydrates one depth plane from a dirty writer target or its attachment.
    pub(super) fn hydrate_depth_plane(
        &mut self,
        reader_id: u32,
        depth: Option<Attachment>,
        depth_buf: &mut [f32],
        reuse: bool,
    ) {
        let writer = self.dirty_depth_writer(reader_id, depth);
        if writer.is_none() && depth.is_some_and(|a| self.attachment_is_zero(a)) {
            // WebGL initializes depth renderbuffers to 1.0, while zeroed depth textures read 0.0.
            let initial = if matches!(depth, Some(Attachment::Renderbuffer { .. })) {
                1.0
            } else {
                0.0
            };
            depth_buf.fill(initial);
            return;
        }
        #[cfg(test)]
        {
            self.fbo_hydrate_copies += 1;
        }
        let mut hydrated = false;
        if let Some(writer_id) = writer {
            // A whole-plane clear is deferred until materialized, so flush the writer first.
            if let Some(fbo) = self.framebuffers.get_mut(&writer_id) {
                fbo.target.materialize_depth();
            }
            let src = self
                .framebuffers
                .get(&writer_id)
                .and_then(|fbo| fbo.target.depth.as_deref());
            if let Some(src) = src {
                copy_depth_plane_into(depth_buf, src, reuse);
                hydrated = true;
            }
        }
        if !hydrated {
            let mut copied = false;
            match depth {
                Some(Attachment::Texture {
                    id: tex_id,
                    level,
                    face,
                    layer,
                }) => {
                    if let Some(tex) = self.textures.get(&tex_id) {
                        let level = level.max(0) as usize;
                        let layered = layer > 0
                            || matches!(
                                tex.target,
                                TextureTarget::Tex2DArray | TextureTarget::Tex3D
                            );
                        copied = if layered {
                            tex.copy_layer_depth_f32_flipped(level, layer, depth_buf)
                        } else {
                            tex.copy_level_depth_f32_flipped(face, level, depth_buf)
                        };
                    }
                }
                Some(Attachment::Renderbuffer { id: rb_id }) => {
                    if let Some(rb) = self.renderbuffers.get(&rb_id) {
                        let pixels = (rb.width as usize).saturating_mul(rb.height as usize);
                        let count = depth_buf.len().min(pixels);
                        for (slot, bytes) in depth_buf
                            .iter_mut()
                            .take(count)
                            .zip(rb.data.chunks_exact(4))
                        {
                            *slot = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                        }
                        if reuse && count < depth_buf.len() {
                            depth_buf[count..].fill(1.0);
                        }
                        copied = true;
                    }
                }
                None => {}
            }
            if reuse && !copied {
                depth_buf.fill(1.0);
            }
        }
    }

    /// Hydrates one stencil plane from a dirty writer target or its attachment.
    pub(super) fn hydrate_stencil_plane(
        &mut self,
        reader_id: u32,
        stencil: Option<Attachment>,
        stencil_buf: &mut [u8],
        reuse: bool,
    ) {
        let writer = self.dirty_stencil_writer(reader_id, stencil);
        if writer.is_none() && stencil.is_some_and(|a| self.attachment_is_zero(a)) {
            if reuse {
                stencil_buf.fill(0);
            }
            return;
        }
        if let Some(writer_id) = writer {
            #[cfg(test)]
            {
                self.fbo_hydrate_copies += 1;
            }
            // A whole-plane clear is deferred until materialized, so flush the writer first.
            if let Some(fbo) = self.framebuffers.get_mut(&writer_id) {
                fbo.target.materialize_stencil();
            }
            let src = self
                .framebuffers
                .get(&writer_id)
                .and_then(|fbo| fbo.target.stencil.as_deref());
            if let Some(src) = src {
                copy_stencil_plane_into(stencil_buf, src, reuse);
            } else if reuse {
                stencil_buf.fill(0);
            }
            return;
        }
        if let Some(Attachment::Renderbuffer { id: rb_id }) = stencil {
            #[cfg(test)]
            {
                self.fbo_hydrate_copies += 1;
            }
            if let Some(rb) = self.renderbuffers.get(&rb_id) {
                let pixels = (rb.width as usize).saturating_mul(rb.height as usize);
                let offset = Self::renderbuffer_stencil_offset(rb);
                let available = rb.data.len().saturating_sub(offset);
                let count = stencil_buf.len().min(pixels).min(available);
                stencil_buf[..count].copy_from_slice(&rb.data[offset..offset + count]);
                if reuse && count < stencil_buf.len() {
                    stencil_buf[count..].fill(0);
                }
            } else if reuse {
                stencil_buf.fill(0);
            }
        } else if reuse {
            stencil_buf.fill(0);
        }
    }

    /// Rebuilds an FBO target with the exact plane count/format, hydrating existing contents.
    pub(super) fn refresh_framebuffer(&mut self, id: u32) {
        self.refresh_framebuffer_skip(id, 0);
    }

    /// Rebuilds an FBO target, leaving the planes in `skip_hydrate` at their fresh allocation.
    pub(super) fn refresh_framebuffer_skip(&mut self, id: u32, skip_hydrate: u8) {
        let Some((width, height, formats, plane_count, has_depth, has_stencil)) =
            self.framebuffer_shape(id)
        else {
            return;
        };
        let Some(fbo) = self.framebuffers.get(&id) else {
            return;
        };
        let colors = fbo.colors;
        let depth = fbo.depth;
        let stencil = fbo.stencil;
        let fbo_samples = self.fbo_attachment_samples(id);
        // Estimate the exact target size before allocating so an oversized FBO fails cleanly.
        let pixels = (width as usize).saturating_mul(height as usize);
        let mut single = 0usize;
        for format in &formats[..plane_count] {
            single = single.saturating_add(Texture::estimate_upload_bytes(
                width,
                height,
                format.is_float(),
            ));
        }
        if has_depth {
            single = single.saturating_add(pixels.saturating_mul(4));
        }
        if has_stencil {
            single = single.saturating_add(pixels);
        }
        let new = single.saturating_mul(fbo_samples.max(1) as usize);
        let old = fbo.target_byte_size();
        if !self.fits_after_eviction(old, new, Some(id)) {
            if let Some(fbo) = self.framebuffers.get_mut(&id) {
                fbo.target = empty_target();
                fbo.msaa_slices.clear();
                fbo.attachments_stale = false;
            }
            self.adjust_memory(old, 0);
            return;
        }
        let reuse = self.framebuffers.get(&id).is_some_and(|fbo| {
            Self::target_matches_shape(
                &fbo.target,
                width,
                height,
                &formats,
                plane_count,
                has_depth,
                has_stencil,
            )
        });
        let stale_slices = self
            .framebuffers
            .get(&id)
            .is_some_and(|fbo| fbo.attachments_stale && !fbo.msaa_slices.is_empty());
        let old_dirty = if reuse {
            self.framebuffers
                .get(&id)
                .map_or(0, |fbo| fbo.fbo_dirty_mask)
        } else {
            0
        };
        let mut target = if reuse {
            let Some(fbo) = self.framebuffers.get_mut(&id) else {
                return;
            };
            let mut target = core::mem::replace(&mut fbo.target, empty_target());
            // Pending dirty planes hold newer bytes than their attachments, so keep their
            // deferred clear value before resetting the clean tile state.
            if old_dirty & FBO_DEPTH_DIRTY_BIT != 0 {
                target.materialize_depth();
            }
            if old_dirty & FBO_STENCIL_DIRTY_BIT != 0 {
                target.materialize_stencil();
            }
            target.clean = Default::default();
            target
        } else {
            type BuildTarget =
                fn(u32, u32, &[ColorFormat], bool, bool) -> Result<RenderTarget, &'static str>;
            let build: BuildTarget = core::hint::black_box(RenderTarget::with_colors);
            let Ok(target) = build(
                width,
                height,
                &formats[..plane_count],
                has_depth,
                has_stencil,
            ) else {
                self.set_error(constants::INVALID_VALUE);
                return;
            };
            #[cfg(test)]
            {
                self.fbo_target_builds += 1;
            }
            target
        };
        for (index, attachment) in colors.iter().enumerate() {
            let Some(attachment) = attachment else {
                continue;
            };
            let bit = 1u8 << index;
            if old_dirty & bit != 0 || skip_hydrate & bit != 0 {
                continue;
            }
            let Some(Some(plane)) = target.colors.get_mut(index) else {
                continue;
            };
            self.hydrate_plane(
                id,
                HydratePlane::Color {
                    attachment: *attachment,
                    plane,
                },
                reuse,
                width,
                height,
            );
        }
        if old_dirty & FBO_DEPTH_DIRTY_BIT != 0 {
            // The dirty target plane holds newer bytes than the renderbuffer.
        } else if let Some(depth_buf) = crate::target::depth_plane_mut(&mut target.depth) {
            if skip_hydrate & FBO_DEPTH_DIRTY_BIT == 0 {
                self.hydrate_plane(
                    id,
                    HydratePlane::Depth {
                        attachment: depth,
                        plane: depth_buf,
                    },
                    reuse,
                    width,
                    height,
                );
            }
        }
        if old_dirty & FBO_STENCIL_DIRTY_BIT != 0 {
            // The dirty target plane holds newer bytes than the renderbuffer.
        } else if let Some(stencil_buf) = target.stencil.as_mut() {
            if skip_hydrate & FBO_STENCIL_DIRTY_BIT == 0 {
                self.hydrate_plane(
                    id,
                    HydratePlane::Stencil {
                        attachment: stencil,
                        plane: stencil_buf,
                    },
                    reuse,
                    width,
                    height,
                );
            }
        }
        // Hydrated planes hold texture/renderbuffer bytes, not the allocation's clear value.
        type InvalidateClean = fn(&mut RenderTarget);
        let invalidate: InvalidateClean = core::hint::black_box(RenderTarget::invalidate_all_clean);
        invalidate(&mut target);
        let extra_slices = fbo_samples.saturating_sub(1) as usize;
        let reuse_slices = extra_slices > 0
            && reuse
            && !stale_slices
            && self.framebuffers.get(&id).is_some_and(|fbo| {
                fbo.msaa_slices.len() == extra_slices
                    && fbo.msaa_slices.iter().all(|slice| {
                        Self::target_matches_shape(
                            slice,
                            width,
                            height,
                            &formats,
                            plane_count,
                            has_depth,
                            has_stencil,
                        )
                    })
            });
        let mut new_slices = Vec::new();
        if extra_slices > 0 && !reuse_slices {
            for _ in 0..extra_slices {
                let Ok(mut slice) = RenderTarget::with_colors(
                    width,
                    height,
                    &formats[..plane_count],
                    has_depth,
                    has_stencil,
                ) else {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                };
                for (dst, src) in slice.colors.iter_mut().zip(target.colors.iter()) {
                    if let (Some(dst), Some(src)) = (dst.as_mut(), src.as_ref()) {
                        copy_color_plane_into(dst, src, false);
                    }
                }
                if let (Some(dst), Some(src)) = (
                    crate::target::depth_plane_mut(&mut slice.depth),
                    target.depth.as_deref(),
                ) {
                    copy_depth_plane_into(dst, src, false);
                }
                if let (Some(dst), Some(src)) = (slice.stencil.as_mut(), target.stencil.as_deref())
                {
                    copy_stencil_plane_into(dst, src, false);
                }
                slice.invalidate_all_clean();
                new_slices.push(slice);
            }
        }
        let slice_bytes = if extra_slices == 0 {
            0
        } else if reuse_slices {
            self.framebuffers.get(&id).map_or(0, |fbo| {
                fbo.msaa_slices.iter().map(RenderTarget::byte_size).sum()
            })
        } else {
            new_slices.iter().map(RenderTarget::byte_size).sum()
        };
        let new_bytes = target.byte_size().saturating_add(slice_bytes);
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.target = target;
            if extra_slices == 0 {
                fbo.msaa_slices.clear();
            } else if !reuse_slices {
                fbo.msaa_slices = new_slices;
            }
            // Keep an explicit `drawBuffers`/`readBuffer` mapping; only seed defaults once.
            if !fbo.draw_buffers_explicit {
                fbo.draw_buffers = [Some(0), None, None, None];
            }
            fbo.fbo_dirty_mask = 0;
            fbo.dirty_listed = false;
            fbo.target_evicted = false;
            fbo.attachments_stale = false;
        }
        self.forget_dirty_fbo(id);
        self.touch_fbo(id);
        if old_dirty != 0 {
            self.mark_fbo_dirty_mask(id, old_dirty);
        }
        self.adjust_memory(old, new_bytes);
        let color_bits = ((1u16 << MAX_MRT_OUTPUTS) - 1) as u8;
        let attached_colors = self.framebuffers.get(&id).map_or(0, |fbo| {
            let mut mask = 0u8;
            for (index, attachment) in fbo.colors.iter().enumerate() {
                if attachment.is_some() {
                    mask |= 1u8 << index;
                }
            }
            mask
        }) & color_bits;
        if attached_colors != 0 {
            self.adjust_fbo_color_attachments(id, attached_colors);
        }
    }

    /// Rebuilds an FBO target that `evict_inactive_fbo_targets` dropped, from its attachments.
    pub(super) fn ensure_fbo_hydrated(&mut self, id: u32) {
        if id == 0 {
            return;
        }
        if self
            .framebuffers
            .get(&id)
            .is_some_and(|fbo| fbo.target_evicted || fbo.attachments_stale)
        {
            self.refresh_framebuffer(id);
        }
    }

    /// Rebuilds a stale or evicted target, leaving fully cleared planes unhydrated.
    pub(super) fn ensure_fbo_hydrated_for_clear(&mut self, id: u32, skip_hydrate: u8) {
        if id == 0 {
            return;
        }
        if self
            .framebuffers
            .get(&id)
            .is_some_and(|fbo| fbo.target_evicted || fbo.attachments_stale)
        {
            self.refresh_framebuffer_skip(id, skip_hydrate);
        }
    }

    /// Drops the shadow target of every unbound FBO after syncing its pixels into the
    /// attachments, so an allocation that would otherwise fail can reuse the memory.
    pub(super) fn evict_inactive_fbo_targets(&mut self, protect_fbo: Option<u32>) {
        let evictable: Vec<u32> = self
            .framebuffers
            .iter()
            .filter(|(id, fbo)| {
                **id != self.bound_draw_fbo
                    && **id != self.bound_read_fbo
                    && Some(**id) != protect_fbo
                    && fbo.target_byte_size() > 0
            })
            .map(|(id, _)| *id)
            .collect();
        for id in evictable {
            // A stale target no longer matches its attachments, so only live pixels are flushed.
            let stale = self
                .framebuffers
                .get(&id)
                .is_some_and(|fbo| fbo.attachments_stale);
            if !stale {
                self.sync_framebuffer(id);
            }
            let old = self
                .framebuffers
                .get(&id)
                .map_or(0, |fbo| fbo.target_byte_size());
            if old == 0 {
                continue;
            }
            if let Some(fbo) = self.framebuffers.get_mut(&id) {
                fbo.target = empty_target();
                fbo.msaa_slices.clear();
                fbo.target_evicted = true;
                fbo.attachments_stale = false;
            }
            #[cfg(test)]
            {
                self.fbo_target_evictions += 1;
            }
            self.adjust_memory(old, 0);
        }
    }

    /// Evicts the least-recently-used inactive FBO targets until unbound targets fit the cap.
    pub(super) fn evict_excess_inactive_fbo_targets(&mut self) {
        let mut inactive: Vec<(u32, usize, u32)> = self
            .framebuffers
            .iter()
            .filter_map(|(id, fbo)| {
                let bytes = fbo.target_byte_size();
                if *id != self.bound_draw_fbo && *id != self.bound_read_fbo && bytes > 0 {
                    Some((*id, bytes, fbo.last_use))
                } else {
                    None
                }
            })
            .collect();
        let mut total: usize = inactive.iter().map(|(_, bytes, _)| *bytes).sum();
        if total <= MAX_INACTIVE_FBO_TARGET_BYTES {
            return;
        }
        inactive.sort_by_key(|&(id, _, last_use)| (last_use, id));
        for (id, _, _) in inactive {
            if total <= MAX_INACTIVE_FBO_TARGET_BYTES {
                break;
            }
            // A stale target no longer matches its attachments, so only live pixels are flushed.
            let stale = self
                .framebuffers
                .get(&id)
                .is_some_and(|fbo| fbo.attachments_stale);
            if !stale {
                self.sync_framebuffer(id);
            }
            let old = self
                .framebuffers
                .get(&id)
                .map_or(0, |fbo| fbo.target_byte_size());
            if old == 0 {
                continue;
            }
            if let Some(fbo) = self.framebuffers.get_mut(&id) {
                fbo.target = empty_target();
                fbo.msaa_slices.clear();
                fbo.target_evicted = true;
                fbo.attachments_stale = false;
            }
            #[cfg(test)]
            {
                self.fbo_target_evictions += 1;
            }
            self.adjust_memory(old, 0);
            total = total.saturating_sub(old);
        }
    }

    /// Frees an inactive FBO's target after a detached attachment made it incomplete.
    pub(super) fn drop_framebuffer_target(&mut self, id: u32) {
        self.forget_dirty_fbo(id);
        let old = self
            .framebuffers
            .get(&id)
            .map_or(0, |fbo| fbo.target_byte_size());
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.fbo_dirty_mask = 0;
            fbo.dirty_listed = false;
            fbo.attachments_stale = false;
            if old == 0 {
                fbo.msaa_slices.clear();
                return;
            }
            fbo.target = empty_target();
            fbo.msaa_slices.clear();
            fbo.target_evicted = false;
        }
        if old != 0 {
            self.adjust_memory(old, 0);
        }
    }

    /// True when an FBO target exists and still matches its attachments.
    pub(super) fn framebuffer_target_usable(&self, id: u32) -> bool {
        self.framebuffers.get(&id).is_some_and(|fbo| {
            !fbo.target_evicted && !fbo.attachments_stale && fbo.target.byte_size() > 0
        })
    }

    /// Shape an FBO target must have for its current attachments.
    #[allow(clippy::type_complexity)]
    pub(super) fn framebuffer_shape(
        &self,
        id: u32,
    ) -> Option<(u32, u32, [ColorFormat; MAX_MRT_OUTPUTS], usize, bool, bool)> {
        let fbo = self.framebuffers.get(&id)?;
        let colors = fbo.colors;
        let depth = fbo.depth;
        let stencil = fbo.stencil;
        let mut dims: Option<(u32, u32)> = None;
        let mut plane_count = 0usize;
        for (index, attachment) in colors.iter().enumerate() {
            if let Some(attachment) = attachment {
                plane_count = index + 1;
                if dims.is_none() {
                    dims = self.attachment_dims(attachment);
                }
            }
        }
        if dims.is_none() {
            if let Some(attachment) = depth.as_ref().or(stencil.as_ref()) {
                dims = self.attachment_dims(attachment);
            }
        }
        let (width, height) = dims.unwrap_or((0, 0));
        let mut formats = [ColorFormat::Rgba8; MAX_MRT_OUTPUTS];
        for (index, attachment) in colors.iter().enumerate() {
            if let Some(attachment) = attachment {
                formats[index] = self.attachment_color_format(attachment);
            }
        }
        Some((
            width,
            height,
            formats,
            plane_count,
            depth.is_some(),
            stencil.is_some(),
        ))
    }

    /// True when `target` already has the exact planes and size `formats` requires.
    pub(super) fn target_matches_shape(
        target: &RenderTarget,
        width: u32,
        height: u32,
        formats: &[ColorFormat; MAX_MRT_OUTPUTS],
        plane_count: usize,
        has_depth: bool,
        has_stencil: bool,
    ) -> bool {
        if target.width != width
            || target.height != height
            || target.depth.is_some() != has_depth
            || target.stencil.is_some() != has_stencil
        {
            return false;
        }
        for (index, &format) in formats.iter().enumerate() {
            let expected = if index < plane_count {
                Some(format)
            } else {
                None
            };
            let actual = target.colors[index].as_ref().map(ColorPlane::format);
            if actual != expected {
                return false;
            }
        }
        true
    }

    /// True when the live target can be rehydrated in place for the current attachments.
    pub(super) fn framebuffer_target_matches_attachments(&self, id: u32) -> bool {
        let Some((width, height, formats, plane_count, has_depth, has_stencil)) =
            self.framebuffer_shape(id)
        else {
            return false;
        };
        self.framebuffers.get(&id).is_some_and(|fbo| {
            !fbo.target_evicted
                && fbo.target.byte_size() > 0
                && Self::target_matches_shape(
                    &fbo.target,
                    width,
                    height,
                    &formats,
                    plane_count,
                    has_depth,
                    has_stencil,
                )
        })
    }

    /// Mirrors a WebGL 1 combined depth-stencil point back into a cleared depth or stencil slot.
    fn restore_webgl1_depth_stencil(&mut self, id: u32) {
        if self.api != GlApi::WebGl1 {
            return;
        }
        let Some((depth, stencil)) = self
            .framebuffers
            .get(&id)
            .map(|fbo| (fbo.depth, fbo.stencil))
        else {
            return;
        };
        let restore_depth = depth.is_none()
            && stencil.is_some_and(|s| self.is_combined_depth_stencil_attachment(&s));
        let restore_stencil = stencil.is_none()
            && depth.is_some_and(|d| self.is_combined_depth_stencil_attachment(&d));
        if !restore_depth && !restore_stencil {
            return;
        }
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            if restore_depth {
                fbo.depth = stencil;
            }
            if restore_stencil {
                fbo.stencil = depth;
            }
        }
    }

    /// Rebuilds an FBO target, or drops it when an inactive FBO became incomplete.
    pub(super) fn refresh_after_attachment_change(&mut self, id: u32) {
        if id != self.bound_draw_fbo
            && id != self.bound_read_fbo
            && self.framebuffer_status_for_id(id) != constants::FRAMEBUFFER_COMPLETE
        {
            self.drop_framebuffer_target(id);
            return;
        }
        if self.framebuffer_target_matches_attachments(id) {
            if let Some(fbo) = self.framebuffers.get_mut(&id) {
                fbo.attachments_stale = true;
            }
            return;
        }
        // A shadow target that cannot fit the budget leaves the FBO logically complete;
        // readbacks then read the attachment directly instead of failing the attach call.
        let before = self.error;
        self.refresh_framebuffer(id);
        if before == constants::NO_ERROR && self.error == constants::OUT_OF_MEMORY {
            self.error = constants::NO_ERROR;
        }
    }

    /// True when `used - old + new` fits the budget, retrying once after evicting inactive
    /// FBO targets. `protect_fbo` keeps the FBO being rebuilt out of the eviction set.
    pub(super) fn fits_after_eviction(
        &mut self,
        old: usize,
        new: usize,
        protect_fbo: Option<u32>,
    ) -> bool {
        if self
            .memory_used_bytes()
            .saturating_sub(old)
            .saturating_add(new)
            <= self.max_memory_bytes
        {
            return true;
        }
        self.evict_inactive_fbo_targets(protect_fbo);
        self.memory_used_bytes()
            .saturating_sub(old)
            .saturating_add(new)
            <= self.max_memory_bytes
    }

    /// Exact GL internal format of a texture attachment level, falling back to `TexFormat`.
    pub(super) fn attachment_texture_gl_internal_format(
        &self,
        id: u32,
        face: usize,
        level: i32,
    ) -> Option<u32> {
        if level < 0 {
            return None;
        }
        let tex = self.textures.get(&id)?;
        let level = level as usize;
        let gl_ifmt = tex
            .level_gl_format(face, level)
            .map_or(0, |(gl_fmt, _)| gl_fmt);
        if gl_ifmt != 0 {
            return Some(gl_ifmt);
        }
        tex.level_format(face, level)
            .map(format_validation::gl_internal_format_for_tex_format)
    }

    /// True when an attachment format can serve as a color render target.
    fn color_attachment_renderable(&self, attachment: &Attachment) -> bool {
        let gl_ifmt = match *attachment {
            Attachment::Texture {
                id, level, face, ..
            } => match self.attachment_texture_gl_internal_format(id, face, level) {
                Some(gl_ifmt) => gl_ifmt,
                None => return true,
            },
            Attachment::Renderbuffer { id } => {
                let Some(renderbuffer) = self.renderbuffers.get(&id) else {
                    return true;
                };
                return !renderbuffer.is_depth && !renderbuffer.is_stencil;
            }
        };
        format_validation::is_color_renderable_texture_format(
            self.api,
            &self.enabled_extensions,
            gl_ifmt,
            false,
        )
    }

    /// Attachment completeness: object exists, cube faces match, and the level is complete.
    pub(super) fn attachment_texture_complete(&self, attachment: &Attachment) -> bool {
        match *attachment {
            Attachment::Texture {
                id,
                level,
                face,
                layer,
            } => {
                let Some(tex) = self.textures.get(&id) else {
                    return false;
                };
                if tex.target == TextureTarget::CubeMap && !tex.is_cube_complete() {
                    return false;
                }
                if level < 0 {
                    return false;
                }
                let level = level as usize;
                // GLES 3.0 §4.4.4: a layered attachment's layer must lie inside the level's depth.
                if matches!(tex.target, TextureTarget::Tex2DArray | TextureTarget::Tex3D) {
                    let depth = tex.level_depth(0, level);
                    if layer >= depth as usize {
                        return false;
                    }
                }
                if self.texture_is_immutable(id) {
                    let Some(levels) = tex.immutable_levels() else {
                        return false;
                    };
                    if level >= levels {
                        return false;
                    }
                    return tex
                        .level_dims(face, level)
                        .is_some_and(|(w, h)| w > 0 && h > 0);
                }
                let base = tex.sampler.base_level;
                let max_l = tex.sampler.max_level;
                if level < base || level > max_l {
                    return false;
                }
                let Some((bw, bh)) = tex.level_dims(face, base) else {
                    return false;
                };
                if bw == 0 || bh == 0 {
                    return false;
                }
                let bd = if tex.target == TextureTarget::Tex3D {
                    tex.level_depth(face, base).max(1)
                } else {
                    1
                };
                let max_dim = bw.max(bh).max(bd);
                let p = (max_dim.ilog2() as usize) + base;
                let q = p.min(max_l);
                if level > q {
                    return false;
                }
                if level != base {
                    let base_format = tex.level_format(face, base);
                    let base_gl_format = tex.level_gl_format(face, base);
                    for l in base..=q {
                        let shift = (l - base) as u32;
                        let expected = ((bw >> shift).max(1), (bh >> shift).max(1));
                        if tex.level_dims(face, l) != Some(expected)
                            || tex.level_format(face, l) != base_format
                            || tex.level_gl_format(face, l) != base_gl_format
                        {
                            return false;
                        }
                    }
                }
                true
            }
            Attachment::Renderbuffer { .. } => true,
        }
    }

    pub fn check_framebuffer_status(&mut self, target_gl: u32) -> u32 {
        let Some(id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return 0;
        };
        self.framebuffer_status_bound(id)
    }

    /// Completeness status of one bound framebuffer id, without GL target validation.
    pub(super) fn framebuffer_status_bound(&self, id: u32) -> u32 {
        if id == 0 {
            return constants::FRAMEBUFFER_COMPLETE;
        }
        self.framebuffer_status_for_id(id)
    }

    /// Completeness status of one FBO by object id.
    pub(super) fn framebuffer_status_for_id(&self, id: u32) -> u32 {
        let Some(fbo) = self.framebuffers.get(&id) else {
            return constants::FRAMEBUFFER_COMPLETE;
        };
        // WebGL 1 keeps DEPTH_STENCIL_ATTACHMENT independent: a combined image only works
        // there, and a depth or stencil point holding a different image conflicts with it.
        if self.api == GlApi::WebGl1 {
            if let Some(depth) = fbo.depth {
                if self.is_combined_depth_stencil_attachment(&depth)
                    && !fbo
                        .stencil
                        .is_some_and(|s| Self::same_attachment_image(depth, s))
                {
                    return if fbo.stencil.is_some() {
                        constants::FRAMEBUFFER_UNSUPPORTED
                    } else {
                        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
                    };
                }
            }
            if let Some(stencil) = fbo.stencil {
                if self.is_combined_depth_stencil_attachment(&stencil)
                    && !fbo
                        .depth
                        .is_some_and(|d| Self::same_attachment_image(stencil, d))
                {
                    return if fbo.depth.is_some() {
                        constants::FRAMEBUFFER_UNSUPPORTED
                    } else {
                        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
                    };
                }
            }
        }
        let mut expected: Option<(u32, u32)> = None;
        let mut attached = 0usize;
        for attachment in fbo.colors.iter().flatten() {
            attached += 1;
            if !self.attachment_exists(attachment) || !self.attachment_texture_complete(attachment)
            {
                return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            }
            if !self.color_attachment_renderable(attachment) {
                return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            }
            match self.attachment_dims(attachment) {
                Some((w, h)) if w > 0 && h > 0 => match expected {
                    None => expected = Some((w, h)),
                    Some(existing) if existing != (w, h) => {
                        return constants::FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
                    }
                    Some(_) => {}
                },
                _ => return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            }
        }
        if let Some(attachment) = fbo.depth.as_ref() {
            attached += 1;
            if !self.attachment_exists(attachment)
                || !self.depth_attachment_valid(attachment)
                || !self.attachment_texture_complete(attachment)
            {
                return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            }
            match self.attachment_dims(attachment) {
                Some((w, h)) if w > 0 && h > 0 => match expected {
                    None => expected = Some((w, h)),
                    Some(existing) if existing != (w, h) => {
                        return constants::FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
                    }
                    Some(_) => {}
                },
                _ => return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            }
        }
        if let Some(attachment) = fbo.stencil.as_ref() {
            attached += 1;
            if !self.attachment_exists(attachment)
                || !self.stencil_attachment_valid(attachment)
                || !self.attachment_texture_complete(attachment)
            {
                return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            }
            match self.attachment_dims(attachment) {
                Some((w, h)) if w > 0 && h > 0 => {
                    if expected.is_some_and(|existing| existing != (w, h)) {
                        return constants::FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
                    }
                }
                _ => return constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            }
        }
        if attached == 0 {
            return constants::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
        }
        // Every attached image must agree on sample count; textures count as single-sample.
        let mut samples: Option<u32> = None;
        for attachment in fbo
            .colors
            .iter()
            .flatten()
            .copied()
            .chain(fbo.depth)
            .chain(fbo.stencil)
        {
            let count = self.attachment_samples(&attachment);
            match samples {
                None => samples = Some(count),
                Some(existing) if existing != count => {
                    return constants::FRAMEBUFFER_INCOMPLETE_MULTISAMPLE;
                }
                Some(_) => {}
            }
        }
        // ES 3.0 §4.4.2: one image may not back two attachment points; depth and stencil
        // may share one only when they name the same image.
        let mut images: [Option<Attachment>; MAX_MRT_OUTPUTS] = [None; MAX_MRT_OUTPUTS];
        let mut image_count = 0usize;
        for color in fbo.colors.iter().flatten() {
            if images[..image_count]
                .iter()
                .flatten()
                .any(|other| Self::same_attachment_image(*other, *color))
            {
                return constants::FRAMEBUFFER_UNSUPPORTED;
            }
            if fbo
                .depth
                .is_some_and(|other| Self::same_attachment_image(other, *color))
                || fbo
                    .stencil
                    .is_some_and(|other| Self::same_attachment_image(other, *color))
            {
                return constants::FRAMEBUFFER_UNSUPPORTED;
            }
            if image_count < images.len() {
                images[image_count] = Some(*color);
                image_count += 1;
            }
        }
        if let (Some(depth), Some(stencil)) = (fbo.depth, fbo.stencil) {
            if !Self::same_attachment_image(depth, stencil) {
                return constants::FRAMEBUFFER_UNSUPPORTED;
            }
        }
        constants::FRAMEBUFFER_COMPLETE
    }

    pub fn draw_buffers(&mut self, bufs: &[u32]) {
        if bufs.is_empty() || bufs.len() > MAX_MRT_OUTPUTS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let id = self.bound_draw_fbo;
        if id == 0 {
            if bufs.len() != 1 {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            match bufs[0] {
                constants::NONE => {
                    self.default_draw_buffer = None;
                    self.draw_state_dirty = true;
                    return;
                }
                constants::BACK => {
                    self.default_draw_buffer = Some(0);
                    self.draw_state_dirty = true;
                    return;
                }
                constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT15 => {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                _ => {
                    self.set_error(constants::INVALID_ENUM);
                    return;
                }
            }
        }
        let mut mapping: [Option<usize>; MAX_MRT_OUTPUTS] = core::array::from_fn(|_| None);
        let mut previous = None;
        for (index, &buffer) in bufs.iter().enumerate() {
            mapping[index] = match buffer {
                constants::NONE => None,
                constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT15 => {
                    let attachment = (buffer - constants::COLOR_ATTACHMENT0) as usize;
                    if attachment >= MAX_MRT_OUTPUTS {
                        self.set_error(constants::INVALID_VALUE);
                        return;
                    }
                    if previous.is_some_and(|value| attachment <= value) {
                        self.set_error(constants::INVALID_OPERATION);
                        return;
                    }
                    previous = Some(attachment);
                    Some(attachment)
                }
                constants::BACK => {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                _ => {
                    self.set_error(constants::INVALID_ENUM);
                    return;
                }
            };
        }
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.draw_buffers = mapping;
            fbo.draw_buffers_explicit = true;
        }
    }

    pub fn read_buffer(&mut self, src: u32) {
        let id = self.bound_read_fbo;
        let mapped = match src {
            constants::NONE => ReadBuffer::None,
            constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT15 => {
                if id == 0 {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                let attachment = (src - constants::COLOR_ATTACHMENT0) as usize;
                if attachment >= MAX_MRT_OUTPUTS {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                ReadBuffer::Attachment(attachment)
            }
            constants::BACK => {
                if id != 0 {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                ReadBuffer::Attachment(0)
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        if id == 0 {
            self.default_read_buffer = mapped;
            return;
        }
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.read_buffer = mapped;
        }
    }

    /// Color plane the read paths sample, or `None` when `READ_BUFFER` is `NONE`.
    pub(super) fn read_plane(&self, fbo_id: u32) -> Option<usize> {
        let selection = if fbo_id == 0 {
            self.default_read_buffer
        } else {
            self.framebuffers
                .get(&fbo_id)
                .map_or(ReadBuffer::Default, |fbo| fbo.read_buffer)
        };
        match selection {
            ReadBuffer::Default => Some(0),
            ReadBuffer::None => None,
            ReadBuffer::Attachment(index) => Some(index),
        }
    }

    /// True when the selected read plane names an attached image with storage.
    pub(super) fn read_plane_has_image(&self, fbo_id: u32, plane: usize) -> bool {
        if fbo_id == 0 {
            return true;
        }
        self.plane_attachment(fbo_id, plane)
            .is_some_and(|attachment| self.attachment_exists(&attachment))
    }

    /// Resolves the read plane, raising `INVALID_OPERATION` when `READ_BUFFER` is `NONE`
    /// or has no attached image.
    pub(super) fn require_read_plane(&mut self, fbo_id: u32) -> Option<usize> {
        let plane = self.read_plane(fbo_id);
        if plane.is_none() || !plane.is_some_and(|plane| self.read_plane_has_image(fbo_id, plane)) {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        plane
    }

    /// Color plane draw-buffer slot `slot` writes, or `None` when the slot is `NONE`.
    pub(super) fn draw_buffer_plane(&self, fbo_id: u32, slot: usize) -> Option<usize> {
        if fbo_id == 0 {
            // The default framebuffer has one draw buffer; every later slot stays `NONE`.
            return if slot == 0 {
                self.default_draw_buffer
            } else {
                None
            };
        }
        self.framebuffers
            .get(&fbo_id)
            .and_then(|fbo| fbo.draw_buffers.get(slot).copied().flatten())
    }

    /// Byte offset of a renderbuffer's stencil plane inside `data`; depth-stencil
    /// renderbuffers append one stencil byte per texel after their f32 depth plane.
    fn renderbuffer_stencil_offset(rb: &RenderbufferObject) -> usize {
        if rb.is_depth && rb.is_stencil {
            (rb.width as usize)
                .saturating_mul(rb.height as usize)
                .saturating_mul(4)
        } else {
            0
        }
    }

    /// `glInvalidateFramebuffer`: validated no-op; contents become undefined per spec.
    pub fn invalidate_framebuffer(&mut self, target_gl: u32, attachments: &[u32]) {
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if let Some(code) = Self::invalidate_attachments_error(fbo_id == 0, attachments) {
            self.set_error(code);
        }
    }

    /// `glInvalidateSubFramebuffer`: validated no-op; contents become undefined per spec.
    pub fn invalidate_sub_framebuffer(
        &mut self,
        target_gl: u32,
        attachments: &[u32],
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        // `x`/`y` are accepted unvalidated: they do not affect the no-op outcome.
        let _ = (x, y);
        if let Some(code) = Self::invalidate_attachments_error(fbo_id == 0, attachments) {
            self.set_error(code);
        }
    }

    /// Error code for an invalidate attachment list: unknown tokens are `INVALID_ENUM`,
    /// while recognized attachment enums on the wrong framebuffer kind or past
    /// `MAX_COLOR_ATTACHMENTS` are `INVALID_OPERATION`.
    pub(super) fn invalidate_attachments_error(
        default_fbo: bool,
        attachments: &[u32],
    ) -> Option<u32> {
        let mut operation_error = false;
        for &attachment in attachments {
            let color_index = (constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT0 + 15)
                .contains(&attachment)
                .then(|| attachment - constants::COLOR_ATTACHMENT0);
            let default_token = matches!(
                attachment,
                constants::COLOR | constants::DEPTH | constants::STENCIL
            );
            let attachment_token = color_index.is_some()
                || matches!(
                    attachment,
                    constants::DEPTH_ATTACHMENT
                        | constants::STENCIL_ATTACHMENT
                        | constants::DEPTH_STENCIL_ATTACHMENT
                );
            if !default_token && !attachment_token {
                return Some(constants::INVALID_ENUM);
            }
            if color_index.is_some_and(|index| index as usize >= MAX_MRT_OUTPUTS)
                || (default_fbo && attachment_token)
                || (!default_fbo && default_token)
            {
                operation_error = true;
            }
        }
        operation_error.then_some(constants::INVALID_OPERATION)
    }

    pub fn create_renderbuffer(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<RenderbufferObject>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.renderbuffers.insert(
            id,
            RenderbufferObject {
                width: 0,
                height: 0,
                data: Vec::new(),
                is_float: false,
                is_depth: false,
                is_stencil: false,
                zeroed: true,
                samples: 0,
                internal_fmt: constants::RGBA4,
                ever_bound: false,
            },
        );
        id
    }

    pub fn delete_renderbuffer(&mut self, id: u32) {
        let affected: Vec<u32> = self
            .framebuffers
            .keys()
            .copied()
            .filter(|fbo_id| self.fbo_uses_renderbuffer(*fbo_id, id))
            .collect();
        for &fbo_id in &affected {
            self.sync_framebuffer(fbo_id);
        }
        let removed = self
            .renderbuffers
            .remove(&id)
            .map_or(0, |r| renderbuffer_bytes(&r));
        self.adjust_memory(removed, 0);
        if self.bound_renderbuffer == id {
            self.bound_renderbuffer = 0;
        }
        for fbo in self.framebuffers.values_mut() {
            for attachment in &mut fbo.colors {
                if matches!(attachment, Some(Attachment::Renderbuffer { id: r }) if *r == id) {
                    *attachment = None;
                }
            }
            if matches!(fbo.depth, Some(Attachment::Renderbuffer { id: r }) if r == id) {
                fbo.depth = None;
            }
            if matches!(fbo.stencil, Some(Attachment::Renderbuffer { id: r }) if r == id) {
                fbo.stencil = None;
            }
        }
        for fbo_id in affected {
            self.restore_webgl1_depth_stencil(fbo_id);
            self.refresh_after_attachment_change(fbo_id);
        }
    }

    pub fn bind_renderbuffer(&mut self, target_gl: u32, id: u32) {
        if target_gl != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if id != 0 {
            let Some(rb) = self.renderbuffers.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            rb.ever_bound = true;
        }
        self.bound_renderbuffer = id;
    }

    /// Flushes every other attachment of the FBOs using `rb_id` and discards their pending
    /// writes into `rb_id`, so its re-specified storage never inherits old contents.
    fn prepare_renderbuffer_restorage(&mut self, rb_id: u32) -> Vec<u32> {
        let affected = self.framebuffers_using_renderbuffer(rb_id);
        for &fbo_id in &affected {
            let rb_mask = self.framebuffers.get(&fbo_id).map_or(0, |fbo| {
                let mut mask = 0u8;
                for (index, attachment) in fbo.colors.iter().enumerate() {
                    if matches!(attachment, Some(Attachment::Renderbuffer { id }) if *id == rb_id) {
                        mask |= 1u8 << index;
                    }
                }
                if matches!(fbo.depth, Some(Attachment::Renderbuffer { id }) if id == rb_id) {
                    mask |= FBO_DEPTH_DIRTY_BIT;
                }
                if matches!(fbo.stencil, Some(Attachment::Renderbuffer { id }) if id == rb_id) {
                    mask |= FBO_STENCIL_DIRTY_BIT;
                }
                mask
            });
            if rb_mask == 0 {
                continue;
            }
            let other_dirty = self
                .framebuffers
                .get(&fbo_id)
                .map_or(0, |fbo| fbo.fbo_dirty_mask & !rb_mask);
            if other_dirty != 0 {
                self.sync_fbo_mask(fbo_id, other_dirty);
            }
            let old_slices = self.framebuffers.get(&fbo_id).map_or(0, |fbo| {
                fbo.msaa_slices.iter().map(RenderTarget::byte_size).sum()
            });
            if old_slices != 0 {
                if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
                    fbo.msaa_slices.clear();
                }
                self.adjust_memory(old_slices, 0);
            }
            if let Some(fbo) = self.framebuffers.get_mut(&fbo_id) {
                fbo.fbo_dirty_mask &= !rb_mask;
            }
        }
        affected
    }

    pub fn renderbuffer_storage(
        &mut self,
        target_gl: u32,
        internal_fmt: u32,
        width: i32,
        height: i32,
    ) {
        if target_gl != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let max_side = self.max_allocatable_side();
        if width < 0 || height < 0 || width as u32 > max_side || height as u32 > max_side {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if let Err(code) = format_validation::validate_renderbuffer_internal_format(
            self.api,
            &self.enabled_extensions,
            internal_fmt,
        ) {
            self.set_error(code);
            return;
        }
        let Some((is_float, is_depth, is_stencil, bpp)) = renderbuffer_format(internal_fmt) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let id = self.bound_renderbuffer;
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let pixels = (width as usize).saturating_mul(height as usize);
        let stencil_extra = usize::from(is_depth && is_stencil).saturating_mul(pixels);
        let bytes = pixels.saturating_mul(bpp).saturating_add(stencil_extra);
        let old = self.renderbuffers.get(&id).map_or(0, |r| r.data.len());
        if !self.fits_after_eviction(old, bytes, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let affected = self.prepare_renderbuffer_restorage(id);
        if let Some(renderbuffer) = self.renderbuffers.get_mut(&id) {
            renderbuffer.width = width as u32;
            renderbuffer.height = height as u32;
            renderbuffer.data = vec![0; bytes];
            renderbuffer.is_float = is_float;
            renderbuffer.is_depth = is_depth;
            renderbuffer.is_stencil = is_stencil;
            renderbuffer.zeroed = true;
            renderbuffer.samples = 0;
            renderbuffer.internal_fmt = internal_fmt;
        }
        self.adjust_memory(old, bytes);
        // A re-specified renderbuffer changes the size of every FBO that attaches it.
        for fbo_id in affected {
            self.refresh_framebuffer(fbo_id);
        }
    }

    /// `glRenderbufferStorageMultisample`: validates the sample count and re-specifies storage.
    pub fn renderbuffer_storage_multisample(
        &mut self,
        target_gl: u32,
        samples: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
    ) {
        if self.lost() {
            return;
        }
        if target_gl != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if samples < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        // GLES 3.0 requires `samples <= MAX_SAMPLES`; the renderer advertises four.
        if samples as u32 > MAX_SAMPLES {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if let Err(code) = format_validation::validate_renderbuffer_internal_format(
            self.api,
            &self.enabled_extensions,
            internal_fmt,
        ) {
            self.set_error(code);
            return;
        }
        let Some((is_float, is_depth, is_stencil, bpp)) = renderbuffer_format(internal_fmt) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if internal_fmt == constants::DEPTH_STENCIL && samples > 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let max_side = self.max_allocatable_side();
        if width as u32 > max_side || height as u32 > max_side {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let id = self.bound_renderbuffer;
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let pixels = (width as usize).saturating_mul(height as usize);
        let stencil_extra = usize::from(is_depth && is_stencil).saturating_mul(pixels);
        let bytes = pixels.saturating_mul(bpp).saturating_add(stencil_extra);
        let old = self.renderbuffers.get(&id).map_or(0, |r| r.data.len());
        if !self.fits_after_eviction(old, bytes, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let affected = self.prepare_renderbuffer_restorage(id);
        if let Some(renderbuffer) = self.renderbuffers.get_mut(&id) {
            renderbuffer.width = width as u32;
            renderbuffer.height = height as u32;
            renderbuffer.data = vec![0; bytes];
            renderbuffer.is_float = is_float;
            renderbuffer.is_depth = is_depth;
            renderbuffer.is_stencil = is_stencil;
            renderbuffer.zeroed = true;
            renderbuffer.samples = samples as u32;
            renderbuffer.internal_fmt = internal_fmt;
        }
        self.adjust_memory(old, bytes);
        for fbo_id in affected {
            self.refresh_framebuffer(fbo_id);
        }
    }

    /// True when the default drawing buffer is smaller than the logical canvas.
    pub(super) fn display_capped(&self) -> bool {
        let (bw, bh) = (self.default_target.width, self.default_target.height);
        bw != self.logical_width || bh != self.logical_height
    }

    /// Maps one logical drawing-buffer coordinate onto its backing pixel, floored.
    pub(super) fn to_backing(value: i32, logical: u32, backing: u32) -> i32 {
        if logical == 0 {
            return 0;
        }
        (i64::from(value) * i64::from(backing)).div_euclid(i64::from(logical)) as i32
    }

    /// Maps a logical `[x, y, w, h]` rect onto backing pixels, extents included.
    pub(super) fn backing_rect(&self, rect: [i32; 4]) -> [i32; 4] {
        if !self.display_capped() {
            return rect;
        }
        let (lw, lh) = (self.logical_width, self.logical_height);
        let (bw, bh) = (self.default_target.width, self.default_target.height);
        let x0 = Self::to_backing(rect[0], lw, bw);
        let y0 = Self::to_backing(rect[1], lh, bh);
        let x1 = Self::to_backing(rect[0].saturating_add(rect[2]), lw, bw);
        let y1 = Self::to_backing(rect[1].saturating_add(rect[3]), lh, bh);
        [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
    }

    pub(super) fn scissor_rect(&self) -> Rect {
        // The scissor is logical state, but every caller clips a backing plane with it.
        let rect = if self.bound_draw_fbo == 0 {
            self.backing_rect(self.scissor_box)
        } else {
            self.scissor_box
        };
        Rect {
            x: rect[0],
            y: rect[1],
            w: rect[2],
            h: rect[3],
        }
    }

    /// Uploads every dirty color plane and depth/stencil attachment of one FBO.
    pub(super) fn sync_framebuffer(&mut self, id: u32) {
        if id == 0 {
            return;
        }
        let Some(mask) = self.framebuffers.get(&id).map(|fbo| fbo.fbo_dirty_mask) else {
            return;
        };
        if mask != 0 {
            self.sync_fbo_mask(id, mask);
        }
    }

    /// Records `id` as having dirty planes, listing it while a dirty texture attachment exists.
    #[inline(never)]
    pub(super) fn mark_fbo_dirty_mask(&mut self, id: u32, mask: u8) {
        if id == 0 || mask == 0 {
            return;
        }
        self.adjust_fbo_color_attachments(id, mask);
        let mut add = false;
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.fbo_dirty_mask |= mask;
            if !fbo.dirty_listed && Self::dirty_texture_mask(fbo, mask) != 0 {
                fbo.dirty_listed = true;
                add = true;
            }
        }
        if add {
            self.dirty_fbos.push(id);
        }
        if self.framebuffers.len() > 1 {
            type InvalidatePlanes = fn(&mut GlContext, u32, u8);
            let invalidate: InvalidatePlanes =
                core::hint::black_box(GlContext::invalidate_other_fbos_for_planes);
            invalidate(self, id, mask);
        }
    }

    /// Drops `id` from the dirty list once no dirty texture attachment remains.
    pub(super) fn forget_dirty_fbo(&mut self, id: u32) {
        if let Some(position) = self.dirty_fbos.iter().position(|&fbo_id| fbo_id == id) {
            self.dirty_fbos.swap_remove(position);
        }
        if let Some(fbo) = self.framebuffers.get_mut(&id) {
            fbo.dirty_listed = false;
        }
    }

    /// Dirty bits of `fbo` that name a texture attachment, which a sampler can observe.
    pub(super) fn dirty_texture_mask(fbo: &FramebufferObject, mask: u8) -> u8 {
        let mut out = 0u8;
        for (index, attachment) in fbo.colors.iter().enumerate() {
            if mask & (1u8 << index) != 0 && matches!(attachment, Some(Attachment::Texture { .. }))
            {
                out |= 1u8 << index;
            }
        }
        if mask & FBO_DEPTH_DIRTY_BIT != 0 && matches!(fbo.depth, Some(Attachment::Texture { .. }))
        {
            out |= FBO_DEPTH_DIRTY_BIT;
        }
        if mask & FBO_STENCIL_DIRTY_BIT != 0
            && matches!(fbo.stencil, Some(Attachment::Texture { .. }))
        {
            out |= FBO_STENCIL_DIRTY_BIT;
        }
        out
    }

    /// Color planes the current draw state will mark dirty on `id`.
    pub(super) fn draw_color_dirty_mask(&self, id: u32) -> u8 {
        if id == 0 || !self.draw_state.color_mask.iter().any(|&mask| mask) {
            return 0;
        }
        let Some(fbo) = self.framebuffers.get(&id) else {
            return 0;
        };
        let mut mask = 0u8;
        for slot in fbo.draw_buffers.iter().flatten() {
            let index = *slot;
            if index < MAX_MRT_OUTPUTS && fbo.target.colors.get(index).is_some_and(Option::is_some)
            {
                mask |= 1u8 << index;
            }
        }
        mask
    }

    /// Depth and stencil planes the current draw state will mark dirty on `id`.
    pub(super) fn draw_depth_stencil_dirty_mask(&self, id: u32) -> u8 {
        if id == 0 {
            return 0;
        }
        let state = &self.draw_state;
        let writes_depth = state.depth.test_enabled && state.depth.write_mask;
        let writes_stencil = state.stencil.enabled
            && (state.stencil.front.write_mask != 0 || state.stencil.back.write_mask != 0);
        let Some(fbo) = self.framebuffers.get(&id) else {
            return 0;
        };
        let mut mask = 0u8;
        if writes_depth && fbo.target.depth.is_some() {
            mask |= FBO_DEPTH_DIRTY_BIT;
        }
        if writes_stencil && fbo.target.stencil.is_some() {
            mask |= FBO_STENCIL_DIRTY_BIT;
        }
        mask
    }

    /// Marks the planes a draw wrote as dirty, limited to the FBO's attached planes.
    pub(super) fn mark_fbo_draw_dirty(&mut self, id: u32) {
        let mask = self.draw_color_dirty_mask(id) | self.draw_depth_stencil_dirty_mask(id);
        self.mark_fbo_dirty_mask(id, mask);
    }

    /// Marks only the depth/stencil planes when color planes were marked before the draw.
    pub(super) fn mark_fbo_draw_depth_stencil_dirty(&mut self, id: u32) {
        let mask = self.draw_depth_stencil_dirty_mask(id);
        self.mark_fbo_dirty_mask(id, mask);
    }

    /// True when a plane in `color_mask` shares its payload with its attached texture.
    pub(super) fn fbo_has_shared_color_attachment(&self, id: u32, color_mask: u8) -> bool {
        let Some(fbo) = self.framebuffers.get(&id) else {
            return false;
        };
        for index in 0..MAX_MRT_OUTPUTS {
            if color_mask & (1u8 << index) == 0 {
                continue;
            }
            let Some(Attachment::Texture {
                id: tex_id,
                level,
                face,
                layer,
            }) = fbo.colors[index]
            else {
                continue;
            };
            if layer > 0 {
                continue;
            }
            let Some(plane) = fbo.target.colors.get(index).and_then(Option::as_ref) else {
                continue;
            };
            let Some(tex) = self.textures.get(&tex_id) else {
                continue;
            };
            if matches!(tex.target, TextureTarget::Tex2DArray | TextureTarget::Tex3D) {
                continue;
            }
            let level = level.max(0) as usize;
            let shared = match plane {
                ColorPlane::Rgba32F(plane_rc) => tex
                    .shared_topdown_f32(face, level, fbo.target.width, fbo.target.height)
                    .is_some_and(|shared| Rc::ptr_eq(shared, plane_rc)),
                ColorPlane::Rgba16F(plane_rc) => tex
                    .shared_topdown_f16(face, level, fbo.target.width, fbo.target.height)
                    .is_some_and(|shared| Rc::ptr_eq(shared, plane_rc)),
                ColorPlane::Rgba8(px) => Rc::strong_count(px.shared_rc()) > 1,
            };
            if shared {
                return true;
            }
        }
        false
    }

    /// Drops stale shared float payloads before an FBO's color or depth planes are written.
    /// A balanced sync shares the FBO plane's `Rc` into its texture; releasing that texture
    /// reference first keeps the next write in place. Sampled textures stay shared so
    /// feedback loops keep copy-on-write, and callers mark released planes dirty so reads
    /// re-sync them.
    #[inline(never)]
    pub(super) fn release_stale_fbo_shared_tex(
        &mut self,
        fbo_id: u32,
        color_mask: u8,
        sampled: &[u32],
    ) -> bool {
        if fbo_id == 0 || color_mask == 0 {
            return false;
        }
        let mut released = false;
        for index in 0..MAX_MRT_OUTPUTS {
            if color_mask & (1u8 << index) == 0 {
                continue;
            }
            let Some((tex_id, face, level, plane)) =
                self.framebuffers.get(&fbo_id).and_then(|fbo| {
                    let Some(Attachment::Texture {
                        id: tex_id,
                        level,
                        face,
                        layer,
                    }) = fbo.colors[index]
                    else {
                        return None;
                    };
                    if layer > 0 {
                        return None;
                    }
                    let plane = fbo
                        .target
                        .colors
                        .get(index)
                        .and_then(Option::as_ref)?
                        .clone();
                    Some((tex_id, face, level.max(0) as usize, plane))
                })
            else {
                continue;
            };
            if sampled.contains(&tex_id) {
                continue;
            }
            let Some(texture) = self.textures.get_mut(&tex_id) else {
                continue;
            };
            if matches!(
                texture.target,
                TextureTarget::Tex2DArray | TextureTarget::Tex3D
            ) {
                continue;
            }
            let old_bytes = texture.byte_size();
            let detached = match &plane {
                ColorPlane::Rgba32F(plane_rc) => {
                    texture.detach_shared_f32_level(face, level, plane_rc)
                }
                ColorPlane::Rgba16F(plane_rc) => {
                    texture.detach_shared_f16_level(face, level, plane_rc)
                }
                ColorPlane::Rgba8(px) => {
                    texture.detach_shared_u8_level(face, level, px.shared_rc())
                }
            };
            if detached {
                let new_bytes = texture.byte_size();
                replace_counter_bytes(&mut self.memory_bytes, old_bytes, new_bytes);
                released = true;
            }
        }
        let shared_depth = if color_mask & FBO_DEPTH_DIRTY_BIT == 0 {
            None
        } else {
            self.framebuffers.get(&fbo_id).and_then(|fbo| {
                let Some(Attachment::Texture {
                    id,
                    level,
                    face,
                    layer,
                }) = fbo.depth
                else {
                    return None;
                };
                if layer > 0 || sampled.contains(&id) {
                    return None;
                }
                let plane_rc = fbo.target.depth.as_ref()?;
                Some((id, face, level.max(0) as usize, Rc::clone(plane_rc)))
            })
        };
        let Some((tex_id, face, level, plane_rc)) = shared_depth else {
            return released;
        };
        let Some(texture) = self.textures.get_mut(&tex_id) else {
            return released;
        };
        let old_bytes = texture.byte_size();
        if texture.detach_shared_depth_level(face, level, &plane_rc) {
            let new_bytes = texture.byte_size();
            replace_counter_bytes(&mut self.memory_bytes, old_bytes, new_bytes);
            released = true;
        }
        released
    }

    /// Uploads the selected dirty bits of one FBO into their attached textures/renderbuffers.
    pub(super) fn sync_fbo_mask(&mut self, id: u32, mask: u8) {
        let color_bits = ((1u16 << MAX_MRT_OUTPUTS) - 1) as u8;
        let color_mask = self
            .framebuffers
            .get(&id)
            .map_or(0, |fbo| fbo.fbo_dirty_mask & mask & color_bits);
        if color_mask != 0 {
            self.adjust_fbo_color_attachments(id, color_mask);
        }
        let mut written = [None; MAX_MRT_OUTPUTS + 2];
        let y_flip_store = self.quality.vrs_2x2;
        let clean = {
            let Some(fbo) = self.framebuffers.get_mut(&id) else {
                self.forget_dirty_fbo(id);
                return;
            };
            let sync_mask = fbo.fbo_dirty_mask & mask;
            if sync_mask == 0 {
                return;
            }
            let colors = fbo.colors;
            let depth = fbo.depth;
            let stencil = fbo.stencil;
            let (width, height) = (fbo.target.width, fbo.target.height);
            if sync_mask & FBO_DEPTH_DIRTY_BIT != 0 {
                fbo.target.materialize_depth();
            }
            if sync_mask & FBO_STENCIL_DIRTY_BIT != 0 {
                fbo.target.materialize_stencil();
            }
            for index in 0..MAX_MRT_OUTPUTS {
                if sync_mask & (1u8 << index) == 0 {
                    continue;
                }
                let Some(attachment) = colors[index] else {
                    continue;
                };
                let Some(plane) = fbo.target.colors.get(index).and_then(Option::as_ref) else {
                    continue;
                };
                written[index] = Some(attachment);
                #[cfg(test)]
                {
                    self.fbo_sync_color_uploads += 1;
                }
                Self::sync_color_plane_to_attachment(
                    attachment,
                    plane,
                    width,
                    height,
                    y_flip_store,
                    &mut self.textures,
                    &mut self.renderbuffers,
                    &mut self.memory_bytes,
                );
            }
            if sync_mask & FBO_DEPTH_DIRTY_BIT != 0 {
                if let Some(depth_buf) = fbo.target.depth.as_ref() {
                    written[MAX_MRT_OUTPUTS] = depth;
                    #[cfg(test)]
                    {
                        self.fbo_sync_depth_uploads += 1;
                    }
                    Self::sync_depth_plane_to_attachment(
                        depth,
                        depth_buf,
                        width,
                        height,
                        y_flip_store,
                        &mut self.textures,
                        &mut self.renderbuffers,
                        &mut self.memory_bytes,
                    );
                }
            }
            if sync_mask & FBO_STENCIL_DIRTY_BIT != 0 {
                if let (Some(stencil_buf), Some(Attachment::Renderbuffer { id: rb_id })) =
                    (fbo.target.stencil.as_ref(), stencil)
                {
                    written[MAX_MRT_OUTPUTS + 1] = Some(Attachment::Renderbuffer { id: rb_id });
                    if let Some(rb) = self.renderbuffers.get_mut(&rb_id) {
                        let pixels = (rb.width as usize).saturating_mul(rb.height as usize);
                        let offset = Self::renderbuffer_stencil_offset(rb);
                        if rb.zeroed && offset != 0 {
                            // WebGL initializes depth renderbuffers to 1.0 before any depth write.
                            let one = 1.0f32.to_le_bytes();
                            for bytes in rb.data[..offset].chunks_exact_mut(4) {
                                bytes.copy_from_slice(&one);
                            }
                        }
                        let available = rb.data.len().saturating_sub(offset);
                        let count = stencil_buf.len().min(pixels).min(available);
                        rb.data[offset..offset + count].copy_from_slice(&stencil_buf[..count]);
                        rb.zeroed = false;
                    }
                }
            }
            fbo.fbo_dirty_mask &= !sync_mask;
            let clean = Self::dirty_texture_mask(fbo, fbo.fbo_dirty_mask) == 0;
            fbo.dirty_listed = !clean;
            clean
        };
        if clean {
            self.forget_dirty_fbo(id);
        }
        let multi_fbo = self.framebuffers.len() > 1;
        for attachment in written.into_iter().flatten() {
            if let Attachment::Texture {
                id: tex_id, level, ..
            } = attachment
            {
                self.set_texture_level_zero(tex_id, level.max(0) as usize, false);
            }
            if multi_fbo {
                self.invalidate_other_fbo_targets(id, attachment);
            }
        }
    }

    /// Uploads one color plane into its attached texture or renderbuffer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_color_plane_to_attachment(
        attachment: Attachment,
        plane: &ColorPlane,
        width: u32,
        height: u32,
        y_flip_store: bool,
        textures: &mut IdMap<Texture>,
        renderbuffers: &mut IdMap<RenderbufferObject>,
        memory_bytes: &mut usize,
    ) {
        match (attachment, plane) {
            (
                Attachment::Texture {
                    id: tex_id,
                    level,
                    face,
                    layer,
                },
                ColorPlane::Rgba8(buf),
            ) => {
                let Some(texture) = textures.get_mut(&tex_id) else {
                    return;
                };
                let level = level.max(0) as usize;
                // Skip a stale-size writeback so resizing an attachment never shrinks it back.
                if texture.level_dims(face, level) != Some((width, height)) {
                    return;
                }
                let layered = layer > 0
                    || matches!(
                        texture.target,
                        TextureTarget::Tex2DArray | TextureTarget::Tex3D
                    );
                let texels = (width as usize).saturating_mul(height as usize);
                let format = texture.level_format(face, level);
                let gl_ifmt = texture.level_gl_format(face, level).map_or(0, |(f, _)| f);
                let gl_ifmt = if gl_ifmt != 0 {
                    gl_ifmt
                } else {
                    format
                        .map(format_validation::gl_internal_format_for_tex_format)
                        .unwrap_or(0)
                };
                let reused_bytes;
                let needs_adjust = attachment_rgba8_needs_adjust(gl_ifmt);
                let format_matches = match format {
                    Some(TexFormat::Rgba8) => !buf.srgb,
                    Some(f) if f.is_srgb() => buf.srgb,
                    _ => false,
                };
                if y_flip_store
                    && !layered
                    && !needs_adjust
                    && format_matches
                    && texture.target == TextureTarget::Tex2D
                    && buf.bytes.len() == texels.saturating_mul(4)
                {
                    let reuse = texture.level_bytes(face, level) == texels.saturating_mul(4);
                    let old_bytes = if reuse { 0 } else { texture.byte_size() };
                    let shared = Rc::clone(buf.shared_rc());
                    texture.install_rgba8_topdown_shared(face, level, width, height, shared);
                    if !reuse {
                        let new_bytes = texture.byte_size();
                        replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
                    }
                    return;
                }
                let pixels: &[u8] = if needs_adjust {
                    let mut copy = buf.bytes.clone();
                    adjust_rgba8_slice(&mut copy, gl_ifmt);
                    reused_bytes = copy;
                    &reused_bytes
                } else {
                    &buf.bytes
                };
                let reuse = !layered
                    && (format == Some(TexFormat::Rgba8) || format.is_some_and(TexFormat::is_srgb))
                    && texture.level_bytes(face, level) == texels.saturating_mul(4);
                let old_bytes = if reuse { 0 } else { texture.byte_size() };
                if layered {
                    texture.upload_layer_rgba8_flipped(level, layer, width, height, pixels);
                } else {
                    texture.upload_2d_flipped(face, level, width, height, pixels);
                }
                if !reuse {
                    let new_bytes = texture.byte_size();
                    replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
                }
            }
            (
                Attachment::Texture {
                    id: tex_id,
                    level,
                    face,
                    layer,
                },
                ColorPlane::Rgba32F(buf),
            ) => {
                let Some(texture) = textures.get_mut(&tex_id) else {
                    return;
                };
                let level = level.max(0) as usize;
                if texture.level_dims(face, level) != Some((width, height)) {
                    return;
                }
                let layered = layer > 0
                    || matches!(
                        texture.target,
                        TextureTarget::Tex2DArray | TextureTarget::Tex3D
                    );
                let format = texture.level_format(face, level);
                let is_f16 = format == Some(TexFormat::Rgba16F);
                let gl_ifmt = texture.level_gl_format(face, level).map_or(0, |(f, _)| f);
                let gl_ifmt = if gl_ifmt != 0 {
                    gl_ifmt
                } else {
                    format
                        .map(format_validation::gl_internal_format_for_tex_format)
                        .unwrap_or(0)
                };
                let masked_f16_channels = if is_f16 {
                    match gl_ifmt {
                        constants::R16F => 1u8,
                        constants::RG16F => 2,
                        constants::RGB16F => 3,
                        _ => 0,
                    }
                } else {
                    0
                };
                if masked_f16_channels != 0 {
                    let texels = (width as usize).saturating_mul(height as usize);
                    let reuse =
                        !layered && texture.level_bytes(face, level) == texels.saturating_mul(8);
                    let old_bytes = if reuse { 0 } else { texture.byte_size() };
                    if layered {
                        texture.upload_layer_rgba16f_flipped_masked(
                            level,
                            layer,
                            width,
                            height,
                            buf.as_slice(),
                            masked_f16_channels,
                        );
                    } else {
                        texture.upload_rgba16f_flipped_masked(
                            face,
                            level,
                            width,
                            height,
                            buf.as_slice(),
                            masked_f16_channels,
                        );
                    }
                    if !reuse {
                        let new_bytes = texture.byte_size();
                        replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
                    }
                    return;
                }
                let adjusted: Option<Vec<f32>> = if attachment_rgba8_needs_adjust(gl_ifmt) {
                    let mut copy = buf.as_slice().to_vec();
                    adjust_rgba32f_slice(&mut copy, gl_ifmt);
                    Some(copy)
                } else {
                    None
                };
                let floats = adjusted.as_deref().unwrap_or(buf.as_slice());
                if let Some(fmt) = format.filter(|f| f.is_integer()) {
                    let old_bytes = texture.byte_size();
                    if layered {
                        texture
                            .upload_layer_integer_flipped(level, layer, width, height, fmt, floats);
                    } else {
                        texture.upload_integer_flipped(face, level, width, height, fmt, floats);
                    }
                    let new_bytes = texture.byte_size();
                    replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
                    return;
                }
                let texels = (width as usize).saturating_mul(height as usize);
                if y_flip_store && !layered && adjusted.is_none() {
                    if let Some(fmt) =
                        format.filter(|f| *f == TexFormat::Rgba16F || *f == TexFormat::Rgba32F)
                    {
                        let reuse = texture.level_bytes(face, level) == texels.saturating_mul(16);
                        let old_bytes = if reuse { 0 } else { texture.byte_size() };
                        let shared = usize::from(buf.len() == texels.saturating_mul(4));
                        INSTALL_RGBA32F_TOPDOWN[shared](
                            texture, face, level, width, height, fmt, buf,
                        );
                        if !reuse {
                            let new_bytes = texture.byte_size();
                            replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
                        }
                        return;
                    }
                }
                let reuse = !layered
                    && if is_f16 {
                        texture.level_bytes(face, level) == texels.saturating_mul(8)
                    } else {
                        format == Some(TexFormat::Rgba32F)
                            && texture.level_bytes(face, level) == texels.saturating_mul(16)
                    };
                let old_bytes = if reuse { 0 } else { texture.byte_size() };
                let flipped = usize::from(is_f16);
                if layered {
                    UPLOAD_FLIPPED_LAYER[flipped](texture, level, layer, width, height, floats);
                } else {
                    UPLOAD_FLIPPED_2D[flipped](texture, face, level, width, height, floats);
                }
                if !reuse {
                    let new_bytes = texture.byte_size();
                    replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
                }
            }
            (Attachment::Renderbuffer { id: rb_id }, ColorPlane::Rgba8(buf)) => {
                if let Some(rb) = renderbuffers.get_mut(&rb_id) {
                    let count = buf.bytes.len().min(rb.data.len());
                    if attachment_rgba8_needs_adjust(rb.internal_fmt) {
                        let mut adjusted = buf.bytes[..count].to_vec();
                        adjust_rgba8_slice(&mut adjusted, rb.internal_fmt);
                        rb.data[..count].copy_from_slice(&adjusted);
                    } else {
                        rb.data[..count].copy_from_slice(&buf.bytes[..count]);
                    }
                    rb.zeroed = false;
                }
            }
            (
                Attachment::Texture {
                    id: tex_id,
                    level,
                    face,
                    layer,
                },
                ColorPlane::Rgba16F(buf),
            ) => {
                let Some(texture) = textures.get_mut(&tex_id) else {
                    return;
                };
                let level = level.max(0) as usize;
                if texture.level_dims(face, level) != Some((width, height)) {
                    return;
                }
                let layered = layer > 0
                    || matches!(
                        texture.target,
                        TextureTarget::Tex2DArray | TextureTarget::Tex3D
                    );
                let format = texture.level_format(face, level);
                let gl_ifmt = texture.level_gl_format(face, level).map_or(0, |(f, _)| f);
                let channels = match gl_ifmt {
                    constants::R16F => 1u8,
                    constants::RG16F => 2,
                    constants::RGB16F => 3,
                    _ => 4,
                };
                let fmt = format.unwrap_or(TexFormat::Rgba16F);
                let old_bytes = texture.byte_size();
                if layered || channels < 4 {
                    let floats: Vec<f32> = buf.iter().map(|&h| f16_to_f32(h)).collect();
                    if layered {
                        texture.upload_layer_rgba16f_flipped_masked(
                            level, layer, width, height, &floats, channels,
                        );
                    } else {
                        texture.upload_rgba16f_flipped_masked(
                            face, level, width, height, &floats, channels,
                        );
                    }
                } else {
                    let texels = (width as usize).saturating_mul(height as usize);
                    let share = y_flip_store
                        && fmt == TexFormat::Rgba16F
                        && buf.len() == texels.saturating_mul(4);
                    if share {
                        texture.install_rgba16f_topdown_shared(
                            face,
                            level,
                            width,
                            height,
                            fmt,
                            Rc::clone(buf),
                        );
                    } else {
                        texture.upload_rgba16f_raw_flipped(face, level, width, height, fmt, buf);
                    }
                }
                let new_bytes = texture.byte_size();
                replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
            }
            (Attachment::Renderbuffer { .. }, ColorPlane::Rgba16F(_)) => {}
            (Attachment::Renderbuffer { id: rb_id }, ColorPlane::Rgba32F(buf)) => {
                if let Some(rb) = renderbuffers.get_mut(&rb_id) {
                    let count = buf.len().min(rb.data.len() / 4);
                    if attachment_rgba8_needs_adjust(rb.internal_fmt) {
                        let mut adjusted = buf.as_slice().to_vec();
                        adjust_rgba32f_slice(&mut adjusted, rb.internal_fmt);
                        for (bytes, value) in
                            rb.data.chunks_exact_mut(4).take(count).zip(adjusted.iter())
                        {
                            bytes.copy_from_slice(&value.to_le_bytes());
                        }
                    } else {
                        for (bytes, value) in
                            rb.data.chunks_exact_mut(4).take(count).zip(buf.iter())
                        {
                            bytes.copy_from_slice(&value.to_le_bytes());
                        }
                    }
                    rb.zeroed = false;
                }
            }
        }
    }

    /// Uploads one depth plane into its attached texture or renderbuffer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_depth_plane_to_attachment(
        depth: Option<Attachment>,
        depth_buf: &Rc<Vec<f32>>,
        width: u32,
        height: u32,
        y_flip_store: bool,
        textures: &mut IdMap<Texture>,
        renderbuffers: &mut IdMap<RenderbufferObject>,
        memory_bytes: &mut usize,
    ) {
        match depth {
            Some(Attachment::Texture {
                id: tex_id,
                level,
                face,
                layer,
            }) => {
                let Some(texture) = textures.get_mut(&tex_id) else {
                    return;
                };
                let level = level.max(0) as usize;
                // Stale-size depth writeback would shrink the texture; skip it.
                if texture.level_dims(face, level) != Some((width, height)) {
                    return;
                }
                let layered = layer > 0
                    || matches!(
                        texture.target,
                        TextureTarget::Tex2DArray | TextureTarget::Tex3D
                    );
                let old_bytes = texture.byte_size();
                if layered {
                    texture.upload_layer_depth_f32_flipped(level, layer, width, height, depth_buf);
                } else if y_flip_store {
                    let shared = Rc::clone(depth_buf);
                    texture.install_depth_f32_topdown_shared(face, level, width, height, shared);
                } else {
                    texture.upload_depth_f32_flipped(face, level, width, height, depth_buf);
                }
                let new_bytes = texture.byte_size();
                replace_counter_bytes(memory_bytes, old_bytes, new_bytes);
            }
            Some(Attachment::Renderbuffer { id: rb_id }) => {
                if let Some(rb) = renderbuffers.get_mut(&rb_id) {
                    let pixels = (rb.width as usize).saturating_mul(rb.height as usize);
                    let count = depth_buf.len().min(pixels);
                    for (bytes, value) in rb
                        .data
                        .chunks_exact_mut(4)
                        .take(count)
                        .zip(depth_buf.iter())
                    {
                        bytes.copy_from_slice(&value.to_le_bytes());
                    }
                    rb.zeroed = false;
                }
            }
            None => {}
        }
    }

    /// Dirty bits of one FBO whose attachment references `tex_id`.
    pub(super) fn dirty_attachment_mask_for_texture(fbo: &FramebufferObject, tex_id: u32) -> u8 {
        let mut mask = 0u8;
        for (index, attachment) in fbo.colors.iter().enumerate() {
            let dirty = fbo.fbo_dirty_mask & (1u8 << index) != 0;
            if dirty && matches!(attachment, Some(Attachment::Texture { id, .. }) if *id == tex_id)
            {
                mask |= 1u8 << index;
            }
        }
        if fbo.fbo_dirty_mask & FBO_DEPTH_DIRTY_BIT != 0
            && matches!(fbo.depth, Some(Attachment::Texture { id, .. }) if id == tex_id)
        {
            mask |= FBO_DEPTH_DIRTY_BIT;
        }
        if fbo.fbo_dirty_mask & FBO_STENCIL_DIRTY_BIT != 0
            && matches!(fbo.stencil, Some(Attachment::Texture { id, .. }) if id == tex_id)
        {
            mask |= FBO_STENCIL_DIRTY_BIT;
        }
        mask
    }

    /// Syncs every dirty attachment of `tex_id`, leaving other planes of those FBOs dirty.
    pub(super) fn sync_texture_attachments(&mut self, tex_id: u32) {
        if self.dirty_fbos.is_empty() {
            return;
        }
        let mut index = 0;
        while index < self.dirty_fbos.len() {
            let fbo_id = self.dirty_fbos[index];
            let mask = self.framebuffers.get(&fbo_id).map_or(0, |fbo| {
                Self::dirty_attachment_mask_for_texture(fbo, tex_id)
            });
            if mask != 0 {
                let before_len = self.dirty_fbos.len();
                self.sync_fbo_mask(fbo_id, mask);
                if self.dirty_fbos.len() == before_len {
                    index += 1;
                }
            } else {
                index += 1;
            }
        }
    }

    /// True when `tex_id` is attached to any plane of `fbo_id`.
    pub(super) fn fbo_uses_texture(&self, fbo_id: u32, tex_id: u32) -> bool {
        let Some(fbo) = self.framebuffers.get(&fbo_id) else {
            return false;
        };
        let color_hit = fbo
            .colors
            .iter()
            .flatten()
            .any(|a| matches!(a, Attachment::Texture { id, .. } if *id == tex_id));
        let depth_hit = matches!(fbo.depth, Some(Attachment::Texture { id, .. }) if id == tex_id);
        let stencil_hit =
            matches!(fbo.stencil, Some(Attachment::Texture { id, .. }) if id == tex_id);
        color_hit || depth_hit || stencil_hit
    }

    /// True when `rb_id` is attached to any plane of `fbo_id`.
    pub(super) fn fbo_uses_renderbuffer(&self, fbo_id: u32, rb_id: u32) -> bool {
        let Some(fbo) = self.framebuffers.get(&fbo_id) else {
            return false;
        };
        let color_hit = fbo
            .colors
            .iter()
            .flatten()
            .any(|a| matches!(a, Attachment::Renderbuffer { id } if *id == rb_id));
        let depth_hit = matches!(fbo.depth, Some(Attachment::Renderbuffer { id }) if id == rb_id);
        let stencil_hit =
            matches!(fbo.stencil, Some(Attachment::Renderbuffer { id }) if id == rb_id);
        color_hit || depth_hit || stencil_hit
    }

    /// FBOs whose attachments reference `tex_id`.
    pub(super) fn framebuffers_using_texture(&self, tex_id: u32) -> Vec<u32> {
        if self.framebuffers.is_empty() {
            return Vec::new();
        }
        self.framebuffers
            .keys()
            .copied()
            .filter(|fbo_id| self.fbo_uses_texture(*fbo_id, tex_id))
            .collect()
    }

    /// FBOs whose attachments reference `rb_id`.
    pub(super) fn framebuffers_using_renderbuffer(&self, rb_id: u32) -> Vec<u32> {
        self.framebuffers
            .keys()
            .copied()
            .filter(|fbo_id| self.fbo_uses_renderbuffer(*fbo_id, rb_id))
            .collect()
    }

    /// True when `attachment` names the mutated image; `usize::MAX` fields match any.
    pub(super) fn attachment_matches_image(
        attachment: Attachment,
        tex_id: u32,
        face: usize,
        level: usize,
        layer: usize,
    ) -> bool {
        match attachment {
            Attachment::Texture {
                id,
                level: l,
                face: f,
                layer: lay,
            } => {
                id == tex_id
                    && (level == usize::MAX || l.max(0) as usize == level)
                    && (face == usize::MAX || f == face)
                    && (layer == usize::MAX || lay == layer)
            }
            Attachment::Renderbuffer { .. } => false,
        }
    }

    /// True when two attachments name the same texture image or renderbuffer.
    pub(super) fn same_attachment_image(a: Attachment, b: Attachment) -> bool {
        match (a, b) {
            (
                Attachment::Texture {
                    id,
                    level,
                    face,
                    layer,
                },
                Attachment::Texture {
                    id: other_id,
                    level: other_level,
                    face: other_face,
                    layer: other_layer,
                },
            ) => {
                id == other_id
                    && level.max(0) == other_level.max(0)
                    && face == other_face
                    && layer == other_layer
            }
            (Attachment::Renderbuffer { id }, Attachment::Renderbuffer { id: other_id }) => {
                id == other_id
            }
            _ => false,
        }
    }

    /// Rebuilds FBOs whose attached image matches the mutated region.
    pub(super) fn refresh_framebuffers_using_texture_image(
        &mut self,
        tex_id: u32,
        face: usize,
        level: usize,
        layer: usize,
    ) {
        if self.framebuffers.is_empty() {
            return;
        }
        let affected: Vec<u32> = self
            .framebuffers
            .iter()
            .filter(|(_, fbo)| {
                if fbo.target_evicted {
                    return false;
                }
                let hit =
                    |a: Attachment| Self::attachment_matches_image(a, tex_id, face, level, layer);
                fbo.colors.iter().flatten().any(|a| hit(*a))
                    || fbo.depth.is_some_and(hit)
                    || fbo.stencil.is_some_and(hit)
            })
            .map(|(id, _)| *id)
            .collect();
        for fbo_id in affected {
            self.refresh_framebuffer(fbo_id);
        }
    }

    /// Rebuilds every FBO attached to `tex_id` from the texture's current levels.
    pub(super) fn refresh_framebuffers_using_texture(&mut self, tex_id: u32) {
        self.refresh_framebuffers_using_texture_image(tex_id, usize::MAX, usize::MAX, usize::MAX);
    }

    /// Marks other FBOs sharing the newly dirty attachments of `writer_id` as stale.
    #[inline(never)]
    pub(super) fn invalidate_other_fbos_for_planes(&mut self, writer_id: u32, mask: u8) {
        let Some(fbo) = self.framebuffers.get(&writer_id) else {
            return;
        };
        let colors = fbo.colors;
        let depth = fbo.depth;
        let stencil = fbo.stencil;
        let mut attachments: [Option<Attachment>; MAX_MRT_OUTPUTS + 2] =
            [None; MAX_MRT_OUTPUTS + 2];
        for (index, slot) in attachments.iter_mut().take(MAX_MRT_OUTPUTS).enumerate() {
            if mask & (1u8 << index) != 0 {
                *slot = colors[index];
            }
        }
        if mask & FBO_DEPTH_DIRTY_BIT != 0 {
            attachments[MAX_MRT_OUTPUTS] = depth;
        }
        if mask & FBO_STENCIL_DIRTY_BIT != 0 {
            attachments[MAX_MRT_OUTPUTS + 1] = stencil;
        }
        for attachment in attachments.into_iter().flatten() {
            self.invalidate_other_fbo_targets(writer_id, attachment);
        }
    }

    /// Marks every other FBO that shares the written attachment image as stale.
    #[inline(never)]
    pub(super) fn invalidate_other_fbo_targets(&mut self, writer_id: u32, attachment: Attachment) {
        let mut cleared_listing = false;
        for (&fbo_id, fbo) in self.framebuffers.iter_mut() {
            if fbo_id == writer_id || fbo.target_evicted {
                continue;
            }
            let mut shared_mask = 0u8;
            for (index, shared) in fbo.colors.iter().enumerate() {
                if shared.is_some_and(|a| Self::same_attachment_image(a, attachment)) {
                    shared_mask |= 1u8 << index;
                }
            }
            if fbo
                .depth
                .is_some_and(|a| Self::same_attachment_image(a, attachment))
            {
                shared_mask |= FBO_DEPTH_DIRTY_BIT;
            }
            if fbo
                .stencil
                .is_some_and(|a| Self::same_attachment_image(a, attachment))
            {
                shared_mask |= FBO_STENCIL_DIRTY_BIT;
            }
            if shared_mask == 0 {
                continue;
            }
            fbo.attachments_stale = true;
            // The synced image now holds newer pixels than this target's pending copy.
            if fbo.fbo_dirty_mask & shared_mask != 0 {
                fbo.fbo_dirty_mask &= !shared_mask;
                if fbo.dirty_listed && Self::dirty_texture_mask(fbo, fbo.fbo_dirty_mask) == 0 {
                    fbo.dirty_listed = false;
                    cleared_listing = true;
                }
            }
        }
        if cleared_listing {
            let mut index = 0;
            while index < self.dirty_fbos.len() {
                let id = self.dirty_fbos[index];
                if self
                    .framebuffers
                    .get(&id)
                    .is_some_and(|fbo| !fbo.dirty_listed)
                {
                    self.dirty_fbos.swap_remove(index);
                } else {
                    index += 1;
                }
            }
        }
    }

    /// True when an enabled blit plane reads and writes the same image.
    fn blit_images_identical(
        &self,
        src_id: u32,
        dst_id: u32,
        wants_color: bool,
        wants_depth: bool,
        wants_stencil: bool,
    ) -> bool {
        if src_id == 0 && dst_id == 0 {
            if wants_color {
                return true;
            }
            if wants_depth && self.default_target.depth.is_some() {
                return true;
            }
            if wants_stencil && self.default_target.stencil.is_some() {
                return true;
            }
            return false;
        }
        if wants_color {
            let src_attachment = if src_id == 0 {
                None
            } else {
                let plane = self.read_plane(src_id);
                self.framebuffers
                    .get(&src_id)
                    .and_then(|fbo| plane.and_then(|p| fbo.colors.get(p).copied().flatten()))
            };
            if let Some(src_attachment) = src_attachment {
                let dst_fbo = if dst_id == 0 {
                    None
                } else {
                    self.framebuffers.get(&dst_id)
                };
                let identical = dst_fbo.is_some_and(|fbo| {
                    fbo.draw_buffers
                        .iter()
                        .flatten()
                        .filter_map(|&att| fbo.colors.get(att).copied().flatten())
                        .any(|dst_attachment| {
                            Self::same_attachment_image(src_attachment, dst_attachment)
                        })
                });
                if identical {
                    return true;
                }
            }
        }
        if src_id == 0 || dst_id == 0 {
            return false;
        }
        let (Some(src_fbo), Some(dst_fbo)) = (
            self.framebuffers.get(&src_id),
            self.framebuffers.get(&dst_id),
        ) else {
            return false;
        };
        if wants_depth
            && src_fbo
                .depth
                .zip(dst_fbo.depth)
                .is_some_and(|(a, b)| Self::same_attachment_image(a, b))
        {
            return true;
        }
        if wants_stencil
            && src_fbo
                .stencil
                .zip(dst_fbo.stencil)
                .is_some_and(|(a, b)| Self::same_attachment_image(a, b))
        {
            return true;
        }
        false
    }

    /// Sample count of the attachment bound to one color draw buffer slot.
    fn draw_buffer_samples(
        &self,
        fbo_id: u32,
        draw_buffers: &[Option<usize>; MAX_MRT_OUTPUTS],
    ) -> u32 {
        if fbo_id == 0 {
            return 0;
        }
        draw_buffers
            .iter()
            .flatten()
            .filter_map(|&slot| self.plane_attachment(fbo_id, slot))
            .map(|attachment| self.attachment_samples(&attachment))
            .max()
            .unwrap_or(0)
    }

    /// True when a multisampled read color image matches every draw color target.
    fn blit_resolve_color_formats_match(
        &self,
        src_id: u32,
        src_attachment: Option<Attachment>,
        dst_id: u32,
        dst_draw_buffers: &[Option<usize>; MAX_MRT_OUTPUTS],
    ) -> bool {
        if src_id == 0 {
            return false;
        }
        let Some(src_attachment) = src_attachment else {
            return false;
        };
        let src_ifmt = self.attachment_gl_internal_format(src_attachment);
        if dst_id == 0 {
            let expected_alpha = if self.alpha { 8u8 } else { 0u8 };
            return format_validation::gl_internal_format_component_bits(src_ifmt)
                == [8, 8, 8, expected_alpha]
                && !format_validation::gl_internal_format_is_srgb(src_ifmt)
                && format_validation::gl_internal_format_class(src_ifmt)
                    == format_validation::InternalFormatClass::FloatOrNorm;
        }
        let Some(fbo) = self.framebuffers.get(&dst_id) else {
            return false;
        };
        let mut matched = false;
        for &slot in dst_draw_buffers.iter().flatten() {
            let Some(attachment) = fbo.colors.get(slot).copied().flatten() else {
                continue;
            };
            matched = true;
            if self.attachment_gl_internal_format(attachment) != src_ifmt {
                return false;
            }
        }
        matched
    }

    /// True when a multisampled read depth or stencil image matches the draw plane format.
    fn blit_resolve_plane_format_matches(
        &self,
        src: Option<Attachment>,
        dst_id: u32,
        dst: Option<Attachment>,
        default_present: bool,
    ) -> bool {
        let Some(src) = src else {
            return false;
        };
        if dst_id == 0 {
            return default_present;
        }
        dst.is_some_and(|dst| {
            self.attachment_gl_internal_format(dst) == self.attachment_gl_internal_format(src)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn blit_framebuffer(
        &mut self,
        src_x0: i32,
        src_y0: i32,
        src_x1: i32,
        src_y1: i32,
        dst_x0: i32,
        dst_y0: i32,
        dst_x1: i32,
        dst_y1: i32,
        mask: u32,
        filter: u32,
    ) {
        if self.lost() {
            return;
        }
        let known = constants::COLOR_BUFFER_BIT
            | constants::DEPTH_BUFFER_BIT
            | constants::STENCIL_BUFFER_BIT;
        if mask & !known != 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if mask == 0 {
            return;
        }
        if self.framebuffer_status_bound(self.bound_read_fbo) != constants::FRAMEBUFFER_COMPLETE
            || self.framebuffer_status_bound(self.bound_draw_fbo) != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        // An antialiased default framebuffer is multisampled, so no blit may target it.
        if self.bound_draw_fbo == 0 && self.antialias {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // Both sides are read below, so an evicted target on either is rebuilt first.
        self.ensure_fbo_hydrated(self.bound_read_fbo);
        self.ensure_fbo_hydrated(self.bound_draw_fbo);
        let linear = match filter {
            constants::NEAREST => false,
            constants::LINEAR => true,
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        let wants_color = mask & constants::COLOR_BUFFER_BIT != 0;
        let wants_depth = mask & constants::DEPTH_BUFFER_BIT != 0;
        let wants_stencil = mask & constants::STENCIL_BUFFER_BIT != 0;
        // GLES 3.0 §4.3.2: a depth or stencil blit requires NEAREST filtering.
        if (wants_depth || wants_stencil) && linear {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // Extents are computed in i64 so `i32::MAX - (-1)` cannot wrap or panic.
        let src_w = i64::from(src_x1) - i64::from(src_x0);
        let src_h = i64::from(src_y1) - i64::from(src_y0);
        let dst_w = i64::from(dst_x1) - i64::from(dst_x0);
        let dst_h = i64::from(dst_y1) - i64::from(dst_y0);
        let fits_i32 = |v: i64| (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&v);
        if !fits_i32(src_w) || !fits_i32(src_h) || !fits_i32(dst_w) || !fits_i32(dst_h) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let src_rect = [src_x0, src_y0, src_w as i32, src_h as i32];
        let dst_rect = [dst_x0, dst_y0, dst_w as i32, dst_h as i32];
        let src_id = self.bound_read_fbo;
        let dst_id = self.bound_draw_fbo;
        // `readBuffer(NONE)` leaves no color plane to blit from; a read attachment without an
        // image is an error only when an active draw attachment would receive the blit.
        let src_plane = self.read_plane(src_id);
        if wants_color {
            if src_plane.is_none() {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            let src_has_image = src_id == 0
                || src_plane.is_some_and(|plane| self.read_plane_has_image(src_id, plane));
            let dst_has_image = dst_id == 0
                || self.framebuffers.get(&dst_id).is_some_and(|fbo| {
                    fbo.draw_buffers.iter().flatten().any(|&attachment| {
                        fbo.colors
                            .get(attachment)
                            .copied()
                            .flatten()
                            .is_some_and(|att| self.attachment_exists(&att))
                    })
                });
            if !src_has_image && dst_has_image {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        let plane_has_image = |ctx: &Self, fbo_id: u32, depth: bool| -> bool {
            if fbo_id == 0 {
                return if depth {
                    ctx.default_target.depth.is_some()
                } else {
                    ctx.default_target.stencil.is_some()
                };
            }
            let Some(fbo) = ctx.framebuffers.get(&fbo_id) else {
                return false;
            };
            let attachment = if depth { fbo.depth } else { fbo.stencil };
            attachment.is_some_and(|attachment| ctx.attachment_exists(&attachment))
        };
        if wants_depth
            && !plane_has_image(self, src_id, true)
            && plane_has_image(self, dst_id, true)
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if wants_stencil
            && !plane_has_image(self, src_id, false)
            && plane_has_image(self, dst_id, false)
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.api == GlApi::WebGl2
            && self.blit_images_identical(src_id, dst_id, wants_color, wants_depth, wants_stencil)
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // A capped default buffer takes and gives pixels in backing coordinates.
        let src_rect = if src_id == 0 {
            self.backing_rect(src_rect)
        } else {
            src_rect
        };
        let dst_rect = if dst_id == 0 {
            self.backing_rect(dst_rect)
        } else {
            dst_rect
        };
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let src_attachment = if src_id == 0 {
            0
        } else {
            self.read_plane(src_id).unwrap_or(0)
        };
        // Every active draw buffer receives the color blit; the default framebuffer has one.
        let dst_attachments: [Option<usize>; MAX_MRT_OUTPUTS] = if dst_id == 0 {
            let mut slots = [None; MAX_MRT_OUTPUTS];
            slots[0] = Some(0);
            slots
        } else {
            self.framebuffers
                .get(&dst_id)
                .map_or([None; MAX_MRT_OUTPUTS], |fbo| fbo.draw_buffers)
        };
        // Multisampled draw targets reject every blit; a multisampled read source may only
        // resolve identical-sized rectangles into a matching single-sample draw format.
        let rects_identical =
            src_x0 == dst_x0 && src_y0 == dst_y0 && src_x1 == dst_x1 && src_y1 == dst_y1;
        let src_color_attachment = if src_id == 0 {
            None
        } else {
            self.plane_attachment(src_id, src_attachment)
        };
        let dst_color_samples = self.draw_buffer_samples(dst_id, &dst_attachments);
        let src_depth_attachment = if src_id == 0 {
            None
        } else {
            self.framebuffers.get(&src_id).and_then(|fbo| fbo.depth)
        };
        let dst_depth_attachment = if dst_id == 0 {
            None
        } else {
            self.framebuffers.get(&dst_id).and_then(|fbo| fbo.depth)
        };
        let src_stencil_attachment = if src_id == 0 {
            None
        } else {
            self.framebuffers.get(&src_id).and_then(|fbo| fbo.stencil)
        };
        let dst_stencil_attachment = if dst_id == 0 {
            None
        } else {
            self.framebuffers.get(&dst_id).and_then(|fbo| fbo.stencil)
        };
        let src_color_samples =
            src_color_attachment.map_or(0, |attachment| self.attachment_samples(&attachment));
        let src_depth_samples =
            src_depth_attachment.map_or(0, |attachment| self.attachment_samples(&attachment));
        let src_stencil_samples =
            src_stencil_attachment.map_or(0, |attachment| self.attachment_samples(&attachment));
        let dst_depth_samples =
            dst_depth_attachment.map_or(0, |attachment| self.attachment_samples(&attachment));
        let dst_stencil_samples =
            dst_stencil_attachment.map_or(0, |attachment| self.attachment_samples(&attachment));
        if wants_color && dst_color_samples > 0
            || wants_depth && dst_depth_samples > 0
            || wants_stencil && dst_stencil_samples > 0
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if wants_color
            && src_color_samples > 0
            && (!rects_identical
                || !self.blit_resolve_color_formats_match(
                    src_id,
                    src_color_attachment,
                    dst_id,
                    &dst_attachments,
                ))
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if wants_depth
            && src_depth_samples > 0
            && (!rects_identical
                || !self.blit_resolve_plane_format_matches(
                    src_depth_attachment,
                    dst_id,
                    dst_depth_attachment,
                    self.default_target.depth.is_some(),
                ))
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if wants_stencil
            && src_stencil_samples > 0
            && (!rects_identical
                || !self.blit_resolve_plane_format_matches(
                    src_stencil_attachment,
                    dst_id,
                    dst_stencil_attachment,
                    self.default_target.stencil.is_some(),
                ))
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // GLES 3.0 §4.3.2: depth and stencil blits require matching attachment formats.
        let plane_formats_differ = |src: Option<Attachment>, dst: Option<Attachment>| {
            matches!(
                (src, dst),
                (Some(src), Some(dst))
                    if self.attachment_gl_internal_format(src)
                        != self.attachment_gl_internal_format(dst)
            )
        };
        if src_id != 0
            && dst_id != 0
            && ((wants_depth && plane_formats_differ(src_depth_attachment, dst_depth_attachment))
                || (wants_stencil
                    && plane_formats_differ(src_stencil_attachment, dst_stencil_attachment)))
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let mut read_is_integer = false;
        if wants_color {
            let read_attachment = if src_id == 0 {
                None
            } else {
                self.framebuffers
                    .get(&src_id)
                    .and_then(|fbo| fbo.colors.get(src_attachment).copied().flatten())
            };
            let read_class = read_attachment.map_or(
                format_validation::InternalFormatClass::FloatOrNorm,
                |att| {
                    format_validation::gl_internal_format_class(
                        self.attachment_gl_internal_format(att),
                    )
                },
            );
            read_is_integer = matches!(
                read_class,
                format_validation::InternalFormatClass::SignedInt
                    | format_validation::InternalFormatClass::UnsignedInt
            );
            if read_is_integer && linear {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            if dst_id == 0 {
                if read_class != format_validation::InternalFormatClass::FloatOrNorm {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
            } else if let Some(fbo) = self.framebuffers.get(&dst_id) {
                for &dst_att in fbo.draw_buffers.iter().flatten() {
                    let Some(att) = fbo.colors.get(dst_att).copied().flatten() else {
                        continue;
                    };
                    let dst_class = format_validation::gl_internal_format_class(
                        self.attachment_gl_internal_format(att),
                    );
                    if dst_class != read_class {
                        self.set_error(constants::INVALID_OPERATION);
                        return;
                    }
                }
            }
        }
        // A deferred clear leaves the backing plane stale until a reader asks for it.
        if src_id == 0 || dst_id == 0 {
            self.default_target.materialize_all();
        }
        if src_id == 0 && !self.default_msaa_slices.is_empty() {
            for slice in &mut self.default_msaa_slices {
                slice.materialize_all();
            }
        }
        if src_id != 0 {
            if let Some(fbo) = self.framebuffers.get_mut(&src_id) {
                fbo.target.materialize_all();
                for slice in &mut fbo.msaa_slices {
                    slice.materialize_all();
                }
            }
            if wants_color {
                if let Some(bit) = (src_attachment < MAX_MRT_OUTPUTS)
                    .then(|| 1u8.checked_shl(src_attachment as u32))
                    .flatten()
                {
                    // Missing channels read as zero and absent alpha as one, matching storage.
                    self.adjust_fbo_color_attachments(src_id, bit);
                }
            }
        }
        let dst_dirty_mask = if dst_id == 0 {
            0
        } else if let Some(fbo) = self.framebuffers.get(&dst_id) {
            let mut mask = 0u8;
            if wants_color {
                for &dst_att in dst_attachments.iter().flatten() {
                    if dst_att < MAX_MRT_OUTPUTS
                        && fbo.target.colors.get(dst_att).is_some_and(Option::is_some)
                    {
                        mask |= 1u8 << dst_att;
                    }
                }
            }
            if wants_depth && fbo.target.depth.is_some() {
                mask |= FBO_DEPTH_DIRTY_BIT;
            }
            if wants_stencil && fbo.target.stencil.is_some() {
                mask |= FBO_STENCIL_DIRTY_BIT;
            }
            mask
        } else {
            0
        };
        self.release_stale_fbo_shared_tex(dst_id, dst_dirty_mask, &[]);
        match (src_id, dst_id) {
            (0, 0) => {
                if wants_color {
                    if let Some(bytes) = self
                        .default_target
                        .snapshot_byte_size(src_attachment, src_rect)
                    {
                        if bytes > self.max_memory_bytes {
                            self.set_error(constants::OUT_OF_MEMORY);
                            return;
                        }
                    }
                    if let Some((temp, translated)) =
                        self.default_target.snapshot_rect(src_attachment, src_rect)
                    {
                        for &dst_att in dst_attachments.iter().flatten() {
                            self.default_target.blit_color_from(
                                &temp, 0, dst_att, translated, dst_rect, linear, scissor,
                            );
                        }
                    }
                }
                self.dirty = true;
            }
            (0, dst) => {
                if let Some(fbo) = self.framebuffers.get_mut(&dst) {
                    if wants_color {
                        for &dst_att in dst_attachments.iter().flatten() {
                            fbo.target.blit_color_from(
                                &self.default_target,
                                src_attachment,
                                dst_att,
                                src_rect,
                                dst_rect,
                                linear,
                                scissor,
                            );
                        }
                    }
                    let depth_src: &RenderTarget = if self.default_msaa_slices.is_empty() {
                        &self.default_target
                    } else {
                        &self.default_msaa_slices[0]
                    };
                    if wants_depth {
                        fbo.target
                            .blit_depth_from(depth_src, src_rect, dst_rect, scissor);
                    }
                    if wants_stencil {
                        fbo.target
                            .blit_stencil_from(depth_src, src_rect, dst_rect, scissor);
                    }
                }
            }
            (src, 0) => {
                if let Some(fbo) = self.framebuffers.get(&src) {
                    if wants_color {
                        if src_color_samples > 0 {
                            let mut slices: Vec<&RenderTarget> =
                                Vec::with_capacity(1 + fbo.msaa_slices.len());
                            slices.push(&fbo.target);
                            slices.extend(fbo.msaa_slices.iter());
                            for &dst_att in dst_attachments.iter().flatten() {
                                self.default_target.resolve_color_from(
                                    &slices,
                                    src_attachment,
                                    dst_att,
                                    src_rect,
                                    dst_rect,
                                    scissor,
                                    dst_id == 0 && !self.alpha,
                                    read_is_integer,
                                );
                            }
                        } else {
                            for &dst_att in dst_attachments.iter().flatten() {
                                self.default_target.blit_color_from(
                                    &fbo.target,
                                    src_attachment,
                                    dst_att,
                                    src_rect,
                                    dst_rect,
                                    linear,
                                    scissor,
                                );
                            }
                        }
                    }
                    if wants_depth {
                        self.default_target.blit_depth_from(
                            &fbo.target,
                            src_rect,
                            dst_rect,
                            scissor,
                        );
                    }
                    if wants_stencil {
                        self.default_target.blit_stencil_from(
                            &fbo.target,
                            src_rect,
                            dst_rect,
                            scissor,
                        );
                    }
                }
                self.dirty = true;
            }
            (src, dst) if src != dst => {
                if let Some(mut fbo) = self.framebuffers.remove(&dst) {
                    if let Some(source) = self.framebuffers.get(&src) {
                        if wants_color {
                            if src_color_samples > 0 {
                                let mut slices: Vec<&RenderTarget> =
                                    Vec::with_capacity(1 + source.msaa_slices.len());
                                slices.push(&source.target);
                                slices.extend(source.msaa_slices.iter());
                                for &dst_att in dst_attachments.iter().flatten() {
                                    fbo.target.resolve_color_from(
                                        &slices,
                                        src_attachment,
                                        dst_att,
                                        src_rect,
                                        dst_rect,
                                        scissor,
                                        false,
                                        read_is_integer,
                                    );
                                }
                            } else {
                                for &dst_att in dst_attachments.iter().flatten() {
                                    fbo.target.blit_color_from(
                                        &source.target,
                                        src_attachment,
                                        dst_att,
                                        src_rect,
                                        dst_rect,
                                        linear,
                                        scissor,
                                    );
                                }
                            }
                        }
                        if wants_depth {
                            fbo.target
                                .blit_depth_from(&source.target, src_rect, dst_rect, scissor);
                        }
                        if wants_stencil {
                            fbo.target.blit_stencil_from(
                                &source.target,
                                src_rect,
                                dst_rect,
                                scissor,
                            );
                        }
                    }
                    self.framebuffers.insert(dst, fbo);
                }
            }
            (src, _) => {
                // A same-FBO depth/stencil blit is left untouched: `RenderTarget` exposes no
                // depth-plane snapshot, so copying through it would alias the source.
                if wants_color {
                    if let Some(fbo) = self.framebuffers.get_mut(&src) {
                        if let Some(bytes) = fbo.target.snapshot_byte_size(src_attachment, src_rect)
                        {
                            if bytes > self.max_memory_bytes {
                                self.set_error(constants::OUT_OF_MEMORY);
                                self.mark_fbo_dirty_mask(src, dst_dirty_mask);
                                return;
                            }
                        }
                        if let Some((temp, translated)) =
                            fbo.target.snapshot_rect(src_attachment, src_rect)
                        {
                            for &dst_att in dst_attachments.iter().flatten() {
                                fbo.target.blit_color_from(
                                    &temp, 0, dst_att, translated, dst_rect, linear, scissor,
                                );
                            }
                        }
                    }
                }
            }
        }
        // An `alpha: false` drawing buffer has no alpha channel, so a color blit lands opaque.
        if dst_id == 0 && !self.alpha && wants_color {
            let rect = crate::target::dst_topdown_region(
                self.default_target.width,
                self.default_target.height,
                dst_rect,
            );
            self.default_target.force_opaque_alpha_rect(rect);
        }
        if dst_id != 0 {
            let color_bits = ((1u16 << MAX_MRT_OUTPUTS) - 1) as u8;
            if wants_color && dst_dirty_mask & color_bits != 0 {
                self.adjust_fbo_color_attachments(dst_id, dst_dirty_mask);
            }
            self.mark_fbo_dirty_mask(dst_id, dst_dirty_mask);
        }
    }

    /// Applies attachment channel masking and quantization to freshly blitted destination planes.
    pub(super) fn adjust_fbo_color_attachments(&mut self, fbo_id: u32, mask: u8) {
        let color_bits = ((1u16 << MAX_MRT_OUTPUTS) - 1) as u8;
        let mask = mask & color_bits;
        if fbo_id == 0 || mask == 0 {
            return;
        }
        let mut formats = [0u32; MAX_MRT_OUTPUTS];
        {
            let Some(fbo) = self.framebuffers.get(&fbo_id) else {
                return;
            };
            for (index, slot) in formats.iter_mut().enumerate() {
                if mask & (1u8 << index) == 0 {
                    continue;
                }
                let Some(att) = fbo.colors[index] else {
                    continue;
                };
                let gl_ifmt = self.attachment_gl_internal_format(att);
                if gl_ifmt != 0 && attachment_rgba8_needs_adjust(gl_ifmt) {
                    *slot = gl_ifmt;
                }
            }
        }
        if formats.iter().all(|&gl_ifmt| gl_ifmt == 0) {
            return;
        }
        let Some(fbo) = self.framebuffers.get_mut(&fbo_id) else {
            return;
        };
        for (index, &gl_ifmt) in formats.iter().enumerate() {
            if gl_ifmt == 0 {
                continue;
            }
            for target in core::iter::once(&mut fbo.target).chain(fbo.msaa_slices.iter_mut()) {
                let Some(Some(plane)) = target.colors.get_mut(index) else {
                    continue;
                };
                match plane {
                    ColorPlane::Rgba8(bytes) => adjust_rgba8_slice(&mut bytes.bytes, gl_ifmt),
                    ColorPlane::Rgba16F(values) => {
                        adjust_rgba16f_slice(Rc::make_mut(values).as_mut_slice(), gl_ifmt);
                    }
                    ColorPlane::Rgba32F(values) => {
                        adjust_rgba32f_slice(Rc::make_mut(values).as_mut_slice(), gl_ifmt);
                    }
                }
            }
        }
    }
}

impl GlContext {
    /// Strict browser `glReadPixels` format/type pair compatibility for the read target.
    fn read_pixel_pair_supported(
        &self,
        fbo_id: u32,
        gl_ifmt: Option<u32>,
        float_attachment: bool,
        format: u32,
        ty: u32,
    ) -> bool {
        if fbo_id == 0 {
            if format != constants::RGBA {
                return false;
            }
            if self.default_target_format.is_float() {
                return matches!(
                    ty,
                    constants::FLOAT
                        | constants::HALF_FLOAT
                        | constants::HALF_FLOAT_OES
                        | constants::UNSIGNED_BYTE
                );
            }
            return ty == constants::UNSIGNED_BYTE;
        }
        let Some(gl_ifmt) = gl_ifmt else {
            return false;
        };
        let format_integer = format_validation::read_pixel_format_is_integer(format);
        let class = format_validation::gl_internal_format_class(gl_ifmt);
        match ty {
            constants::UNSIGNED_BYTE => {
                !format_integer && class == format_validation::InternalFormatClass::FloatOrNorm
            }
            constants::FLOAT | constants::HALF_FLOAT | constants::HALF_FLOAT_OES => {
                !format_integer
                    && (float_attachment || format_validation::gl_internal_format_is_float(gl_ifmt))
            }
            constants::UNSIGNED_INT => {
                format_integer && class == format_validation::InternalFormatClass::UnsignedInt
            }
            constants::INT => {
                format_integer && class == format_validation::InternalFormatClass::SignedInt
            }
            constants::UNSIGNED_INT_2_10_10_10_REV => {
                !format_integer && format == constants::RGBA && gl_ifmt == constants::RGB10_A2
            }
            _ => false,
        }
    }

    /// Builds an uncharged one-plane target holding one attachment, for readbacks when the
    /// FBO's retained shadow does not fit the memory budget.
    fn read_target_for_attachment(
        &mut self,
        fbo_id: u32,
        attachment: Attachment,
    ) -> Option<RenderTarget> {
        let (width, height) = self.attachment_dims(&attachment)?;
        if width == 0 || height == 0 {
            return None;
        }
        let format = self.attachment_color_format(&attachment);
        let mut target =
            RenderTarget::with_colors(width, height, core::slice::from_ref(&format), false, false)
                .ok()?;
        let plane = target.colors.first_mut().and_then(Option::as_mut)?;
        self.hydrate_color_plane(fbo_id, attachment, plane, false, width, height);
        Some(target)
    }

    /// `glReadPixels` body: validates state and returns packed bytes without reporting errors.
    #[allow(clippy::too_many_arguments)]
    fn read_pixels_result(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        strict_pair: bool,
    ) -> Result<Vec<u8>, u32> {
        if width < 0 || height < 0 {
            return Err(constants::INVALID_VALUE);
        }
        if self.context_lost {
            return Ok(Vec::new());
        }
        if self.framebuffer_status_bound(self.bound_read_fbo) != constants::FRAMEBUFFER_COMPLETE {
            return Err(constants::INVALID_FRAMEBUFFER_OPERATION);
        }
        let id = self.bound_read_fbo;
        // An evicted read target is rebuilt from its attachments before the readback.
        self.ensure_fbo_hydrated(id);
        self.sync_framebuffer(id);
        // `readBuffer(NONE)` disables every read, on the default framebuffer too; a selected
        // attachment with no image is also an incomplete read target.
        let read_plane = self.read_plane(id);
        if read_plane.is_none()
            || !read_plane.is_some_and(|plane| self.read_plane_has_image(id, plane))
        {
            return Err(constants::INVALID_OPERATION);
        }
        let attachment = if id == 0 { 0 } else { read_plane.unwrap_or(0) };
        let read_attachment = if id == 0 {
            None
        } else {
            self.plane_attachment(id, attachment)
        };
        let (read_gl_ifmt, read_is_float) = match read_attachment {
            Some(Attachment::Texture {
                id: tex_id,
                level,
                face,
                ..
            }) => (
                self.attachment_texture_gl_internal_format(tex_id, face, level),
                self.attachment_texture_is_float(tex_id, face, level),
            ),
            Some(Attachment::Renderbuffer { id: rb_id }) => {
                let rb = self.renderbuffers.get(&rb_id);
                (
                    rb.map(|r| r.internal_fmt),
                    rb.is_some_and(|r| {
                        format_validation::gl_internal_format_is_float(r.internal_fmt)
                    }),
                )
            }
            None => (None, false),
        };
        if id != 0
            && self
                .plane_attachment(id, attachment)
                .is_some_and(|attachment| self.attachment_samples(&attachment) > 0)
        {
            return Err(constants::INVALID_OPERATION);
        }
        if strict_pair {
            if !format_validation::is_valid_read_pixel_format(format)
                || !format_validation::is_valid_read_pixel_type(ty)
            {
                return Err(constants::INVALID_ENUM);
            }
            if !self.read_pixel_pair_supported(id, read_gl_ifmt, read_is_float, format, ty) {
                return Err(constants::INVALID_OPERATION);
            }
        }
        if id == 0 && self.display_capped() {
            return self.read_pixels_scaled(x, y, width, height, format, ty);
        }
        // An FBO whose shadow could not fit the budget is read straight from its attachment.
        let mut direct_target: Option<RenderTarget> = None;
        if id != 0
            && self
                .framebuffers
                .get(&id)
                .is_none_or(|fbo| fbo.target.byte_size() == 0)
        {
            if let Some(attachment) = self.plane_attachment(id, attachment) {
                direct_target = self.read_target_for_attachment(id, attachment);
            }
        }
        let target = if let Some(target) = direct_target.as_ref() {
            target
        } else if id == 0 {
            &self.default_target
        } else {
            match self.framebuffers.get(&id) {
                Some(fbo) => &fbo.target,
                None => return Ok(Vec::new()),
            }
        };
        // One readback path caps both the unpacked pixel count and the packed layout before
        // allocating, so a tiny PACK_ROW_LENGTH cannot smuggle a huge source read.
        let result = target.read_pixels_typed_capped(
            attachment,
            x,
            y,
            width as u32,
            height as u32,
            format,
            ty,
            self.pack_alignment as u32,
            self.pack_row_length as u32,
            self.pack_skip_pixels as u32,
            self.pack_skip_rows as u32,
            self.max_memory_bytes,
        );
        let mut bytes = match result {
            Ok(bytes) => bytes,
            Err(constants::INVALID_VALUE) => return Err(constants::INVALID_OPERATION),
            Err(code) => return Err(code),
        };
        if let Some(gl_ifmt) = read_gl_ifmt {
            if attachment_rgba8_needs_adjust(gl_ifmt) {
                let align = self.pack_alignment.max(1);
                let w = width.max(0) as usize;
                let h = height.max(0) as usize;
                if format == constants::RGBA && ty == constants::UNSIGNED_BYTE {
                    let row_texels = if self.pack_row_length > 0 {
                        self.pack_row_length
                    } else {
                        w
                    };
                    let stride = (row_texels * 4).div_ceil(align) * align;
                    for row in 0..h {
                        let base = (self.pack_skip_rows + row) * stride;
                        for col in 0..w {
                            let at = base + (self.pack_skip_pixels + col) * 4;
                            if let Some(px) = bytes.get_mut(at..at + 4) {
                                adjust_attachment_pixel_rgba8(px, gl_ifmt);
                            }
                        }
                    }
                } else if format == constants::RGBA && ty == constants::FLOAT {
                    let row_texels = if self.pack_row_length > 0 {
                        self.pack_row_length
                    } else {
                        w
                    };
                    let stride = (row_texels * 16).div_ceil(align) * align;
                    for row in 0..h {
                        let base = (self.pack_skip_rows + row) * stride;
                        for col in 0..w {
                            let at = base + (self.pack_skip_pixels + col) * 16;
                            let Some(px) = bytes.get_mut(at..at + 16) else {
                                continue;
                            };
                            let mut values = [0.0f32; 4];
                            for (i, value) in values.iter_mut().enumerate() {
                                let b = &px[i * 4..i * 4 + 4];
                                *value = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                            }
                            adjust_attachment_pixel_rgba32f(&mut values, gl_ifmt);
                            for (i, value) in values.iter().enumerate() {
                                px[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
                            }
                        }
                    }
                } else if format_validation::read_pixel_format_is_integer(format)
                    && matches!(ty, constants::INT | constants::UNSIGNED_INT)
                {
                    let channels = match format {
                        constants::RED_INTEGER => 1,
                        constants::RG_INTEGER => 2,
                        constants::RGB_INTEGER => 3,
                        _ => 4,
                    };
                    let pixel_bytes = channels * 4;
                    let row_texels = if self.pack_row_length > 0 {
                        self.pack_row_length
                    } else {
                        w
                    };
                    let stride = (row_texels * pixel_bytes).div_ceil(align) * align;
                    for row in 0..h {
                        let base = (self.pack_skip_rows + row) * stride;
                        for col in 0..w {
                            let at = base + (self.pack_skip_pixels + col) * pixel_bytes;
                            let Some(px) = bytes.get_mut(at..at + pixel_bytes) else {
                                continue;
                            };
                            let mut values = [0.0f32; 4];
                            for (i, value) in values.iter_mut().take(channels).enumerate() {
                                let b = &px[i * 4..i * 4 + 4];
                                *value =
                                    f32::from_bits(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                            }
                            adjust_attachment_pixel_rgba32f(&mut values, gl_ifmt);
                            for (i, value) in values.iter().take(channels).enumerate() {
                                px[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
                            }
                        }
                    }
                }
            }
        }
        Ok(bytes)
    }

    /// `glReadPixels` for every stored format/type, honoring `PACK_*` state.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn read_pixels_typed(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
    ) -> Vec<u8> {
        if self.context_lost {
            return Vec::new();
        }
        if self.bound_pixel_pack_buffer != 0 {
            self.set_error(constants::INVALID_OPERATION);
            return Vec::new();
        }
        match self.read_pixels_result(x, y, width, height, format, ty, false) {
            Ok(bytes) => bytes,
            Err(code) => {
                self.set_error(code);
                Vec::new()
            }
        }
    }

    /// `glReadPixels` into a client slice, preserving skipped and padding bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn read_pixels_into(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        out: &mut [u8],
    ) -> usize {
        if self.context_lost {
            return 0;
        }
        if self.bound_pixel_pack_buffer != 0 {
            self.set_error(constants::INVALID_OPERATION);
            return 0;
        }
        let bytes = match self.read_pixels_result(x, y, width, height, format, ty, true) {
            Ok(bytes) => bytes,
            Err(code) => {
                self.set_error(code);
                return 0;
            }
        };
        if width <= 0 || height <= 0 {
            return 0;
        }
        let Some(texel) = Self::read_pixel_texel_bytes(format, ty) else {
            self.set_error(constants::INVALID_ENUM);
            return 0;
        };
        let layout = match self.pack_layout(width, height, texel) {
            Ok(layout) => layout,
            Err(code) => {
                self.set_error(code);
                return 0;
            }
        };
        let required = Self::pack_layout_required_bytes(&layout, texel);
        if out.len() < required {
            self.set_error(constants::INVALID_OPERATION);
            return 0;
        }
        let (plane_w, plane_h) = self.read_framebuffer_dims(self.bound_read_fbo);
        Self::scatter_packed_read_rows(
            &bytes,
            &mut out[..required],
            &layout,
            texel,
            x,
            y,
            plane_w,
            plane_h,
        );
        required
    }

    /// `glReadPixels` into the bound `PIXEL_PACK_BUFFER` at `offset`, preserving skipped bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn read_pixels_to_pbo(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        offset: usize,
    ) {
        if self.context_lost {
            return;
        }
        let id = self.bound_pixel_pack_buffer;
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.buffer_is_tf_bound(id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let bytes = match self.read_pixels_result(x, y, width, height, format, ty, true) {
            Ok(bytes) => bytes,
            Err(code) => {
                self.set_error(code);
                return;
            }
        };
        if width <= 0 || height <= 0 {
            return;
        }
        let Some(texel) = Self::read_pixel_texel_bytes(format, ty) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let layout = match self.pack_layout(width, height, texel) {
            Ok(layout) => layout,
            Err(code) => {
                self.set_error(code);
                return;
            }
        };
        let Some(buffer) = self.buffers.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let required = Self::pack_layout_required_bytes(&layout, texel);
        let end = match offset.checked_add(required) {
            Some(end) => end,
            None => {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        };
        if end > buffer.data.len() {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let (plane_w, plane_h) = self.read_framebuffer_dims(self.bound_read_fbo);
        if let Some(buffer) = self.buffers.get_mut(&id) {
            Self::scatter_packed_read_rows(
                &bytes,
                &mut buffer.data[offset..end],
                &layout,
                texel,
                x,
                y,
                plane_w,
                plane_h,
            );
        }
        self.bump_buffer_version(id);
        self.note_buffer_mutation(id, constants::PIXEL_PACK_BUFFER);
    }

    fn pack_layout_required_bytes(layout: &PackLayout, texel: usize) -> usize {
        if layout.h == 0 || layout.row_len == 0 {
            return 0;
        }
        let last_row = layout.skip_rows + layout.h - 1;
        last_row
            .saturating_mul(layout.stride)
            .saturating_add(layout.skip_pixels.saturating_mul(texel))
            .saturating_add(layout.row_len)
    }

    fn read_pixel_texel_bytes(format: u32, ty: u32) -> Option<usize> {
        let channels = match format {
            constants::RED | constants::RED_INTEGER | constants::ALPHA => 1,
            constants::RG | constants::RG_INTEGER => 2,
            constants::RGB | constants::RGB_INTEGER => 3,
            constants::RGBA | constants::RGBA_INTEGER => 4,
            _ => return None,
        };
        let (component, packed) = match ty {
            constants::UNSIGNED_BYTE | constants::BYTE => (1, false),
            constants::HALF_FLOAT
            | constants::HALF_FLOAT_OES
            | constants::UNSIGNED_SHORT
            | constants::SHORT => (2, false),
            constants::FLOAT | constants::INT | constants::UNSIGNED_INT => (4, false),
            constants::UNSIGNED_SHORT_5_6_5
            | constants::UNSIGNED_SHORT_4_4_4_4
            | constants::UNSIGNED_SHORT_5_5_5_1 => (2, true),
            constants::UNSIGNED_INT_2_10_10_10_REV
            | constants::UNSIGNED_INT_10F_11F_11F_REV
            | constants::UNSIGNED_INT_5_9_9_9_REV => (4, true),
            _ => return None,
        };
        Some(if packed {
            component
        } else {
            channels * component
        })
    }

    pub fn read_pixels(&mut self, x: i32, y: i32, width: i32, height: i32) -> Vec<u8> {
        self.read_pixels_typed(
            x,
            y,
            width,
            height,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
        )
    }

    /// `readPixels` against a display-capped default buffer: every logical pixel samples the
    /// backing plane, so the result is the requested size instead of a clipped one.
    pub(super) fn read_pixels_scaled(
        &self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
    ) -> Result<Vec<u8>, u32> {
        // One bounded sample reports the element width, so the logical resample buffer and
        // the packed result are both priced against the budget before either allocates.
        let texel = self
            .default_target
            .read_pixels_typed_capped(0, 0, 0, 1, 1, format, ty, 4, 0, 0, 0, self.max_memory_bytes)?
            .len();
        let layout = self.pack_layout(width, height, texel)?;
        let logical = (width.max(0) as u64)
            .checked_mul(height.max(0) as u64)
            .and_then(|texels| texels.checked_mul(texel as u64))
            .ok_or(constants::OUT_OF_MEMORY)?;
        if logical > self.max_memory_bytes as u64 {
            return Err(constants::OUT_OF_MEMORY);
        }
        let read = self.backing_read(x, y, width, height);
        let (cols, rows) = (read.backing[2].max(0) as u32, read.backing[3].max(0) as u32);
        let src = self.default_target.read_pixels_typed_capped(
            0,
            read.backing[0],
            read.backing[1],
            cols,
            rows,
            format,
            ty,
            4,
            0,
            0,
            0,
            self.max_memory_bytes,
        )?;
        let tight = self.resample_backing_texels(&src, read, texel);
        self.pack_read_pixels(&tight, &layout, texel)
    }

    /// `PACK_*` row layout for one readback, priced before any buffer is allocated.
    pub(super) fn pack_layout(
        &self,
        width: i32,
        height: i32,
        texel: usize,
    ) -> Result<PackLayout, u32> {
        let (w, h) = (width.max(0) as usize, height.max(0) as usize);
        let budget = self.max_memory_bytes as u64;
        let texels = (w as u64)
            .checked_mul(h as u64)
            .ok_or(constants::OUT_OF_MEMORY)?;
        if texels
            .checked_mul(texel as u64)
            .ok_or(constants::OUT_OF_MEMORY)?
            > budget
        {
            return Err(constants::OUT_OF_MEMORY);
        }
        let align = (self.pack_alignment as u64).max(1);
        let row_texels = if self.pack_row_length > 0 {
            self.pack_row_length as u64
        } else {
            w as u64
        };
        if (self.pack_skip_pixels as u64).saturating_add(w as u64) > row_texels {
            return Err(constants::INVALID_OPERATION);
        }
        let row_bytes = row_texels
            .checked_mul(texel as u64)
            .ok_or(constants::OUT_OF_MEMORY)?;
        let stride = row_bytes
            .checked_add(align - 1)
            .ok_or(constants::OUT_OF_MEMORY)?
            / align
            * align;
        let rows = (self.pack_skip_rows as u64)
            .checked_add(h as u64)
            .ok_or(constants::OUT_OF_MEMORY)?;
        let total = stride.checked_mul(rows).ok_or(constants::OUT_OF_MEMORY)?;
        let last_col = (self.pack_skip_pixels as u64)
            .checked_add(w as u64)
            .ok_or(constants::OUT_OF_MEMORY)?;
        let last_end = rows
            .checked_sub(1)
            .and_then(|last| last.checked_mul(stride))
            .and_then(|base| {
                last_col
                    .checked_mul(texel as u64)
                    .and_then(|end| base.checked_add(end))
            })
            .ok_or(constants::OUT_OF_MEMORY)?;
        if total > budget {
            return Err(constants::OUT_OF_MEMORY);
        }
        if last_end > total {
            return Err(constants::INVALID_OPERATION);
        }
        // Keep the packed layout consistent with the target readback.
        Ok(PackLayout {
            h,
            row_len: w * texel,
            stride: stride as usize,
            total: total as usize,
            skip_rows: self.pack_skip_rows,
            skip_pixels: self.pack_skip_pixels,
        })
    }

    /// Applies the `PACK_*` layout to a tightly packed logical readback.
    pub(super) fn pack_read_pixels(
        &self,
        tight: &[u8],
        layout: &PackLayout,
        texel: usize,
    ) -> Result<Vec<u8>, u32> {
        if layout.is_tight() {
            return Ok(tight.to_vec());
        }
        let mut out = vec![0u8; layout.total];
        for row in 0..layout.h {
            let from = row * layout.row_len;
            let to = (layout.skip_rows + row) * layout.stride + layout.skip_pixels * texel;
            let Some(sample) = tight.get(from..from + layout.row_len) else {
                continue;
            };
            if let Some(slot) = out.get_mut(to..to + layout.row_len) {
                slot.copy_from_slice(sample);
            }
        }
        Ok(out)
    }

    /// Copies only in-bounds packed pixels from a readback, leaving skipped, padding, and
    /// out-of-framebuffer bytes untouched.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn scatter_packed_read_rows(
        bytes: &[u8],
        out: &mut [u8],
        layout: &PackLayout,
        texel: usize,
        x: i32,
        y: i32,
        plane_w: u32,
        plane_h: u32,
    ) {
        let texel = texel.max(1);
        let width = layout.row_len / texel;
        let px = i64::from(x);
        let py = i64::from(y);
        let pw = i64::from(plane_w);
        let ph = i64::from(plane_h);
        let col_start = (-px).clamp(0, width as i64);
        let col_end = (pw - px).clamp(0, width as i64);
        if layout.is_tight()
            && col_start == 0
            && col_end == width as i64
            && py >= 0
            && py + layout.h as i64 <= ph
        {
            let count = bytes.len().min(out.len());
            out[..count].copy_from_slice(&bytes[..count]);
            return;
        }
        if col_end <= col_start {
            return;
        }
        let copy_bytes = (col_end - col_start) as usize * texel;
        let col_offset = col_start as usize * texel;
        for row in 0..layout.h {
            let gl_row = py + row as i64;
            if !(0..ph).contains(&gl_row) {
                continue;
            }
            let at =
                (layout.skip_rows + row) * layout.stride + layout.skip_pixels * texel + col_offset;
            let Some(src) = bytes.get(at..at + copy_bytes) else {
                continue;
            };
            if let Some(dst) = out.get_mut(at..at + copy_bytes) {
                dst.copy_from_slice(src);
            }
        }
    }

    /// Lane decoding class for one uniform-block member type.
    fn ubo_lane_kind(ty: GlType) -> UboLaneKind {
        match ty {
            GlType::Int | GlType::IVec2 | GlType::IVec3 | GlType::IVec4 => UboLaneKind::Int,
            GlType::UInt | GlType::UVec2 | GlType::UVec3 | GlType::UVec4 => UboLaneKind::Uint,
            GlType::Bool | GlType::BVec2 | GlType::BVec3 | GlType::BVec4 => UboLaneKind::Bool,
            _ => UboLaneKind::Float,
        }
    }

    #[inline(never)]
    pub(super) fn sync_uniform_blocks(&mut self, pid: u32) {
        let generation = self.ubo_generation;
        let Some(program) = self.programs.get(&pid) else {
            return;
        };
        if program.slab.block_count() == 0 || program.ubo_sync_generation == generation {
            return;
        }
        let Some(compiled) = program.compiled.as_ref() else {
            return;
        };
        let block_count = program.slab.block_count();
        self.vs_block_bases.clear();
        self.vs_block_bases.resize(block_count, u16::MAX);
        self.fs_block_bases.clear();
        self.fs_block_bases.resize(block_count, u16::MAX);
        for uniform in &compiled.uniforms {
            let Some(block) = &uniform.block_name else {
                continue;
            };
            let block_index = program.slab.block_index(block);
            if block_index == constants::INVALID_INDEX {
                continue;
            }
            let block_index = block_index as usize;
            if let Some(offset) = uniform.vs_offset {
                if let Some(base) = self.vs_block_bases.get_mut(block_index) {
                    *base = (*base).min(offset);
                }
            }
            if let Some(offset) = uniform.fs_offset {
                if let Some(base) = self.fs_block_bases.get_mut(block_index) {
                    *base = (*base).min(offset);
                }
            }
        }
        self.ubo_copies.clear();
        for uniform in &compiled.uniforms {
            let Some(block) = &uniform.block_name else {
                continue;
            };
            let block_index = program.slab.block_index(block);
            if block_index == constants::INVALID_INDEX {
                continue;
            }
            let block_index = block_index as usize;
            let Some(&binding_point) = program.block_bindings.get(block_index) else {
                continue;
            };
            if binding_point == u32::MAX {
                continue;
            }
            let Some(binding) = self
                .ubo_bindings
                .get(binding_point as usize)
                .and_then(|b| *b)
            else {
                continue;
            };
            let array_len = uniform.array_len.max(1) as usize;
            let stride = uniform_block_stride(uniform);
            let count = stride.saturating_mul(array_len);
            let lane_kind = Self::ubo_lane_kind(uniform.ty);
            // `bindBufferBase` tracks the live length so a later `bufferData` growth is seen.
            let bound_end = match binding.size {
                Some(size) => binding.offset.saturating_add(size),
                None => self.buffers.get(&binding.id).map_or(0, |b| b.data.len()),
            };
            if let Some(offset) = uniform.vs_offset {
                let base = self.vs_block_bases.get(block_index).copied().unwrap_or(0);
                let local = offset.saturating_sub(base) as usize;
                let byte = binding.offset.saturating_add(local.saturating_mul(4));
                if byte.saturating_add(count.saturating_mul(4)) <= bound_end {
                    self.ubo_copies.push(UniformBlockCopy {
                        is_vs: true,
                        dst: offset as usize,
                        buffer_id: binding.id,
                        byte,
                        count,
                        lane_kind,
                    });
                }
            }
            if let Some(offset) = uniform.fs_offset {
                let base = self.fs_block_bases.get(block_index).copied().unwrap_or(0);
                let local = offset.saturating_sub(base) as usize;
                let byte = binding.offset.saturating_add(local.saturating_mul(4));
                if byte.saturating_add(count.saturating_mul(4)) <= bound_end {
                    self.ubo_copies.push(UniformBlockCopy {
                        is_vs: false,
                        dst: offset as usize,
                        buffer_id: binding.id,
                        byte,
                        count,
                        lane_kind,
                    });
                }
            }
        }
        let mut changed = false;
        for index in 0..self.ubo_copies.len() {
            let Some(copy) = self.ubo_copies.get(index).copied() else {
                continue;
            };
            let Some(buffer) = self.buffers.get(&copy.buffer_id) else {
                continue;
            };
            let Some(program) = self.programs.get_mut(&pid) else {
                return;
            };
            let uniforms = if copy.is_vs {
                &mut program.vs_uniforms
            } else {
                &mut program.fs_uniforms
            };
            for i in 0..copy.count {
                let base = copy.byte + i * 4;
                let value = read_ubo_lane(buffer.data.get(base..base + 4), copy.lane_kind);
                if let Some(slot) = uniforms.get_mut(copy.dst + i) {
                    if slot.to_bits() != value.to_bits() {
                        *slot = value;
                        changed = true;
                    }
                }
            }
        }
        if let Some(program) = self.programs.get_mut(&pid) {
            if changed {
                program.uniform_gen = program.uniform_gen.wrapping_add(1);
            }
            program.ubo_sync_generation = generation;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::prelude::*;
    use crate::texture::TexelData;
    use std::rc::Rc;

    fn context_quality(quality: GlQuality) -> GlContext {
        let mut ctx = GlContext::new(ContextConfig {
            width: 4,
            height: 4,
            api: GlApi::WebGl2,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        ctx.set_quality(quality);
        ctx
    }

    fn float_texture(ctx: &mut GlContext, internal: u32) -> u32 {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            internal,
            4,
            4,
            constants::RGBA,
            constants::HALF_FLOAT,
            None,
        );
        tex
    }

    /// Top-down 4x4 RGBA32F plane whose red channel names its row and column.
    fn plane_4x4() -> Vec<f32> {
        let mut plane = vec![0.0f32; 4 * 4 * 4];
        for row in 0..4 {
            for col in 0..4 {
                let at = (row * 4 + col) * 4;
                plane[at] = (row * 10 + col) as f32;
                plane[at + 1] = 1.0;
                plane[at + 2] = 2.0;
                plane[at + 3] = 3.0;
            }
        }
        plane
    }

    #[test]
    fn balanced_fbo_sync_stores_rgba32f_plane_as_flipped_f32_without_f16() {
        let mut ctx = context_quality(GlQuality::balanced());
        let tex = float_texture(&mut ctx, constants::RGBA16F);
        let plane = plane_4x4();
        let attachment = Attachment::Texture {
            id: tex,
            level: 0,
            face: 0,
            layer: 0,
        };
        GlContext::sync_color_plane_to_attachment(
            attachment,
            &ColorPlane::Rgba32F(Rc::new(plane.clone())),
            4,
            4,
            true,
            &mut ctx.textures,
            &mut ctx.renderbuffers,
            &mut ctx.memory_bytes,
        );
        let texture = ctx.textures.get(&tex).expect("texture");
        let level = texture.test_level(0, 0).expect("level 0");
        assert_eq!(level.format, TexFormat::Rgba16F);
        assert!(level.y_flipped(), "balanced sync stores top-down rows");
        match &level.data {
            TexelData::F32(data) => assert_eq!(data.as_slice(), plane.as_slice()),
            other => panic!("balanced sync stored {other:?}, expected F32"),
        }
        assert_eq!(texture.level_bytes(0, 0), 4 * 4 * 16);
        // Hydration from the flipped level is one flat copy of the same top-down plane.
        let mut hydrated = vec![0.0f32; 4 * 4 * 4];
        assert!(texture.copy_level_rgba32f_flipped(0, 0, &mut hydrated));
        assert_eq!(hydrated, plane);
        // GL-orientation copies and mutators see reversed rows until normalized.
        let mut gl_order = vec![0.0f32; 4 * 4 * 4];
        assert!(texture.copy_level_rgba32f(0, 0, &mut gl_order));
        let mut expected_gl = Vec::with_capacity(plane.len());
        for row in (0..4).rev() {
            expected_gl.extend_from_slice(&plane[row * 16..(row + 1) * 16]);
        }
        assert_eq!(gl_order, expected_gl);
    }

    #[test]
    fn exact_fbo_sync_still_stores_rgba16f_as_f16_in_gl_orientation() {
        let mut ctx = context_quality(GlQuality::exact());
        let tex = float_texture(&mut ctx, constants::RGBA16F);
        let plane = plane_4x4();
        let attachment = Attachment::Texture {
            id: tex,
            level: 0,
            face: 0,
            layer: 0,
        };
        GlContext::sync_color_plane_to_attachment(
            attachment,
            &ColorPlane::Rgba32F(Rc::new(plane.clone())),
            4,
            4,
            false,
            &mut ctx.textures,
            &mut ctx.renderbuffers,
            &mut ctx.memory_bytes,
        );
        let texture = ctx.textures.get(&tex).expect("texture");
        let level = texture.test_level(0, 0).expect("level 0");
        assert_eq!(level.format, TexFormat::Rgba16F);
        assert!(!level.y_flipped(), "exact sync keeps GL row order");
        assert!(
            matches!(&level.data, TexelData::F16(data) if data.len() == 4 * 4 * 4),
            "exact sync must keep F16 storage"
        );
        assert_eq!(texture.level_bytes(0, 0), 4 * 4 * 8);
    }

    #[test]
    fn balanced_ensure_gl_orientation_restores_gl_rows_before_mutators() {
        let mut ctx = context_quality(GlQuality::balanced());
        let tex = float_texture(&mut ctx, constants::RGBA16F);
        let plane = plane_4x4();
        let attachment = Attachment::Texture {
            id: tex,
            level: 0,
            face: 0,
            layer: 0,
        };
        GlContext::sync_color_plane_to_attachment(
            attachment,
            &ColorPlane::Rgba32F(Rc::new(plane.clone())),
            4,
            4,
            true,
            &mut ctx.textures,
            &mut ctx.renderbuffers,
            &mut ctx.memory_bytes,
        );
        let mut expected_gl = Vec::with_capacity(plane.len());
        for row in (0..4).rev() {
            expected_gl.extend_from_slice(&plane[row * 16..(row + 1) * 16]);
        }
        // generateMipmaps normalizes level 0 before reading its texels.
        ctx.textures
            .get_mut(&tex)
            .expect("texture")
            .generate_mipmaps();
        let texture = ctx.textures.get(&tex).expect("texture");
        assert!(texture.test_level(0, 0).is_some_and(|l| !l.y_flipped()));
        let mut gl_order = vec![0.0f32; 4 * 4 * 4];
        assert!(texture.copy_level_rgba32f(0, 0, &mut gl_order));
        assert_eq!(gl_order, expected_gl);
        assert!(texture.test_level(0, 1).is_some());
    }

    #[test]
    fn tex_sub_image_2d_reuses_rgba8_storage_pointer_across_uploads() {
        let mut ctx = context_quality(GlQuality::exact());
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let first: Vec<u8> = (0..4 * 4 * 4).map(|i| i as u8).collect();
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&first),
        );
        let ptr = match &ctx
            .textures
            .get(&tex)
            .expect("tex")
            .test_level(0, 0)
            .expect("l0")
            .data
        {
            TexelData::U8(data) => data.as_slice().as_ptr() as usize,
            other => panic!("expected U8 storage, got {other:?}"),
        };
        for value in [7u8, 99u8, 250u8] {
            let frame = vec![value; 4 * 4 * 4];
            ctx.tex_sub_image_2d(
                constants::TEXTURE_2D,
                0,
                0,
                0,
                4,
                4,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                &frame,
            );
            let level = ctx
                .textures
                .get(&tex)
                .expect("tex")
                .test_level(0, 0)
                .expect("l0");
            match &level.data {
                TexelData::U8(data) => {
                    assert_eq!(
                        data.as_slice().as_ptr() as usize,
                        ptr,
                        "storage was reallocated"
                    );
                    assert!(data.iter().all(|&b| b == value));
                }
                other => panic!("expected U8 storage, got {other:?}"),
            }
        }
    }
}
