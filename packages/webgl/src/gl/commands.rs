// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-function pipeline state commands and draw-state snapshots.

use super::prelude::*;

/// True for `CONSTANT_COLOR` or `ONE_MINUS_CONSTANT_COLOR`.
fn is_constant_color(factor: crate::target::BlendFactor) -> bool {
    matches!(
        factor,
        crate::target::BlendFactor::ConstantColor
            | crate::target::BlendFactor::OneMinusConstantColor
    )
}

/// True for `CONSTANT_ALPHA` or `ONE_MINUS_CONSTANT_ALPHA`.
fn is_constant_alpha(factor: crate::target::BlendFactor) -> bool {
    matches!(
        factor,
        crate::target::BlendFactor::ConstantAlpha
            | crate::target::BlendFactor::OneMinusConstantAlpha
    )
}

/// WebGL §6.13 rejects mixing constant color and constant alpha in the RGB blend pair.
fn rejects_constant_color_alpha(
    src: crate::target::BlendFactor,
    dst: crate::target::BlendFactor,
) -> bool {
    (is_constant_color(src) && is_constant_alpha(dst))
        || (is_constant_alpha(src) && is_constant_color(dst))
}

impl GlContext {
    pub(super) fn cap_bit_for(api: GlApi, cap: u32) -> Option<u16> {
        let bit = match cap {
            constants::DEPTH_TEST => CAP_DEPTH_TEST,
            constants::STENCIL_TEST => CAP_STENCIL_TEST,
            constants::BLEND => CAP_BLEND,
            constants::CULL_FACE => CAP_CULL_FACE,
            constants::SCISSOR_TEST => CAP_SCISSOR_TEST,
            constants::POLYGON_OFFSET_FILL => CAP_POLYGON_OFFSET_FILL,
            constants::DITHER => 1 << 6,
            constants::SAMPLE_ALPHA_TO_COVERAGE => 1 << 7,
            constants::SAMPLE_COVERAGE => 1 << 8,
            constants::RASTERIZER_DISCARD if api == GlApi::WebGl2 => 1 << 9,
            _ => return None,
        };
        Some(bit)
    }

    pub(super) fn cap_bit(&self, cap: u32) -> Option<u16> {
        Self::cap_bit_for(self.api, cap)
    }

    pub fn enable(&mut self, cap: u32) {
        let Some(bit) = self.cap_bit(cap) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if self.cap_bits & bit == 0 {
            self.cap_bits |= bit;
            self.draw_state_dirty = true;
        }
    }

    pub fn disable(&mut self, cap: u32) {
        let Some(bit) = self.cap_bit(cap) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if self.cap_bits & bit != 0 {
            self.cap_bits &= !bit;
            self.draw_state_dirty = true;
        }
    }

    pub fn is_enabled(&mut self, cap: u32) -> bool {
        match self.cap_bit(cap) {
            Some(bit) => self.cap_bits & bit != 0,
            None => {
                self.set_error(constants::INVALID_ENUM);
                false
            }
        }
    }

    /// True when a known capability bit is set, without reporting an error.
    fn cap_is_set(&self, cap: u32) -> bool {
        Self::cap_bit_for(self.api, cap).is_some_and(|bit| self.cap_bits & bit != 0)
    }

    /// True when `RASTERIZER_DISCARD` discards any primitive or clear this context issues.
    pub(super) fn raster_discard_enabled(&self) -> bool {
        self.cap_is_set(constants::RASTERIZER_DISCARD)
    }

    pub fn viewport(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let next = [x, y, width, height];
        if self.viewport != next {
            self.viewport = next;
            self.draw_state_dirty = true;
        }
    }

    pub fn scissor(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let next = [x, y, width, height];
        if self.scissor_box != next {
            self.scissor_box = next;
            self.draw_state_dirty = true;
        }
    }

    pub fn color_mask(&mut self, r: bool, g: bool, b: bool, a: bool) {
        let next = [r, g, b, a];
        if self.color_mask != next {
            self.color_mask = next;
            self.draw_state_dirty = true;
        }
    }

    pub fn depth_mask(&mut self, flag: bool) {
        if self.depth_mask != flag {
            self.depth_mask = flag;
            self.draw_state_dirty = true;
        }
    }

    pub fn depth_func(&mut self, func: u32) {
        if crate::target::CompareFunc::from_gl(func).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if self.depth_func != func {
            self.depth_func = func;
            self.draw_state_dirty = true;
        }
    }

    pub fn depth_range(&mut self, near: f32, far: f32) {
        if near > far {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let next = [near.clamp(0.0, 1.0), far.clamp(0.0, 1.0)];
        if self.depth_range != next {
            self.depth_range = next;
            self.draw_state_dirty = true;
            self.sync_builtin_uniforms();
        }
    }

    pub fn clear_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.clear_color_value = [r, g, b, a];
    }

    pub fn clear_depth(&mut self, d: f32) {
        self.clear_depth_value = d.clamp(0.0, 1.0);
    }

    pub fn clear_stencil(&mut self, s: i32) {
        self.clear_stencil_value = s;
    }

    /// `glSampleCoverage`: coverage multisampling is not modelled, but the clamped value and
    /// invert flag remain observable through `getParameter`.
    pub fn sample_coverage(&mut self, value: f32, invert: bool) {
        let value = if value.is_nan() {
            0.0
        } else {
            value.clamp(0.0, 1.0)
        };
        self.sample_coverage_value = value;
        self.sample_coverage_invert = invert;
    }

    /// Planes a pending unscissored clear overwrites completely, so hydration can skip them.
    pub(super) fn clear_skip_hydrate_mask(&self, fbo_id: u32, mask: u32) -> u8 {
        if fbo_id == 0 || self.cap_is_set(constants::SCISSOR_TEST) {
            return 0;
        }
        let Some(fbo) = self.framebuffers.get(&fbo_id) else {
            return 0;
        };
        let mut skip = 0u8;
        if mask & constants::COLOR_BUFFER_BIT != 0 && self.color_mask == [true; 4] {
            for index in fbo.draw_buffers.iter().flatten() {
                if *index < MAX_MRT_OUTPUTS && fbo.colors.get(*index).is_some_and(Option::is_some) {
                    skip |= 1u8 << *index;
                }
            }
        }
        if mask & constants::DEPTH_BUFFER_BIT != 0 && self.depth_mask && fbo.depth.is_some() {
            skip |= FBO_DEPTH_DIRTY_BIT;
        }
        if mask & constants::STENCIL_BUFFER_BIT != 0
            && self.stencil_state.front.write_mask == 0xFF
            && fbo.stencil.is_some()
        {
            skip |= FBO_STENCIL_DIRTY_BIT;
        }
        skip
    }

