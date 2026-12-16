// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-function pipeline state commands and draw-state snapshots.

use super::prelude::*;

impl GlContext {
    pub(super) fn cap_bit(cap: u32) -> Option<u16> {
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
            constants::RASTERIZER_DISCARD => 1 << 9,
            _ => return None,
        };
        Some(bit)
    }

    pub fn enable(&mut self, cap: u32) {
        let Some(bit) = Self::cap_bit(cap) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.cap_bits |= bit;
    }

    pub fn disable(&mut self, cap: u32) {
        let Some(bit) = Self::cap_bit(cap) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.cap_bits &= !bit;
    }

    pub fn is_enabled(&self, cap: u32) -> bool {
        Self::cap_bit(cap).is_some_and(|bit| self.cap_bits & bit != 0)
    }

    pub fn viewport(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        self.viewport = [x, y, width, height];
    }

    pub fn scissor(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        self.scissor_box = [x, y, width, height];
    }

    pub fn color_mask(&mut self, r: bool, g: bool, b: bool, a: bool) {
        self.color_mask = [r, g, b, a];
    }

    pub fn depth_mask(&mut self, flag: bool) {
        self.depth_mask = flag;
    }

    pub fn depth_func(&mut self, func: u32) {
        if crate::target::CompareFunc::from_gl(func).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        self.depth_func = func;
    }

    pub fn depth_range(&mut self, near: f32, far: f32) {
        if near > far {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        self.depth_range = [near.clamp(0.0, 1.0), far.clamp(0.0, 1.0)];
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

    /// Planes a pending unscissored clear overwrites completely, so hydration can skip them.
    pub(super) fn clear_skip_hydrate_mask(&self, fbo_id: u32, mask: u32) -> u8 {
        if fbo_id == 0 || self.is_enabled(constants::SCISSOR_TEST) {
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
        if self.check_framebuffer_status(constants::DRAW_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let scissor = if self.is_enabled(constants::SCISSOR_TEST) {
            Some(self.scissor_rect())
        } else {
            None
        };
        let draw_fbo = self.bound_draw_fbo;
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
            let target = &mut self.default_target;
            if mask & constants::COLOR_BUFFER_BIT != 0 {
                target.clear_color(color, color_mask, scissor);
            }
            if mask & constants::DEPTH_BUFFER_BIT != 0 {
                target.clear_depth(depth, depth_mask, scissor);
            }
            if mask & constants::STENCIL_BUFFER_BIT != 0 {
                target.clear_stencil(stencil_value, stencil_mask, scissor);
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
            let mut dirty_mask = 0u8;
            let writes_color = color_mask.iter().any(|&channel| channel);
            if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                let draw_buffers = fbo.draw_buffers;
                if mask & constants::COLOR_BUFFER_BIT != 0 && writes_color {
                    for index in draw_buffers.into_iter().flatten() {
                        if fbo.target.colors.get(index).is_some_and(Option::is_some) {
                            fbo.target
                                .clear_color_attachment(index, color, color_mask, scissor);
                            if index < MAX_MRT_OUTPUTS {
                                dirty_mask |= 1u8 << index;
                            }
                        }
                    }
                }
                if mask & constants::DEPTH_BUFFER_BIT != 0 {
                    fbo.target.clear_depth(depth, depth_mask, scissor);
                    if depth_mask && fbo.target.depth.is_some() {
                        dirty_mask |= FBO_DEPTH_DIRTY_BIT;
                    }
                }
                if mask & constants::STENCIL_BUFFER_BIT != 0 {
                    fbo.target
                        .clear_stencil(stencil_value, stencil_mask, scissor);
                    if stencil_mask != 0 && fbo.target.stencil.is_some() {
                        dirty_mask |= FBO_STENCIL_DIRTY_BIT;
                    }
                }
            }
            self.mark_fbo_dirty_mask(draw_fbo, dirty_mask);
        }
    }

    /// `glClearBufferfv`: clears one color or depth draw buffer with explicit values.
    pub fn clear_bufferfv(&mut self, buffer: u32, drawbuffer: u32, values: &[f32]) {
        if self.lost() {
            return;
        }
        if self.check_framebuffer_status(constants::DRAW_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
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
                let mask = self.color_mask;
                let plane_bit = if index < MAX_MRT_OUTPUTS {
                    1u8 << index
                } else {
                    0
                };
                let skip =
                    self.clear_skip_hydrate_mask(draw_fbo, constants::COLOR_BUFFER_BIT) & plane_bit;
                self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
                if draw_fbo == 0 {
                    self.default_target
                        .clear_color_attachment(index, rgba, mask, scissor);
                    self.dirty = true;
                } else {
                    let dirty = if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                        fbo.target
                            .clear_color_attachment(index, rgba, mask, scissor);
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
                    self.mark_fbo_dirty_mask(draw_fbo, dirty);
                }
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
                let mask = self.depth_mask;
                let skip = self.clear_skip_hydrate_mask(draw_fbo, constants::DEPTH_BUFFER_BIT);
                self.ensure_fbo_hydrated_for_clear(draw_fbo, skip);
                if draw_fbo == 0 {
                    self.default_target.clear_depth(depth, mask, scissor);
                    self.dirty = true;
                } else {
                    let dirty = if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                        fbo.target.clear_depth(depth, mask, scissor);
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
        if self.check_framebuffer_status(constants::DRAW_FRAMEBUFFER)
            != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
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
            self.dirty = true;
        } else {
            let mut dirty = 0u8;
            if let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) {
                fbo.target.clear_depth(depth, depth_mask, scissor);
                fbo.target.clear_stencil(stencil, stencil_mask, scissor);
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
        if dfactor == constants::SRC_ALPHA_SATURATE {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let (Some(src), Some(dst)) = (
            crate::target::BlendFactor::from_gl(sfactor),
            crate::target::BlendFactor::from_gl(dfactor),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.blend_state.src_rgb = src;
        self.blend_state.dst_rgb = dst;
        self.blend_state.src_alpha = src;
        self.blend_state.dst_alpha = dst;
    }

    pub fn blend_func_separate(
        &mut self,
        src_rgb: u32,
        dst_rgb: u32,
        src_alpha: u32,
        dst_alpha: u32,
    ) {
        if dst_rgb == constants::SRC_ALPHA_SATURATE || dst_alpha == constants::SRC_ALPHA_SATURATE {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let (Some(srgb), Some(drgb), Some(sa), Some(da)) = (
            crate::target::BlendFactor::from_gl(src_rgb),
            crate::target::BlendFactor::from_gl(dst_rgb),
            crate::target::BlendFactor::from_gl(src_alpha),
            crate::target::BlendFactor::from_gl(dst_alpha),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.blend_state.src_rgb = srgb;
        self.blend_state.dst_rgb = drgb;
        self.blend_state.src_alpha = sa;
        self.blend_state.dst_alpha = da;
    }

    pub fn blend_equation(&mut self, mode: u32) {
        let Some(equation) = crate::target::BlendEquation::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.blend_state.eq_rgb = equation;
        self.blend_state.eq_alpha = equation;
    }

    pub fn blend_equation_separate(&mut self, rgb: u32, alpha: u32) {
        let (Some(rgb_eq), Some(alpha_eq)) = (
            crate::target::BlendEquation::from_gl(rgb),
            crate::target::BlendEquation::from_gl(alpha),
        ) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        self.blend_state.eq_rgb = rgb_eq;
        self.blend_state.eq_alpha = alpha_eq;
    }

    pub fn blend_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.blend_state.constant_color = [
            r.clamp(0.0, 1.0),
            g.clamp(0.0, 1.0),
            b.clamp(0.0, 1.0),
            a.clamp(0.0, 1.0),
        ];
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
        for face in [&mut self.stencil_state.front, &mut self.stencil_state.back] {
            face.func = compare;
            face.ref_val = (ref_val & 0xFF) as u8;
            face.read_mask = (mask & 0xFF) as u8;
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
        if faces[0] {
            self.stencil_state.front.func = compare;
            self.stencil_state.front.ref_val = (ref_val & 0xFF) as u8;
            self.stencil_state.front.read_mask = (mask & 0xFF) as u8;
        }
        if faces[1] {
            self.stencil_state.back.func = compare;
            self.stencil_state.back.ref_val = (ref_val & 0xFF) as u8;
            self.stencil_state.back.read_mask = (mask & 0xFF) as u8;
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
        for face in [&mut self.stencil_state.front, &mut self.stencil_state.back] {
            face.fail = fail_op;
            face.zfail = zfail_op;
            face.zpass = zpass_op;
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
    }

    pub fn stencil_mask(&mut self, mask: u32) {
        self.stencil_state.front.write_mask = (mask & 0xFF) as u8;
        self.stencil_state.back.write_mask = (mask & 0xFF) as u8;
    }

    pub fn stencil_mask_separate(&mut self, face: u32, mask: u32) {
        let Some((faces, _)) = self.face_pair(face) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if faces[0] {
            self.stencil_state.front.write_mask = (mask & 0xFF) as u8;
        }
        if faces[1] {
            self.stencil_state.back.write_mask = (mask & 0xFF) as u8;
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
        self.cull_mode = mode;
    }

    pub fn front_face(&mut self, mode: u32) {
        if !matches!(mode, constants::CW | constants::CCW) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        self.front_face = mode;
    }

    pub fn polygon_offset(&mut self, factor: f32, units: f32) {
        self.polygon_offset_factor = factor;
        self.polygon_offset_units = units;
    }

    pub fn line_width(&mut self, width: f32) {
        if width <= 0.0 || !width.is_finite() {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        self.line_width = width;
    }

    #[cfg(test)]
    pub(super) fn draw_state_snapshot(&self) -> DrawState {
        let draw_buffers = if self.bound_draw_fbo == 0 {
            [Some(0), None, None, None]
        } else {
            self.framebuffers
                .get(&self.bound_draw_fbo)
                .map_or([Some(0), None, None, None], |f| f.draw_buffers)
        };
        let cull_mode = if !self.is_enabled(constants::CULL_FACE) {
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
            scissor: if self.is_enabled(constants::SCISSOR_TEST) {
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
                test_enabled: self.is_enabled(constants::DEPTH_TEST),
                write_mask: self.depth_mask,
                func: crate::target::CompareFunc::from_gl(self.depth_func)
                    .unwrap_or(crate::target::CompareFunc::Less),
                range_near: self.depth_range[0],
                range_far: self.depth_range[1],
            },
            stencil: StencilState {
                enabled: self.is_enabled(constants::STENCIL_TEST),
                ..self.stencil_state
            },
            blend: BlendState {
                enabled: self.is_enabled(constants::BLEND),
                ..self.blend_state
            },
            color_mask: self.color_mask,
            polygon_offset_enabled: self.is_enabled(constants::POLYGON_OFFSET_FILL),
            polygon_offset_factor: self.polygon_offset_factor,
            polygon_offset_units: self.polygon_offset_units,
            line_width: self.line_width,
            draw_buffers,
            force_opaque_alpha: self.bound_draw_fbo == 0 && !self.alpha,
        }
    }

    /// Refreshes the context's draw-state scratch so a draw never keeps `DrawState` on stack.
    #[inline(never)]
    pub(super) fn refresh_draw_state(&mut self) {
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
            enabled: caps & CAP_BLEND != 0,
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
                state.draw_buffers[0] = Some(0);
            }
        }
        state.force_opaque_alpha = force_opaque_alpha;
    }
}