    #[inline(never)]
    pub fn clear(&mut self, mask: u32) {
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
        if self.framebuffer_status_bound(self.bound_draw_fbo) != constants::FRAMEBUFFER_COMPLETE {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        if self.raster_discard_enabled() {
            return;
        }
        let draw_fbo = self.bound_draw_fbo;
        if mask & constants::COLOR_BUFFER_BIT != 0
            && draw_fbo != 0
            && self.has_integer_draw_attachment(draw_fbo)
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let skip = self.clear_skip_hydrate_mask(draw_fbo, mask);
        self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
        if draw_fbo == 0 {
            // An `alpha: false` drawing buffer has no alpha channel, so clear it opaque.
            let mut color = self.clear_color_value;
            if !self.alpha {
                color[3] = 1.0;
            }
            let color_mask = self.color_mask;
            let depth = self.clear_depth_value;
            let depth_mask = self.depth_mask;
            let stencil_value = (self.clear_stencil_value & 0xFF) as u8;
            let stencil_mask = self.stencil_state.front.write_mask;
            let has_color_buffer = self.default_draw_buffer.is_some();
            let target = &mut self.default_target;
            if mask & constants::COLOR_BUFFER_BIT != 0 && has_color_buffer {
                target.clear_color(color, color_mask, scissor);
            }
            if mask & constants::DEPTH_BUFFER_BIT != 0 {
                target.clear_depth(depth, depth_mask, scissor);
            }
            if mask & constants::STENCIL_BUFFER_BIT != 0 {
                target.clear_stencil(stencil_value, stencil_mask, scissor);
            }
            if !self.default_msaa_slices.is_empty() {
                for slice in &mut self.default_msaa_slices {
                    if mask & constants::COLOR_BUFFER_BIT != 0 && has_color_buffer {
                        slice.clear_color(color, color_mask, scissor);
                    }
                    if mask & constants::DEPTH_BUFFER_BIT != 0 {
                        slice.clear_depth(depth, depth_mask, scissor);
                    }
                    if mask & constants::STENCIL_BUFFER_BIT != 0 {
                        slice.clear_stencil(stencil_value, stencil_mask, scissor);
                    }
                }
                self.resolve_default_msaa();
            }
            if !self.alpha {
                self.default_target.force_opaque_alpha();
            }
            self.dirty = true;
        } else {
            let color = self.clear_color_value;
            let color_mask = self.color_mask;
            let depth = self.clear_depth_value;
            let depth_mask = self.depth_mask;
            let stencil_value = (self.clear_stencil_value & 0xFF) as u8;
            let stencil_mask = self.stencil_state.front.write_mask;
            let writes_color = color_mask.iter().any(|&channel| channel);
            let mut dirty_mask = 0u8;
            if let Some(fbo) = self.framebuffers.get(&draw_fbo) {
                if mask & constants::COLOR_BUFFER_BIT != 0 && writes_color {
                    for index in fbo.draw_buffers.into_iter().flatten() {
                        if index < MAX_MRT_OUTPUTS
                            && fbo.target.colors.get(index).is_some_and(Option::is_some)
                        {
                            dirty_mask |= 1u8 << index;
                        }
                    }
                }
                if mask & constants::DEPTH_BUFFER_BIT != 0
                    && depth_mask
                    && fbo.target.depth.is_some()
                {
                    dirty_mask |= FBO_DEPTH_DIRTY_BIT;
                }
                if mask & constants::STENCIL_BUFFER_BIT != 0
                    && stencil_mask != 0
                    && fbo.target.stencil.is_some()
                {
                    dirty_mask |= FBO_STENCIL_DIRTY_BIT;
                }
            }
            self.release_stale_fbo_shared_tex(draw_fbo, dirty_mask, &[]);
            if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                let draw_buffers = fbo.draw_buffers;
                if mask & constants::COLOR_BUFFER_BIT != 0 && writes_color {
                    for index in draw_buffers.into_iter().flatten() {
                        if fbo.target.colors.get(index).is_some_and(Option::is_some) {
                            fbo.target
                                .clear_color_attachment(index, color, color_mask, scissor);
                        }
                        for slice in fbo.msaa_slices.iter_mut() {
                            if slice.colors.get(index).is_some_and(Option::is_some) {
                                slice.clear_color_attachment(index, color, color_mask, scissor);
                            }
                        }
                    }
                }
                if mask & constants::DEPTH_BUFFER_BIT != 0 {
                    fbo.target.clear_depth(depth, depth_mask, scissor);
                    for slice in fbo.msaa_slices.iter_mut() {
                        slice.clear_depth(depth, depth_mask, scissor);
                    }
                }
                if mask & constants::STENCIL_BUFFER_BIT != 0 {
                    fbo.target
                        .clear_stencil(stencil_value, stencil_mask, scissor);
                    for slice in fbo.msaa_slices.iter_mut() {
                        slice.clear_stencil(stencil_value, stencil_mask, scissor);
                    }
                }
            }
            self.mark_fbo_dirty_mask(draw_fbo, dirty_mask);
        }
    }

    /// True when any active color draw buffer resolves to an integer attachment.
    fn has_integer_draw_attachment(&self, draw_fbo: u32) -> bool {
        let Some(fbo) = self.framebuffers.get(&draw_fbo) else {
            return false;
        };
        fbo.draw_buffers.iter().flatten().any(|&index| {
            fbo.colors
                .get(index)
                .copied()
                .flatten()
                .is_some_and(|attachment| {
                    matches!(
                        format_validation::gl_internal_format_class(
                            self.attachment_gl_internal_format(attachment)
                        ),
                        format_validation::InternalFormatClass::SignedInt
                            | format_validation::InternalFormatClass::UnsignedInt
                    )
                })
        })
    }

    /// Format class of one color draw buffer attachment; `None` when it has no image.
    pub(super) fn color_attachment_class(
        &self,
        draw_fbo: u32,
        index: usize,
    ) -> Option<format_validation::InternalFormatClass> {
        if draw_fbo == 0 {
            return (index == 0).then_some(format_validation::InternalFormatClass::FloatOrNorm);
        }
        let fbo = self.framebuffers.get(&draw_fbo)?;
        let attachment = fbo.colors.get(index).copied().flatten()?;
        Some(format_validation::gl_internal_format_class(
            self.attachment_gl_internal_format(attachment),
        ))
    }

    /// Clears one color draw buffer plane with a validated RGBA value.
    fn clear_color_draw_buffer(
        &mut self,
        draw_fbo: u32,
        index: usize,
        rgba: [f32; 4],
        scissor: Option<Rect>,
    ) {
        let mask = self.color_mask;
        let plane_bit = if index < MAX_MRT_OUTPUTS {
            1u8 << index
        } else {
            0
        };
        let skip = self.clear_skip_hydrate_mask(draw_fbo, constants::COLOR_BUFFER_BIT) & plane_bit;
        self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
        if draw_fbo == 0 {
            self.default_target
                .clear_color_attachment(index, rgba, mask, scissor);
            if !self.default_msaa_slices.is_empty() {
                for slice in &mut self.default_msaa_slices {
                    slice.clear_color_attachment(index, rgba, mask, scissor);
                }
                self.resolve_default_msaa();
            }
            self.dirty = true;
        } else {
            let dirty = if let Some(fbo) = self.framebuffers.get(&draw_fbo) {
                if index < MAX_MRT_OUTPUTS
                    && mask.iter().any(|&channel| channel)
                    && fbo.target.colors.get(index).is_some_and(Option::is_some)
                {
                    1u8 << index
                } else {
                    0
                }
            } else {
                0
            };
            self.release_stale_fbo_shared_tex(draw_fbo, dirty, &[]);
            if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                fbo.target
                    .clear_color_attachment(index, rgba, mask, scissor);
                for slice in fbo.msaa_slices.iter_mut() {
                    slice.clear_color_attachment(index, rgba, mask, scissor);
                }
            }
            self.mark_fbo_dirty_mask(draw_fbo, dirty);
        }
    }

    /// Shared integer color clear for `clearBufferiv`/`clearBufferuiv`.
    fn clear_integer_color_buffer(&mut self, drawbuffer: u32, rgba: [f32; 4], signed: bool) {
        if self.lost() {
            return;
        }
        if self.framebuffer_status_bound(self.bound_draw_fbo) != constants::FRAMEBUFFER_COMPLETE {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let slot = drawbuffer as usize;
        if slot >= MAX_MRT_OUTPUTS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let draw_fbo = self.bound_draw_fbo;
        let Some(index) = self.draw_buffer_plane(draw_fbo, slot) else {
            return;
        };
        let expected_matches = match self.color_attachment_class(draw_fbo, index) {
            Some(format_validation::InternalFormatClass::SignedInt) => signed,
            Some(format_validation::InternalFormatClass::UnsignedInt) => !signed,
            Some(format_validation::InternalFormatClass::FloatOrNorm) => {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            None => return,
        };
        if !expected_matches {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.raster_discard_enabled() {
            return;
        }
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        self.clear_color_draw_buffer(draw_fbo, index, rgba, scissor);
    }

    /// `glClearBufferiv`: clears an integer color or stencil draw buffer with signed values.
    pub fn clear_buffer_iv(&mut self, buffer: u32, drawbuffer: u32, values: &[i32]) {
        if buffer == constants::STENCIL {
            if drawbuffer != 0 {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
            let Some(&value) = values.first() else {
                self.set_error(constants::INVALID_VALUE);
                return;
            };
            self.clear_stencil_value((value & 0xFF) as u8);
            return;
        }
        if buffer != constants::COLOR {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let Some(rgba) = values.get(..4) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        self.clear_integer_color_buffer(
            drawbuffer,
            [
                f32::from_bits(rgba[0] as u32),
                f32::from_bits(rgba[1] as u32),
                f32::from_bits(rgba[2] as u32),
                f32::from_bits(rgba[3] as u32),
            ],
            true,
        );
    }

    /// Clears the bound stencil plane with an integer value from `glClearBufferiv`.
    fn clear_stencil_value(&mut self, value: u8) {
        if self.lost() {
            return;
        }
        if self.framebuffer_status_bound(self.bound_draw_fbo) != constants::FRAMEBUFFER_COMPLETE {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        if self.raster_discard_enabled() {
            return;
        }
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let draw_fbo = self.bound_draw_fbo;
        let skip = self.clear_skip_hydrate_mask(draw_fbo, constants::STENCIL_BUFFER_BIT);
        self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
        let mask = self.stencil_state.front.write_mask;
        if draw_fbo == 0 {
            self.default_target.clear_stencil(value, mask, scissor);
            if !self.default_msaa_slices.is_empty() {
                for slice in &mut self.default_msaa_slices {
                    slice.clear_stencil(value, mask, scissor);
                }
                self.resolve_default_msaa();
            }
            self.dirty = true;
        } else {
            let dirty = if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                fbo.target.clear_stencil(value, mask, scissor);
                for slice in fbo.msaa_slices.iter_mut() {
                    slice.clear_stencil(value, mask, scissor);
                }
                if mask != 0 && fbo.target.stencil.is_some() {
                    FBO_STENCIL_DIRTY_BIT
                } else {
                    0
                }
            } else {
                0
            };
            self.mark_fbo_dirty_mask(draw_fbo, dirty);
        }
    }

    /// `glClearBufferuiv`: clears an integer color draw buffer with unsigned values.
    pub fn clear_buffer_uiv(&mut self, buffer: u32, drawbuffer: u32, values: &[u32]) {
        if buffer != constants::COLOR {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let Some(rgba) = values.get(..4) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        self.clear_integer_color_buffer(
            drawbuffer,
            [
                f32::from_bits(rgba[0]),
                f32::from_bits(rgba[1]),
                f32::from_bits(rgba[2]),
                f32::from_bits(rgba[3]),
            ],
            false,
        );
    }

    /// `glClearBufferfv`: clears one color or depth draw buffer with explicit values.
    pub fn clear_bufferfv(&mut self, buffer: u32, drawbuffer: u32, values: &[f32]) {
        if self.lost() {
            return;
        }
        if self.framebuffer_status_bound(self.bound_draw_fbo) != constants::FRAMEBUFFER_COMPLETE {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let draw_fbo = self.bound_draw_fbo;
        match buffer {
            constants::COLOR => {
                let Some(rgba) = values.get(..4) else {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                };
                let rgba = if draw_fbo == 0 && !self.alpha {
                    // An `alpha: false` drawing buffer has no alpha channel, so clear it opaque.
                    [rgba[0], rgba[1], rgba[2], 1.0]
                } else {
                    [rgba[0], rgba[1], rgba[2], rgba[3]]
                };
                // `drawbuffer` is a draw-buffer slot, not an attachment enum: the slot's
                // `drawBuffers` mapping picks the plane, and a `NONE` slot clears nothing.
                let slot = drawbuffer as usize;
                if slot >= MAX_MRT_OUTPUTS {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                let Some(index) = self.draw_buffer_plane(draw_fbo, slot) else {
                    return;
                };
                if matches!(
                    self.color_attachment_class(draw_fbo, index),
                    Some(
                        format_validation::InternalFormatClass::SignedInt
                            | format_validation::InternalFormatClass::UnsignedInt
                    )
                ) {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                if self.raster_discard_enabled() {
                    return;
                }
                self.clear_color_draw_buffer(draw_fbo, index, rgba, scissor);
            }
            constants::DEPTH => {
                let Some(&depth) = values.first() else {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                };
                // The depth plane is not indexed: only draw buffer 0 is defined.
                if drawbuffer != 0 {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                if self.raster_discard_enabled() {
                    return;
                }
                let mask = self.depth_mask;
                let skip = self.clear_skip_hydrate_mask(draw_fbo, constants::DEPTH_BUFFER_BIT);
                self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
                if draw_fbo == 0 {
                    self.default_target.clear_depth(depth, mask, scissor);
                    if !self.default_msaa_slices.is_empty() {
                        for slice in &mut self.default_msaa_slices {
                            slice.clear_depth(depth, mask, scissor);
                        }
                        self.resolve_default_msaa();
                    }
                    self.dirty = true;
                } else {
                    let dirty = if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                        fbo.target.clear_depth(depth, mask, scissor);
                        for slice in fbo.msaa_slices.iter_mut() {
                            slice.clear_depth(depth, mask, scissor);
                        }
                        if mask && fbo.target.depth.is_some() {
                            FBO_DEPTH_DIRTY_BIT
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    self.mark_fbo_dirty_mask(draw_fbo, dirty);
                }
            }
            _ => self.set_error(constants::INVALID_ENUM),
        }
    }

    /// `glClearBufferfi`: clears a depth-stencil buffer with explicit depth and stencil values.
    pub fn clear_bufferfi(&mut self, buffer: u32, drawbuffer: u32, depth: f32, stencil: i32) {
        if self.lost() {
            return;
        }
        if buffer != constants::DEPTH_STENCIL {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if drawbuffer != 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if self.framebuffer_status_bound(self.bound_draw_fbo) != constants::FRAMEBUFFER_COMPLETE {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        if self.raster_discard_enabled() {
            return;
        }
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let draw_fbo = self.bound_draw_fbo;
        let skip = self.clear_skip_hydrate_mask(
            draw_fbo,
            constants::DEPTH_BUFFER_BIT | constants::STENCIL_BUFFER_BIT,
        );
        self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
        let depth_mask = self.depth_mask;
        let stencil_mask = self.stencil_state.front.write_mask;
        let stencil = (stencil & 0xFF) as u8;
        if draw_fbo == 0 {
            self.default_target.clear_depth(depth, depth_mask, scissor);
            self.default_target
                .clear_stencil(stencil, stencil_mask, scissor);
            if !self.default_msaa_slices.is_empty() {
                for slice in &mut self.default_msaa_slices {
                    slice.clear_depth(depth, depth_mask, scissor);
                    slice.clear_stencil(stencil, stencil_mask, scissor);
                }
                self.resolve_default_msaa();
            }
            self.dirty = true;
        } else {
            let mut dirty = 0u8;
            if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                fbo.target.clear_depth(depth, depth_mask, scissor);
                fbo.target.clear_stencil(stencil, stencil_mask, scissor);
                for slice in fbo.msaa_slices.iter_mut() {
                    slice.clear_depth(depth, depth_mask, scissor);
                    slice.clear_stencil(stencil, stencil_mask, scissor);
                }
                if depth_mask && fbo.target.depth.is_some() {
                    dirty |= FBO_DEPTH_DIRTY_BIT;
                }
                if stencil_mask != 0 && fbo.target.stencil.is_some() {
                    dirty |= FBO_STENCIL_DIRTY_BIT;
                }
            }
            self.mark_fbo_dirty_mask(draw_fbo, dirty);
        }
    }

    pub fn blend_func(&mut self, sfactor: u32, dfactor: u32) {
        let (Some(src), Some(dst)) = (
            crate::target::BlendFactor::from_gl(sfactor),
            crate::target::BlendFactor::from_gl(dfactor),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        // WebGL 1 keeps SRC_ALPHA_SATURATE a source-only factor without the extension.
        if self.api == GlApi::WebGl1 && dst == crate::target::BlendFactor::SrcAlphaSaturate {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if rejects_constant_color_alpha(src, dst) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let blend = &mut self.blend_state;
        if blend.src_rgb != src
            || blend.dst_rgb != dst
            || blend.src_alpha != src
            || blend.dst_alpha != dst
        {
            blend.src_rgb = src;
            blend.dst_rgb = dst;
            blend.src_alpha = src;
            blend.dst_alpha = dst;
            self.draw_state_dirty = true;
        }
    }

    pub fn blend_func_separate(
        &mut self,
        src_rgb: u32,
        dst_rgb: u32,
        src_alpha: u32,
        dst_alpha: u32,
    ) {
        let (Some(srgb), Some(drgb), Some(sa), Some(da)) = (
            crate::target::BlendFactor::from_gl(src_rgb),
            crate::target::BlendFactor::from_gl(dst_rgb),
            crate::target::BlendFactor::from_gl(src_alpha),
            crate::target::BlendFactor::from_gl(dst_alpha),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if self.api == GlApi::WebGl1
            && (drgb == crate::target::BlendFactor::SrcAlphaSaturate
                || da == crate::target::BlendFactor::SrcAlphaSaturate)
        {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if rejects_constant_color_alpha(srgb, drgb) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let blend = &mut self.blend_state;
        if blend.src_rgb != srgb
            || blend.dst_rgb != drgb
            || blend.src_alpha != sa
            || blend.dst_alpha != da
        {
            blend.src_rgb = srgb;
            blend.dst_rgb = drgb;
            blend.src_alpha = sa;
            blend.dst_alpha = da;
            self.draw_state_dirty = true;
        }
    }

    pub fn blend_equation(&mut self, mode: u32) {
        let Some(equation) = crate::target::BlendEquation::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let blend = &mut self.blend_state;
        if blend.eq_rgb != equation || blend.eq_alpha != equation {
            blend.eq_rgb = equation;
            blend.eq_alpha = equation;
            self.draw_state_dirty = true;
        }
    }

    pub fn blend_equation_separate(&mut self, rgb: u32, alpha: u32) {
        let (Some(rgb_eq), Some(alpha_eq)) = (
            crate::target::BlendEquation::from_gl(rgb),
            crate::target::BlendEquation::from_gl(alpha),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let blend = &mut self.blend_state;
        if blend.eq_rgb != rgb_eq || blend.eq_alpha != alpha_eq {
            blend.eq_rgb = rgb_eq;
            blend.eq_alpha = alpha_eq;
            self.draw_state_dirty = true;
        }
    }

    pub fn blend_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        let next = [
            r.clamp(0.0, 1.0),
            g.clamp(0.0, 1.0),
            b.clamp(0.0, 1.0),
            a.clamp(0.0, 1.0),
        ];
        if self.blend_state.constant_color != next {
            self.blend_state.constant_color = next;
            self.draw_state_dirty = true;
        }
    }

    pub(super) fn face_pair(&self, face: u32) -> Option<([bool; 2], bool)> {
        match face {
            constants::FRONT => Some(([true, false], false)),
            constants::BACK => Some(([false, true], false)),
            constants::FRONT_AND_BACK => Some(([true, true], true)),
            _ => None,
        }
    }

    pub fn stencil_func(&mut self, func: u32, ref_val: i32, mask: u32) {
        if crate::target::CompareFunc::from_gl(func).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let compare =
            crate::target::CompareFunc::from_gl(func).unwrap_or(crate::target::CompareFunc::Always);
        let before = self.stencil_state;
        for face in [&mut self.stencil_state.front, &mut self.stencil_state.back] {
            face.func = compare;
            face.ref_val = ref_val.clamp(0, 255) as u8;
            face.read_mask = (mask & 0xFF) as u8;
        }
        if self.stencil_state != before {
            self.draw_state_dirty = true;
        }
    }

    pub fn stencil_func_separate(&mut self, face: u32, func: u32, ref_val: i32, mask: u32) {
        if crate::target::CompareFunc::from_gl(func).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let Some((faces, _)) = self.face_pair(face) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let compare =
            crate::target::CompareFunc::from_gl(func).unwrap_or(crate::target::CompareFunc::Always);
        let before = self.stencil_state;
        if faces[0] {
            self.stencil_state.front.func = compare;
            self.stencil_state.front.ref_val = ref_val.clamp(0, 255) as u8;
            self.stencil_state.front.read_mask = (mask & 0xFF) as u8;
        }
        if faces[1] {
            self.stencil_state.back.func = compare;
            self.stencil_state.back.ref_val = ref_val.clamp(0, 255) as u8;
            self.stencil_state.back.read_mask = (mask & 0xFF) as u8;
        }
        if self.stencil_state != before {
            self.draw_state_dirty = true;
        }
    }

    pub fn stencil_op(&mut self, fail: u32, zfail: u32, zpass: u32) {
        let (Some(fail_op), Some(zfail_op), Some(zpass_op)) = (
            crate::target::StencilOp::from_gl(fail),
            crate::target::StencilOp::from_gl(zfail),
            crate::target::StencilOp::from_gl(zpass),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let before = self.stencil_state;
        for face in [&mut self.stencil_state.front, &mut self.stencil_state.back] {
            face.fail = fail_op;
            face.zfail = zfail_op;
            face.zpass = zpass_op;
        }
        if self.stencil_state != before {
            self.draw_state_dirty = true;
        }
    }

    pub fn stencil_op_separate(&mut self, face: u32, fail: u32, zfail: u32, zpass: u32) {
        let (Some(fail_op), Some(zfail_op), Some(zpass_op)) = (
            crate::target::StencilOp::from_gl(fail),
            crate::target::StencilOp::from_gl(zfail),
            crate::target::StencilOp::from_gl(zpass),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let Some((faces, _)) = self.face_pair(face) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let before = self.stencil_state;
        if faces[0] {
            self.stencil_state.front.fail = fail_op;
            self.stencil_state.front.zfail = zfail_op;
            self.stencil_state.front.zpass = zpass_op;
        }
        if faces[1] {
            self.stencil_state.back.fail = fail_op;
            self.stencil_state.back.zfail = zfail_op;
            self.stencil_state.back.zpass = zpass_op;
        }
        if self.stencil_state != before {
            self.draw_state_dirty = true;
        }
    }

    pub fn stencil_mask(&mut self, mask: u32) {
        let before = self.stencil_state;
        self.stencil_state.front.write_mask = (mask & 0xFF) as u8;
        self.stencil_state.back.write_mask = (mask & 0xFF) as u8;
        if self.stencil_state != before {
            self.draw_state_dirty = true;
        }
    }

    pub fn stencil_mask_separate(&mut self, face: u32, mask: u32) {
        let Some((faces, _)) = self.face_pair(face) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let before = self.stencil_state;
        if faces[0] {
            self.stencil_state.front.write_mask = (mask & 0xFF) as u8;
        }
        if faces[1] {
            self.stencil_state.back.write_mask = (mask & 0xFF) as u8;
        }
        if self.stencil_state != before {
            self.draw_state_dirty = true;
        }
    }

    pub fn cull_face(&mut self, mode: u32) {
        if !matches!(
            mode,
            constants::FRONT | constants::BACK | constants::FRONT_AND_BACK
        ) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if self.cull_mode != mode {
            self.cull_mode = mode;
            self.draw_state_dirty = true;
        }
    }

    pub fn front_face(&mut self, mode: u32) {
        if !matches!(mode, constants::CW | constants::CCW) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if self.front_face != mode {
            self.front_face = mode;
            self.draw_state_dirty = true;
        }
    }

    pub fn polygon_offset(&mut self, factor: f32, units: f32) {
        if self.polygon_offset_factor != factor || self.polygon_offset_units != units {
            self.polygon_offset_factor = factor;
            self.polygon_offset_units = units;
            self.draw_state_dirty = true;
        }
    }

    pub fn line_width(&mut self, width: f32) {
        if width <= 0.0 || !width.is_finite() {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if self.line_width != width {
            self.line_width = width;
            self.draw_state_dirty = true;
        }
    }

    /// True when an active draw buffer writes an integer color attachment, where blending is
    /// skipped per GLES 3.0 §4.1.7.
    pub(super) fn draw_fbo_blendable(&self, draw_fbo: u32) -> bool {
        if draw_fbo == 0 {
            return true;
        }
        let Some(fbo) = self.framebuffers.get(&draw_fbo) else {
            return true;
        };
        !fbo.draw_buffers.iter().flatten().any(|&index| {
            fbo.colors
                .get(index)
                .copied()
                .flatten()
                .is_some_and(|attachment| {
                    matches!(
                        format_validation::gl_internal_format_class(
                            self.attachment_gl_internal_format(attachment)
                        ),
                        format_validation::InternalFormatClass::SignedInt
                            | format_validation::InternalFormatClass::UnsignedInt
                    )
                })
        })
    }

    #[cfg(test)]
    pub(super) fn draw_state_snapshot(&self) -> DrawState {
        let draw_buffers = if self.bound_draw_fbo == 0 {
            [self.default_draw_buffer, None, None, None]
        } else {
            self.framebuffers
                .get(&self.bound_draw_fbo)
                .map_or([Some(0), None, None, None], |f| f.draw_buffers)
        };
        let cull_mode = if !self.cap_is_set(constants::CULL_FACE) {
            CullMode::None
        } else {
            match self.cull_mode {
                constants::FRONT => CullMode::Front,
                constants::BACK => CullMode::Back,
                _ => CullMode::FrontAndBack,
            }
        };
        let viewport = if self.bound_draw_fbo == 0 {
            self.backing_rect(self.viewport)
        } else {
            self.viewport
        };
        DrawState {
            viewport: Rect {
                x: viewport[0],
                y: viewport[1],
                w: viewport[2],
                h: viewport[3],
            },
            scissor: if self.cap_is_set(constants::SCISSOR_TEST) {
                Some(self.scissor_rect())
            } else {
                None
            },
            cull_mode,
            front_face: if self.front_face == constants::CW {
                FrontFace::Cw
            } else {
                FrontFace::Ccw
            },
            depth: DepthState {
                test_enabled: self.cap_is_set(constants::DEPTH_TEST),
                write_mask: self.depth_mask,
                func: crate::target::CompareFunc::from_gl(self.depth_func)
                    .unwrap_or(crate::target::CompareFunc::Less),
                range_near: self.depth_range[0],
                range_far: self.depth_range[1],
            },
            stencil: StencilState {
                enabled: self.cap_is_set(constants::STENCIL_TEST),
                ..self.stencil_state
            },
            blend: BlendState {
                enabled: self.cap_is_set(constants::BLEND)
                    && self.draw_fbo_blendable(self.bound_draw_fbo),
                ..self.blend_state
            },
            color_mask: self.color_mask,
            polygon_offset_enabled: self.cap_is_set(constants::POLYGON_OFFSET_FILL),
            polygon_offset_factor: self.polygon_offset_factor,
            polygon_offset_units: self.polygon_offset_units,
            line_width: self.line_width,
            draw_buffers,
            force_opaque_alpha: self.bound_draw_fbo == 0 && !self.alpha,
            sample_offset: [0.0, 0.0],
            alpha_to_coverage_threshold: None,
        }
    }

    /// Refreshes the context's draw-state scratch so a draw never keeps `DrawState` on stack.
    /// A clean draw reuses the scratch; FBO buffers are re-checked because `framebuffers.rs`
    /// can rebind or remap them without touching `draw_state_dirty`.
    #[inline(never)]
    pub(super) fn refresh_draw_state(&mut self) {
        if !self.draw_state_dirty && self.bound_draw_fbo == self.draw_state_fbo {
            if self.bound_draw_fbo == 0 {
                return;
            }
            let current = self
                .framebuffers
                .get(&self.bound_draw_fbo)
                .map(|fbo| fbo.draw_buffers);
            let blend_enabled =
                self.cap_is_set(constants::BLEND) && self.draw_fbo_blendable(self.bound_draw_fbo);
            if current == Some(self.draw_state.draw_buffers)
                && self.draw_state.blend.enabled == blend_enabled
            {
                return;
            }
        }
        let caps = self.cap_bits;
        let fbo_buffers = if self.bound_draw_fbo == 0 {
            None
        } else {
            self.framebuffers
                .get(&self.bound_draw_fbo)
                .map(|f| f.draw_buffers)
        };
        let cull_mode = if caps & CAP_CULL_FACE == 0 {
            CullMode::None
        } else {
            match self.cull_mode {
                constants::FRONT => CullMode::Front,
                constants::BACK => CullMode::Back,
                _ => CullMode::FrontAndBack,
            }
        };
        let viewport = if self.bound_draw_fbo == 0 {
            self.backing_rect(self.viewport)
        } else {
            self.viewport
        };
        let scissor = if caps & CAP_SCISSOR_TEST != 0 {
            Some(self.scissor_rect())
        } else {
            None
        };
        let front_face = if self.front_face == constants::CW {
            FrontFace::Cw
        } else {
            FrontFace::Ccw
        };
        let depth = DepthState {
            test_enabled: caps & CAP_DEPTH_TEST != 0,
            write_mask: self.depth_mask,
            func: crate::target::CompareFunc::from_gl(self.depth_func)
                .unwrap_or(crate::target::CompareFunc::Less),
            range_near: self.depth_range[0],
            range_far: self.depth_range[1],
        };
        let stencil = StencilState {
            enabled: caps & CAP_STENCIL_TEST != 0,
            ..self.stencil_state
        };
        let blend = BlendState {
            enabled: caps & CAP_BLEND != 0 && self.draw_fbo_blendable(self.bound_draw_fbo),
            ..self.blend_state
        };
        let color_mask = self.color_mask;
        let polygon_offset_enabled = caps & CAP_POLYGON_OFFSET_FILL != 0;
        let polygon_offset_factor = self.polygon_offset_factor;
        let polygon_offset_units = self.polygon_offset_units;
        let line_width = self.line_width;
        let force_opaque_alpha = self.bound_draw_fbo == 0 && !self.alpha;
        let state = &mut self.draw_state;
        state.viewport = Rect {
            x: viewport[0],
            y: viewport[1],
            w: viewport[2],
            h: viewport[3],
        };
        state.scissor = scissor;
        state.cull_mode = cull_mode;
        state.front_face = front_face;
        state.depth = depth;
        state.stencil = stencil;
        state.blend = blend;
        state.color_mask = color_mask;
        state.polygon_offset_enabled = polygon_offset_enabled;
        state.polygon_offset_factor = polygon_offset_factor;
        state.polygon_offset_units = polygon_offset_units;
        state.line_width = line_width;
        match fbo_buffers {
            Some(buffers) => state.draw_buffers = buffers,
            None => {
                state.draw_buffers = [None; 4];
                state.draw_buffers[0] = self.default_draw_buffer;
            }
        }
        state.force_opaque_alpha = force_opaque_alpha;
        self.draw_state_dirty = false;
        self.draw_state_fbo = self.bound_draw_fbo;
        #[cfg(test)]
        {
            self.draw_state_refreshes += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::prelude::*;

    fn context(alpha: bool) -> GlContext {
        GlContext::new(ContextConfig {
            width: 8,
            height: 8,
            api: GlApi::WebGl2,
            depth: true,
            stencil: true,
            alpha,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context")
    }

    fn assert_matches_snapshot(ctx: &GlContext) {
        let expected = ctx.draw_state_snapshot();
        let actual = &ctx.draw_state;
        assert_eq!(actual.viewport, expected.viewport);
        assert_eq!(actual.scissor, expected.scissor);
        assert_eq!(actual.cull_mode, expected.cull_mode);
        assert_eq!(actual.front_face, expected.front_face);
        assert_eq!(actual.depth, expected.depth);
        assert_eq!(actual.stencil, expected.stencil);
        assert_eq!(actual.blend, expected.blend);
        assert_eq!(actual.color_mask, expected.color_mask);
        assert_eq!(
            actual.polygon_offset_enabled,
            expected.polygon_offset_enabled
        );
        assert_eq!(actual.polygon_offset_factor, expected.polygon_offset_factor);
        assert_eq!(actual.polygon_offset_units, expected.polygon_offset_units);
        assert_eq!(actual.line_width, expected.line_width);
        assert_eq!(actual.draw_buffers, expected.draw_buffers);
        assert_eq!(actual.force_opaque_alpha, expected.force_opaque_alpha);
    }

    fn refresh_checked(ctx: &mut GlContext) {
        ctx.refresh_draw_state();
        assert_matches_snapshot(ctx);
    }

    #[test]
    fn refresh_draw_state_skips_clean_draws_and_tracks_every_change() {
        let mut ctx = context(false);
        refresh_checked(&mut ctx);
        assert_eq!(ctx.draw_state_refreshes, 1);
        refresh_checked(&mut ctx);
        assert_eq!(
            ctx.draw_state_refreshes, 1,
            "an unchanged draw reuses draw_state"
        );

        // Every state mutator marks the scratch dirty once and ignores redundant repeats.
        let expect_change = |ctx: &mut GlContext, label: &str| {
            let before = ctx.draw_state_refreshes;
            refresh_checked(ctx);
            assert_eq!(
                ctx.draw_state_refreshes,
                before + 1,
                "changed state must rebuild: {label}"
            );
            refresh_checked(ctx);
            assert_eq!(
                ctx.draw_state_refreshes,
                before + 1,
                "clean repeat must reuse: {label}"
            );
        };
        ctx.enable(constants::DEPTH_TEST);
        expect_change(&mut ctx, "enable depth");
        ctx.enable(constants::DEPTH_TEST);
        refresh_checked(&mut ctx);
        assert_eq!(ctx.draw_state_refreshes, 2);
        ctx.enable(constants::BLEND);
        expect_change(&mut ctx, "enable blend");
        ctx.enable(constants::SCISSOR_TEST);
        expect_change(&mut ctx, "enable scissor");
        ctx.enable(constants::CULL_FACE);
        expect_change(&mut ctx, "enable cull");
        ctx.enable(constants::POLYGON_OFFSET_FILL);
        expect_change(&mut ctx, "enable polygon offset");
        ctx.disable(constants::BLEND);
        expect_change(&mut ctx, "disable blend");
        ctx.disable(constants::BLEND);
        ctx.disable(constants::BLEND);
        refresh_checked(&mut ctx);
        assert_eq!(ctx.draw_state_refreshes, 7);

        ctx.viewport(1, 2, 4, 4);
        expect_change(&mut ctx, "viewport");
        ctx.viewport(1, 2, 4, 4);
        ctx.scissor(0, 1, 2, 3);
        expect_change(&mut ctx, "scissor");
        ctx.scissor(0, 1, 2, 3);
        ctx.color_mask(false, true, false, true);
        expect_change(&mut ctx, "color mask");
        ctx.color_mask(false, true, false, true);
        ctx.depth_mask(false);
        expect_change(&mut ctx, "depth mask");
        ctx.depth_mask(false);
        ctx.depth_func(constants::GREATER);
        expect_change(&mut ctx, "depth func");
        ctx.depth_func(constants::GREATER);
        ctx.depth_range(0.25, 0.75);
        expect_change(&mut ctx, "depth range");
        ctx.depth_range(0.25, 0.75);

        // Rejected values keep their error and leave the cached scratch untouched.
        let before = ctx.draw_state_refreshes;
        ctx.viewport(0, 0, -1, 4);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
        ctx.depth_range(0.8, 0.2);
        assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
        ctx.depth_func(0xDEAD);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        refresh_checked(&mut ctx);
        assert_eq!(ctx.draw_state_refreshes, before);

        ctx.blend_func(constants::SRC_ALPHA, constants::ONE_MINUS_SRC_ALPHA);
        expect_change(&mut ctx, "blend func");
        ctx.blend_func(constants::SRC_ALPHA, constants::ONE_MINUS_SRC_ALPHA);
        ctx.blend_func_separate(
            constants::ONE,
            constants::ONE,
            constants::SRC_ALPHA,
            constants::ZERO,
        );
        expect_change(&mut ctx, "blend func separate");
        ctx.blend_func_separate(
            constants::ONE,
            constants::ONE,
            constants::SRC_ALPHA,
            constants::ZERO,
        );
        ctx.blend_equation(constants::FUNC_SUBTRACT);
        expect_change(&mut ctx, "blend equation");
        ctx.blend_equation(constants::FUNC_SUBTRACT);
        ctx.blend_equation_separate(constants::FUNC_SUBTRACT, constants::FUNC_ADD);
        expect_change(&mut ctx, "blend equation separate");
        ctx.blend_equation_separate(constants::FUNC_SUBTRACT, constants::FUNC_ADD);
        ctx.blend_color(0.5, 0.25, 0.75, 1.0);
        expect_change(&mut ctx, "blend color");

        ctx.stencil_func(constants::LESS, 1, 0xFF);
        expect_change(&mut ctx, "stencil func");
        ctx.stencil_func(constants::LESS, 1, 0xFF);
        ctx.stencil_func_separate(constants::BACK, constants::EQUAL, 2, 0x0F);
        expect_change(&mut ctx, "stencil func separate");
        ctx.stencil_func_separate(constants::BACK, constants::EQUAL, 2, 0x0F);
        ctx.stencil_op(constants::KEEP, constants::INCR, constants::DECR);
        expect_change(&mut ctx, "stencil op");
        ctx.stencil_op(constants::KEEP, constants::INCR, constants::DECR);
        ctx.stencil_op_separate(
            constants::FRONT,
            constants::REPLACE,
            constants::ZERO,
            constants::INVERT,
        );
        expect_change(&mut ctx, "stencil op separate");
        ctx.stencil_op_separate(
            constants::FRONT,
            constants::REPLACE,
            constants::ZERO,
            constants::INVERT,
        );
        ctx.stencil_mask(0x0F);
        expect_change(&mut ctx, "stencil mask");
        ctx.stencil_mask(0x0F);
        ctx.stencil_mask_separate(constants::BACK, 0xF0);
        expect_change(&mut ctx, "stencil mask separate");
        ctx.stencil_mask_separate(constants::BACK, 0xF0);

        ctx.cull_face(constants::FRONT);
        expect_change(&mut ctx, "cull face");
        ctx.cull_face(constants::FRONT);
        ctx.front_face(constants::CW);
        expect_change(&mut ctx, "front face");
        ctx.front_face(constants::CW);
        ctx.polygon_offset(1.0, 2.0);
        expect_change(&mut ctx, "polygon offset");
        ctx.polygon_offset(1.0, 2.0);
        ctx.line_width(2.0);
        expect_change(&mut ctx, "line width");
        ctx.line_width(2.0);

        // FBO switches and remapped draw buffers are detected without a dirty hook.
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        expect_change(&mut ctx, "bind fbo");
        assert!(!ctx.draw_state.force_opaque_alpha);
        let before = ctx.draw_state_refreshes;
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        refresh_checked(&mut ctx);
        assert_eq!(ctx.draw_state_refreshes, before);
        ctx.draw_buffers(&[constants::COLOR_ATTACHMENT1]);
        expect_change(&mut ctx, "draw buffers");
        assert_eq!(ctx.draw_state.draw_buffers[0], Some(1));
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        expect_change(&mut ctx, "unbind fbo");
        assert!(ctx.draw_state.force_opaque_alpha);
        assert_eq!(ctx.draw_state.draw_buffers, [Some(0), None, None, None]);

        // Resize preserves the logical viewport and scissor boxes; a display cap rescales them.
        ctx.resize(4, 4).expect("resize");
        expect_change(&mut ctx, "resize");
        assert_eq!(
            ctx.get_parameter(constants::VIEWPORT),
            ParameterValue::Ints(vec![1, 2, 4, 4])
        );
        assert_eq!(
            ctx.get_parameter(constants::SCISSOR_BOX),
            ParameterValue::Ints(vec![0, 1, 2, 3])
        );
        assert_eq!(
            ctx.draw_state.viewport,
            Rect {
                x: 1,
                y: 2,
                w: 4,
                h: 4
            }
        );
        ctx.set_quality(GlQuality::balanced());
        ctx.resize(8, 8).expect("resize");
        refresh_checked(&mut ctx);
        ctx.set_display_size(4, 4);
        expect_change(&mut ctx, "display cap");
        assert_eq!(
            ctx.draw_state.viewport,
            Rect {
                x: 0,
                y: 1,
                w: 2,
                h: 2
            }
        );
    }
}
