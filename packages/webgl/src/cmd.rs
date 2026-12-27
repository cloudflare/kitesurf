// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flat binary command-buffer decoder for zero-JSON JS<->Wasm WebGL batching.
//! Every command is one `CmdOp` byte plus little-endian scalars and
//! length-prefixed slices. Truncated or malformed input returns `Err(String)`
//! naming the byte offset and opcode; the decoder never panics on input.

use crate::gl::GlContext;
use crate::shader::ir::MAX_MRT_OUTPUTS;
use std::cell::RefCell;

/// Wire-format opcode for one command; values are stable.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdOp {
    Enable = 1,
    Disable = 2,
    Viewport = 3,
    Scissor = 4,
    ColorMask = 5,
    DepthMask = 6,
    DepthFunc = 7,
    DepthRange = 8,
    ClearColor = 9,
    ClearDepth = 10,
    ClearStencil = 11,
    Clear = 12,
    BlendFunc = 13,
    BlendFuncSeparate = 14,
    BlendEquation = 15,
    BlendEquationSeparate = 16,
    BlendColor = 17,
    StencilFunc = 18,
    StencilFuncSeparate = 19,
    StencilOp = 20,
    StencilOpSeparate = 21,
    StencilMask = 22,
    StencilMaskSeparate = 23,
    CullFace = 24,
    FrontFace = 25,
    PolygonOffset = 26,
    LineWidth = 27,
    BindBuffer = 28,
    BufferData = 29,
    BufferDataZeroed = 30,
    BufferSubData = 31,
    BindBufferBase = 32,
    BindBufferRange = 33,
    BindVertexArray = 34,
    EnableVertexAttribArray = 35,
    DisableVertexAttribArray = 36,
    VertexAttribPointer = 37,
    VertexAttribIPointer = 38,
    VertexAttribDivisor = 39,
    VertexAttrib4f = 40,
    UseProgram = 41,
    UniformBlockBinding = 42,
    Uniform1fv = 43,
    Uniform2fv = 44,
    Uniform3fv = 45,
    Uniform4fv = 46,
    Uniform1iv = 47,
    Uniform2iv = 48,
    Uniform3iv = 49,
    Uniform4iv = 50,
    UniformMatrix2fv = 51,
    UniformMatrix3fv = 52,
    UniformMatrix4fv = 53,
    ActiveTexture = 54,
    BindTexture = 55,
    TexParameteri = 56,
    PixelStorei = 57,
    TexImage2D = 58,
    TexSubImage2D = 59,
    TexStorage2D = 60,
    GenerateMipmap = 61,
    BindSampler = 62,
    SamplerParameteri = 63,
    BindFramebuffer = 64,
    FramebufferTexture2D = 65,
    FramebufferRenderbuffer = 66,
    DrawBuffers = 67,
    ReadBuffer = 68,
    BindRenderbuffer = 69,
    RenderbufferStorage = 70,
    BlitFramebuffer = 71,
    DrawArrays = 72,
    DrawElements = 73,
    DrawArraysInstanced = 74,
    DrawElementsInstanced = 75,
    CopyBufferSubData = 76,
    ClearBufferfv = 77,
    CopyTexSubImage2D = 78,
    TexImage3D = 79,
    TexSubImage3D = 80,
    TexStorage3D = 81,
    FramebufferTextureLayer = 82,
    RenderbufferStorageMultisample = 83,
    InvalidateFramebuffer = 84,
    BindTransformFeedback = 85,
    BeginTransformFeedback = 86,
    EndTransformFeedback = 87,
    PauseTransformFeedback = 88,
    ResumeTransformFeedback = 89,
    SampleCoverage = 90,
    CompressedTexImage2D = 91,
    CompressedTexSubImage2D = 92,
    CompressedTexImage3D = 93,
    CompressedTexSubImage3D = 94,
}

impl CmdOp {
    /// Decodes an opcode byte, returning `None` for unknown values.
    pub fn from_u8(byte: u8) -> Option<Self> {
        Some(match byte {
            1 => Self::Enable,
            2 => Self::Disable,
            3 => Self::Viewport,
            4 => Self::Scissor,
            5 => Self::ColorMask,
            6 => Self::DepthMask,
            7 => Self::DepthFunc,
            8 => Self::DepthRange,
            9 => Self::ClearColor,
            10 => Self::ClearDepth,
            11 => Self::ClearStencil,
            12 => Self::Clear,
            13 => Self::BlendFunc,
            14 => Self::BlendFuncSeparate,
            15 => Self::BlendEquation,
            16 => Self::BlendEquationSeparate,
            17 => Self::BlendColor,
            18 => Self::StencilFunc,
            19 => Self::StencilFuncSeparate,
            20 => Self::StencilOp,
            21 => Self::StencilOpSeparate,
            22 => Self::StencilMask,
            23 => Self::StencilMaskSeparate,
            24 => Self::CullFace,
            25 => Self::FrontFace,
            26 => Self::PolygonOffset,
            27 => Self::LineWidth,
            28 => Self::BindBuffer,
            29 => Self::BufferData,
            30 => Self::BufferDataZeroed,
            31 => Self::BufferSubData,
            32 => Self::BindBufferBase,
            33 => Self::BindBufferRange,
            34 => Self::BindVertexArray,
            35 => Self::EnableVertexAttribArray,
            36 => Self::DisableVertexAttribArray,
            37 => Self::VertexAttribPointer,
            38 => Self::VertexAttribIPointer,
            39 => Self::VertexAttribDivisor,
            40 => Self::VertexAttrib4f,
            41 => Self::UseProgram,
            42 => Self::UniformBlockBinding,
            43 => Self::Uniform1fv,
            44 => Self::Uniform2fv,
            45 => Self::Uniform3fv,
            46 => Self::Uniform4fv,
            47 => Self::Uniform1iv,
            48 => Self::Uniform2iv,
            49 => Self::Uniform3iv,
            50 => Self::Uniform4iv,
            51 => Self::UniformMatrix2fv,
            52 => Self::UniformMatrix3fv,
            53 => Self::UniformMatrix4fv,
            54 => Self::ActiveTexture,
            55 => Self::BindTexture,
            56 => Self::TexParameteri,
            57 => Self::PixelStorei,
            58 => Self::TexImage2D,
            59 => Self::TexSubImage2D,
            60 => Self::TexStorage2D,
            61 => Self::GenerateMipmap,
            62 => Self::BindSampler,
            63 => Self::SamplerParameteri,
            64 => Self::BindFramebuffer,
            65 => Self::FramebufferTexture2D,
            66 => Self::FramebufferRenderbuffer,
            67 => Self::DrawBuffers,
            68 => Self::ReadBuffer,
            69 => Self::BindRenderbuffer,
            70 => Self::RenderbufferStorage,
            71 => Self::BlitFramebuffer,
            72 => Self::DrawArrays,
            73 => Self::DrawElements,
            74 => Self::DrawArraysInstanced,
            75 => Self::DrawElementsInstanced,
            76 => Self::CopyBufferSubData,
            77 => Self::ClearBufferfv,
            78 => Self::CopyTexSubImage2D,
            79 => Self::TexImage3D,
            80 => Self::TexSubImage3D,
            81 => Self::TexStorage3D,
            82 => Self::FramebufferTextureLayer,
            83 => Self::RenderbufferStorageMultisample,
            84 => Self::InvalidateFramebuffer,
            85 => Self::BindTransformFeedback,
            86 => Self::BeginTransformFeedback,
            87 => Self::EndTransformFeedback,
            88 => Self::PauseTransformFeedback,
            89 => Self::ResumeTransformFeedback,
            90 => Self::SampleCoverage,
            91 => Self::CompressedTexImage2D,
            92 => Self::CompressedTexSubImage2D,
            93 => Self::CompressedTexImage3D,
            94 => Self::CompressedTexSubImage3D,
            _ => return None,
        })
    }
}

/// Append-only encoder for one binary command buffer.
#[derive(Clone, Debug, Default)]
pub struct CmdWriter {
    bytes: Vec<u8>,
}

impl CmdWriter {
    /// Creates an empty command buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the encoded bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Drops every encoded command while keeping the allocation.
    pub fn clear(&mut self) {
        self.bytes.clear();
    }

    fn push_op(&mut self, op: CmdOp) {
        self.bytes.push(op as u8);
    }

    fn push_u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn push_u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn push_i32(&mut self, value: i32) {
        self.push_u32(value as u32);
    }

    fn push_f32(&mut self, value: f32) {
        self.push_u32(value.to_bits());
    }

    fn push_len(&mut self, len: usize) {
        // The encoder is internal; a >4 GiB blob saturates rather than aborting the batch.
        self.push_u32(u32::try_from(len).unwrap_or(u32::MAX));
    }

    fn push_blob(&mut self, data: &[u8]) {
        self.push_len(data.len());
        self.bytes.extend_from_slice(data);
    }

    fn push_f32s(&mut self, data: &[f32]) {
        self.push_len(data.len());
        for value in data {
            self.push_f32(*value);
        }
    }

    fn push_i32s(&mut self, data: &[i32]) {
        self.push_len(data.len());
        for value in data {
            self.push_i32(*value);
        }
    }

    fn push_u32s(&mut self, data: &[u32]) {
        self.push_len(data.len());
        for value in data {
            self.push_u32(*value);
        }
    }

    /// Encodes `glEnable(cap)`.
    pub fn enable(&mut self, cap: u32) {
        self.push_op(CmdOp::Enable);
        self.push_u32(cap);
    }

    /// Encodes `glDisable(cap)`.
    pub fn disable(&mut self, cap: u32) {
        self.push_op(CmdOp::Disable);
        self.push_u32(cap);
    }

    /// Encodes `glViewport(x, y, width, height)`.
    pub fn viewport(&mut self, x: i32, y: i32, width: i32, height: i32) {
        self.push_op(CmdOp::Viewport);
        self.push_i32(x);
        self.push_i32(y);
        self.push_i32(width);
        self.push_i32(height);
    }

    /// Encodes `glScissor(x, y, width, height)`.
    pub fn scissor(&mut self, x: i32, y: i32, width: i32, height: i32) {
        self.push_op(CmdOp::Scissor);
        self.push_i32(x);
        self.push_i32(y);
        self.push_i32(width);
        self.push_i32(height);
    }

    /// Encodes `glColorMask`, packing the four flags into one byte.
    pub fn color_mask(&mut self, red: bool, green: bool, blue: bool, alpha: bool) {
        self.push_op(CmdOp::ColorMask);
        let mask = u8::from(red) | (u8::from(green) << 1);
        let mask = mask | (u8::from(blue) << 2) | (u8::from(alpha) << 3);
        self.push_u8(mask);
    }

    /// Encodes `glDepthMask(flag)`.
    pub fn depth_mask(&mut self, flag: bool) {
        self.push_op(CmdOp::DepthMask);
        self.push_u8(u8::from(flag));
    }

    /// Encodes `glDepthFunc(func)`.
    pub fn depth_func(&mut self, func: u32) {
        self.push_op(CmdOp::DepthFunc);
        self.push_u32(func);
    }

    /// Encodes `glDepthRange(near, far)`.
    pub fn depth_range(&mut self, near: f32, far: f32) {
        self.push_op(CmdOp::DepthRange);
        self.push_f32(near);
        self.push_f32(far);
    }

    /// Encodes `glClearColor(r, g, b, a)`.
    pub fn clear_color(&mut self, red: f32, green: f32, blue: f32, alpha: f32) {
        self.push_op(CmdOp::ClearColor);
        self.push_f32(red);
        self.push_f32(green);
        self.push_f32(blue);
        self.push_f32(alpha);
    }

    /// Encodes `glClearDepth(depth)`.
    pub fn clear_depth(&mut self, depth: f32) {
        self.push_op(CmdOp::ClearDepth);
        self.push_f32(depth);
    }

    /// Encodes `glClearStencil(value)`.
    pub fn clear_stencil(&mut self, value: i32) {
        self.push_op(CmdOp::ClearStencil);
        self.push_i32(value);
    }

    /// Encodes `glClear(mask)`; named `clear_bits` because `clear` resets the buffer.
    pub fn clear_bits(&mut self, mask: u32) {
        self.push_op(CmdOp::Clear);
        self.push_u32(mask);
    }

    /// Encodes `glBlendFunc(sfactor, dfactor)`.
    pub fn blend_func(&mut self, sfactor: u32, dfactor: u32) {
        self.push_op(CmdOp::BlendFunc);
        self.push_u32(sfactor);
        self.push_u32(dfactor);
    }

    /// Encodes `glBlendFuncSeparate`.
    pub fn blend_func_separate(
        &mut self,
        src_rgb: u32,
        dst_rgb: u32,
        src_alpha: u32,
        dst_alpha: u32,
    ) {
        self.push_op(CmdOp::BlendFuncSeparate);
        self.push_u32(src_rgb);
        self.push_u32(dst_rgb);
        self.push_u32(src_alpha);
        self.push_u32(dst_alpha);
    }

    /// Encodes `glBlendEquation(mode)`.
    pub fn blend_equation(&mut self, mode: u32) {
        self.push_op(CmdOp::BlendEquation);
        self.push_u32(mode);
    }

    /// Encodes `glBlendEquationSeparate(rgb, alpha)`.
    pub fn blend_equation_separate(&mut self, rgb: u32, alpha: u32) {
        self.push_op(CmdOp::BlendEquationSeparate);
        self.push_u32(rgb);
        self.push_u32(alpha);
    }

    /// Encodes `glBlendColor(r, g, b, a)`.
    pub fn blend_color(&mut self, red: f32, green: f32, blue: f32, alpha: f32) {
        self.push_op(CmdOp::BlendColor);
        self.push_f32(red);
        self.push_f32(green);
        self.push_f32(blue);
        self.push_f32(alpha);
    }

    /// Encodes `glStencilFunc(func, ref_value, mask)`.
    pub fn stencil_func(&mut self, func: u32, ref_value: i32, mask: u32) {
        self.push_op(CmdOp::StencilFunc);
        self.push_u32(func);
        self.push_i32(ref_value);
        self.push_u32(mask);
    }

    /// Encodes `glStencilFuncSeparate`.
    pub fn stencil_func_separate(&mut self, face: u32, func: u32, ref_value: i32, mask: u32) {
        self.push_op(CmdOp::StencilFuncSeparate);
        self.push_u32(face);
        self.push_u32(func);
        self.push_i32(ref_value);
        self.push_u32(mask);
    }

    /// Encodes `glStencilOp(fail, zfail, zpass)`.
    pub fn stencil_op(&mut self, fail: u32, zfail: u32, zpass: u32) {
        self.push_op(CmdOp::StencilOp);
        self.push_u32(fail);
        self.push_u32(zfail);
        self.push_u32(zpass);
    }

    /// Encodes `glStencilOpSeparate`.
    pub fn stencil_op_separate(&mut self, face: u32, fail: u32, zfail: u32, zpass: u32) {
        self.push_op(CmdOp::StencilOpSeparate);
        self.push_u32(face);
        self.push_u32(fail);
        self.push_u32(zfail);
        self.push_u32(zpass);
    }

    /// Encodes `glStencilMask(mask)`.
    pub fn stencil_mask(&mut self, mask: u32) {
        self.push_op(CmdOp::StencilMask);
        self.push_u32(mask);
    }

    /// Encodes `glStencilMaskSeparate(face, mask)`.
    pub fn stencil_mask_separate(&mut self, face: u32, mask: u32) {
        self.push_op(CmdOp::StencilMaskSeparate);
        self.push_u32(face);
        self.push_u32(mask);
    }

    /// Encodes `glCullFace(mode)`.
    pub fn cull_face(&mut self, mode: u32) {
        self.push_op(CmdOp::CullFace);
        self.push_u32(mode);
    }

    /// Encodes `glFrontFace(mode)`.
    pub fn front_face(&mut self, mode: u32) {
        self.push_op(CmdOp::FrontFace);
        self.push_u32(mode);
    }

    /// Encodes `glPolygonOffset(factor, units)`.
    pub fn polygon_offset(&mut self, factor: f32, units: f32) {
        self.push_op(CmdOp::PolygonOffset);
        self.push_f32(factor);
        self.push_f32(units);
    }

    /// Encodes `glLineWidth(width)`.
    pub fn line_width(&mut self, width: f32) {
        self.push_op(CmdOp::LineWidth);
        self.push_f32(width);
    }

    /// Encodes `glBindBuffer(target, id)`.
    pub fn bind_buffer(&mut self, target: u32, id: u32) {
        self.push_op(CmdOp::BindBuffer);
        self.push_u32(target);
        self.push_u32(id);
    }

    /// Encodes `glBufferData(target, data)`.
    pub fn buffer_data(&mut self, target: u32, data: &[u8]) {
        self.push_op(CmdOp::BufferData);
        self.push_u32(target);
        self.push_blob(data);
    }

    /// Encodes `glBufferData(target, size, null)`, zero-filled on the context side.
    pub fn buffer_data_zeroed(&mut self, target: u32, size: u32) {
        self.push_op(CmdOp::BufferDataZeroed);
        self.push_u32(target);
        self.push_u32(size);
    }

    /// Encodes `glBufferSubData(target, offset, data)`.
    pub fn buffer_sub_data(&mut self, target: u32, offset: u32, data: &[u8]) {
        self.push_op(CmdOp::BufferSubData);
        self.push_u32(target);
        self.push_u32(offset);
        self.push_blob(data);
    }

    /// Encodes `glBindBufferBase(target, index, id)`.
    pub fn bind_buffer_base(&mut self, target: u32, index: u32, id: u32) {
        self.push_op(CmdOp::BindBufferBase);
        self.push_u32(target);
        self.push_u32(index);
        self.push_u32(id);
    }

    /// Encodes `glBindBufferRange(target, index, id, offset, size)`.
    pub fn bind_buffer_range(&mut self, target: u32, index: u32, id: u32, offset: u32, size: u32) {
        self.push_op(CmdOp::BindBufferRange);
        self.push_u32(target);
        self.push_u32(index);
        self.push_u32(id);
        self.push_u32(offset);
        self.push_u32(size);
    }

    /// Encodes `glBindVertexArray(id)`.
    pub fn bind_vertex_array(&mut self, id: u32) {
        self.push_op(CmdOp::BindVertexArray);
        self.push_u32(id);
    }

    /// Encodes `glEnableVertexAttribArray(location)`.
    pub fn enable_vertex_attrib_array(&mut self, location: u32) {
        self.push_op(CmdOp::EnableVertexAttribArray);
        self.push_u32(location);
    }

    /// Encodes `glDisableVertexAttribArray(location)`.
    pub fn disable_vertex_attrib_array(&mut self, location: u32) {
        self.push_op(CmdOp::DisableVertexAttribArray);
        self.push_u32(location);
    }

    /// Encodes `glVertexAttribPointer`.
    pub fn vertex_attrib_pointer(
        &mut self,
        location: u32,
        size: i32,
        ty: u32,
        normalized: bool,
        stride: i32,
        offset: u32,
    ) {
        self.push_op(CmdOp::VertexAttribPointer);
        self.push_u32(location);
        self.push_i32(size);
        self.push_u32(ty);
        self.push_u8(u8::from(normalized));
        self.push_i32(stride);
        self.push_u32(offset);
    }

    /// Encodes `glVertexAttribIPointer`.
    pub fn vertex_attrib_i_pointer(
        &mut self,
        location: u32,
        size: i32,
        ty: u32,
        stride: i32,
        offset: u32,
    ) {
        self.push_op(CmdOp::VertexAttribIPointer);
        self.push_u32(location);
        self.push_i32(size);
        self.push_u32(ty);
        self.push_i32(stride);
        self.push_u32(offset);
    }

    /// Encodes `glVertexAttribDivisor(location, divisor)`.
    pub fn vertex_attrib_divisor(&mut self, location: u32, divisor: u32) {
        self.push_op(CmdOp::VertexAttribDivisor);
        self.push_u32(location);
        self.push_u32(divisor);
    }

    /// Encodes `glVertexAttrib4f(location, x, y, z, w)`.
    pub fn vertex_attrib_4f(&mut self, location: u32, x: f32, y: f32, z: f32, w: f32) {
        self.push_op(CmdOp::VertexAttrib4f);
        self.push_u32(location);
        self.push_f32(x);
        self.push_f32(y);
        self.push_f32(z);
        self.push_f32(w);
    }

    /// Encodes `glUseProgram(program)`.
    pub fn use_program(&mut self, program: u32) {
        self.push_op(CmdOp::UseProgram);
        self.push_u32(program);
    }

    /// Encodes `glUniformBlockBinding(program, block, binding)`.
    pub fn uniform_block_binding(&mut self, program: u32, block: u32, binding: u32) {
        self.push_op(CmdOp::UniformBlockBinding);
        self.push_u32(program);
        self.push_u32(block);
        self.push_u32(binding);
    }

    /// Encodes `glUniform1fv(location, values)`.
    pub fn uniform1fv(&mut self, location: i32, values: &[f32]) {
        self.push_op(CmdOp::Uniform1fv);
        self.push_i32(location);
        self.push_f32s(values);
    }

    /// Encodes `glUniform2fv(location, values)`.
    pub fn uniform2fv(&mut self, location: i32, values: &[f32]) {
        self.push_op(CmdOp::Uniform2fv);
        self.push_i32(location);
        self.push_f32s(values);
    }

    /// Encodes `glUniform3fv(location, values)`.
    pub fn uniform3fv(&mut self, location: i32, values: &[f32]) {
        self.push_op(CmdOp::Uniform3fv);
        self.push_i32(location);
        self.push_f32s(values);
    }

    /// Encodes `glUniform4fv(location, values)`.
    pub fn uniform4fv(&mut self, location: i32, values: &[f32]) {
        self.push_op(CmdOp::Uniform4fv);
        self.push_i32(location);
        self.push_f32s(values);
    }

    /// Encodes `glUniform1iv(location, values)`.
    pub fn uniform1iv(&mut self, location: i32, values: &[i32]) {
        self.push_op(CmdOp::Uniform1iv);
        self.push_i32(location);
        self.push_i32s(values);
    }

    /// Encodes `glUniform2iv(location, values)`.
    pub fn uniform2iv(&mut self, location: i32, values: &[i32]) {
        self.push_op(CmdOp::Uniform2iv);
        self.push_i32(location);
        self.push_i32s(values);
    }

    /// Encodes `glUniform3iv(location, values)`.
    pub fn uniform3iv(&mut self, location: i32, values: &[i32]) {
        self.push_op(CmdOp::Uniform3iv);
        self.push_i32(location);
        self.push_i32s(values);
    }

    /// Encodes `glUniform4iv(location, values)`.
    pub fn uniform4iv(&mut self, location: i32, values: &[i32]) {
        self.push_op(CmdOp::Uniform4iv);
        self.push_i32(location);
        self.push_i32s(values);
    }

    /// Encodes `glUniformMatrix2fv(location, transpose, values)`.
    pub fn uniform_matrix2fv(&mut self, location: i32, transpose: bool, values: &[f32]) {
        self.push_op(CmdOp::UniformMatrix2fv);
        self.push_i32(location);
        self.push_u8(u8::from(transpose));
        self.push_f32s(values);
    }

    /// Encodes `glUniformMatrix3fv(location, transpose, values)`.
    pub fn uniform_matrix3fv(&mut self, location: i32, transpose: bool, values: &[f32]) {
        self.push_op(CmdOp::UniformMatrix3fv);
        self.push_i32(location);
        self.push_u8(u8::from(transpose));
        self.push_f32s(values);
    }

    /// Encodes `glUniformMatrix4fv(location, transpose, values)`.
    pub fn uniform_matrix4fv(&mut self, location: i32, transpose: bool, values: &[f32]) {
        self.push_op(CmdOp::UniformMatrix4fv);
        self.push_i32(location);
        self.push_u8(u8::from(transpose));
        self.push_f32s(values);
    }

    /// Encodes `glActiveTexture(unit)`.
    pub fn active_texture(&mut self, unit: u32) {
        self.push_op(CmdOp::ActiveTexture);
        self.push_u32(unit);
    }

    /// Encodes `glBindTexture(target, id)`.
    pub fn bind_texture(&mut self, target: u32, id: u32) {
        self.push_op(CmdOp::BindTexture);
        self.push_u32(target);
        self.push_u32(id);
    }

    /// Encodes `glTexParameteri(target, pname, param)`.
    pub fn tex_parameteri(&mut self, target: u32, pname: u32, param: i32) {
        self.push_op(CmdOp::TexParameteri);
        self.push_u32(target);
        self.push_u32(pname);
        self.push_i32(param);
    }

    /// Encodes `glPixelStorei(pname, param)`.
    pub fn pixel_storei(&mut self, pname: u32, param: i32) {
        self.push_op(CmdOp::PixelStorei);
        self.push_u32(pname);
        self.push_i32(param);
    }

    /// Encodes `glTexImage2D`; `None` data matches a `null` pixel pointer.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_2d(
        &mut self,
        target: u32,
        level: i32,
        internal_format: u32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
    ) {
        self.push_op(CmdOp::TexImage2D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
        self.push_u32(format);
        self.push_u32(ty);
        match data {
            Some(data) => {
                self.push_u8(1);
                self.push_blob(data);
            }
            None => self.push_u8(0),
        }
    }

    /// Encodes `glTexSubImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_2d(
        &mut self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        data: &[u8],
    ) {
        self.push_op(CmdOp::TexSubImage2D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_i32(x);
        self.push_i32(y);
        self.push_i32(width);
        self.push_i32(height);
        self.push_u32(format);
        self.push_u32(ty);
        self.push_blob(data);
    }

    /// Encodes `glTexStorage2D`.
    pub fn tex_storage_2d(
        &mut self,
        target: u32,
        levels: i32,
        internal_format: u32,
        width: i32,
        height: i32,
    ) {
        self.push_op(CmdOp::TexStorage2D);
        self.push_u32(target);
        self.push_i32(levels);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
    }

    /// Encodes `glGenerateMipmap(target)`.
    pub fn generate_mipmap(&mut self, target: u32) {
        self.push_op(CmdOp::GenerateMipmap);
        self.push_u32(target);
    }

    /// Encodes `glBindSampler(unit, id)`.
    pub fn bind_sampler(&mut self, unit: u32, id: u32) {
        self.push_op(CmdOp::BindSampler);
        self.push_u32(unit);
        self.push_u32(id);
    }

    /// Encodes `glSamplerParameteri(sampler, pname, param)`.
    pub fn sampler_parameteri(&mut self, sampler: u32, pname: u32, param: i32) {
        self.push_op(CmdOp::SamplerParameteri);
        self.push_u32(sampler);
        self.push_u32(pname);
        self.push_i32(param);
    }

    /// Encodes `glBindFramebuffer(target, id)`.
    pub fn bind_framebuffer(&mut self, target: u32, id: u32) {
        self.push_op(CmdOp::BindFramebuffer);
        self.push_u32(target);
        self.push_u32(id);
    }

    /// Encodes `glFramebufferTexture2D`.
    pub fn framebuffer_texture_2d(
        &mut self,
        target: u32,
        attachment: u32,
        textarget: u32,
        texture: u32,
        level: i32,
    ) {
        self.push_op(CmdOp::FramebufferTexture2D);
        self.push_u32(target);
        self.push_u32(attachment);
        self.push_u32(textarget);
        self.push_u32(texture);
        self.push_i32(level);
    }

    /// Encodes `glFramebufferRenderbuffer`.
    pub fn framebuffer_renderbuffer(
        &mut self,
        target: u32,
        attachment: u32,
        renderbuffer_target: u32,
        renderbuffer: u32,
    ) {
        self.push_op(CmdOp::FramebufferRenderbuffer);
        self.push_u32(target);
        self.push_u32(attachment);
        self.push_u32(renderbuffer_target);
        self.push_u32(renderbuffer);
    }

    /// Encodes `glDrawBuffers(buffers)`.
    pub fn draw_buffers(&mut self, buffers: &[u32]) {
        self.push_op(CmdOp::DrawBuffers);
        self.push_u32s(buffers);
    }

    /// Encodes `glReadBuffer(src)`.
    pub fn read_buffer(&mut self, src: u32) {
        self.push_op(CmdOp::ReadBuffer);
        self.push_u32(src);
    }

    /// Encodes `glBindRenderbuffer(target, id)`.
    pub fn bind_renderbuffer(&mut self, target: u32, id: u32) {
        self.push_op(CmdOp::BindRenderbuffer);
        self.push_u32(target);
        self.push_u32(id);
    }

    /// Encodes `glRenderbufferStorage(target, internal_format, width, height)`.
    pub fn renderbuffer_storage(
        &mut self,
        target: u32,
        internal_format: u32,
        width: i32,
        height: i32,
    ) {
        self.push_op(CmdOp::RenderbufferStorage);
        self.push_u32(target);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
    }

    /// Encodes `glBlitFramebuffer`.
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
        self.push_op(CmdOp::BlitFramebuffer);
        for value in [
            src_x0, src_y0, src_x1, src_y1, dst_x0, dst_y0, dst_x1, dst_y1,
        ] {
            self.push_i32(value);
        }
        self.push_u32(mask);
        self.push_u32(filter);
    }

    /// Encodes `glDrawArrays(mode, first, count)`.
    pub fn draw_arrays(&mut self, mode: u32, first: i32, count: i32) {
        self.push_op(CmdOp::DrawArrays);
        self.push_u32(mode);
        self.push_i32(first);
        self.push_i32(count);
    }

    /// Encodes `glDrawElements(mode, count, type, offset)`.
    pub fn draw_elements(&mut self, mode: u32, count: i32, ty: u32, offset: u32) {
        self.push_op(CmdOp::DrawElements);
        self.push_u32(mode);
        self.push_i32(count);
        self.push_u32(ty);
        self.push_u32(offset);
    }

    /// Encodes `glDrawArraysInstanced(mode, first, count, instance_count)`.
    pub fn draw_arrays_instanced(
        &mut self,
        mode: u32,
        first: i32,
        count: i32,
        instance_count: i32,
    ) {
        self.push_op(CmdOp::DrawArraysInstanced);
        self.push_u32(mode);
        self.push_i32(first);
        self.push_i32(count);
        self.push_i32(instance_count);
    }

    /// Encodes `glDrawElementsInstanced`.
    pub fn draw_elements_instanced(
        &mut self,
        mode: u32,
        count: i32,
        ty: u32,
        offset: u32,
        instance_count: i32,
    ) {
        self.push_op(CmdOp::DrawElementsInstanced);
        self.push_u32(mode);
        self.push_i32(count);
        self.push_u32(ty);
        self.push_u32(offset);
        self.push_i32(instance_count);
    }

    /// Encodes `glCopyBufferSubData`.
    pub fn copy_buffer_sub_data(
        &mut self,
        read_target: u32,
        write_target: u32,
        read_offset: u32,
        write_offset: u32,
        size: u32,
    ) {
        self.push_op(CmdOp::CopyBufferSubData);
        self.push_u32(read_target);
        self.push_u32(write_target);
        self.push_u32(read_offset);
        self.push_u32(write_offset);
        self.push_u32(size);
    }

    /// Encodes `glClearBufferfv`.
    pub fn clear_bufferfv(&mut self, buffer: u32, drawbuffer: u32, values: &[f32]) {
        self.push_op(CmdOp::ClearBufferfv);
        self.push_u32(buffer);
        self.push_u32(drawbuffer);
        self.push_f32s(values);
    }

    /// Encodes `glCopyTexSubImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_sub_image_2d(
        &mut self,
        target: u32,
        level: i32,
        xoffset: i32,
        yoffset: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        self.push_op(CmdOp::CopyTexSubImage2D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_i32(xoffset);
        self.push_i32(yoffset);
        self.push_i32(x);
        self.push_i32(y);
        self.push_i32(width);
        self.push_i32(height);
    }

    /// Encodes `glTexImage3D`; `None` data matches a `null` pixel pointer.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_3d(
        &mut self,
        target: u32,
        level: i32,
        internal_format: u32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
    ) {
        self.push_op(CmdOp::TexImage3D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
        self.push_i32(depth);
        self.push_u32(format);
        self.push_u32(ty);
        match data {
            Some(data) => {
                self.push_u8(1);
                self.push_blob(data);
            }
            None => self.push_u8(0),
        }
    }

    /// Encodes `glTexSubImage3D`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_3d(
        &mut self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        data: &[u8],
    ) {
        self.push_op(CmdOp::TexSubImage3D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_i32(x);
        self.push_i32(y);
        self.push_i32(z);
        self.push_i32(width);
        self.push_i32(height);
        self.push_i32(depth);
        self.push_u32(format);
        self.push_u32(ty);
        self.push_blob(data);
    }

    /// Encodes `glTexStorage3D`.
    pub fn tex_storage_3d(
        &mut self,
        target: u32,
        levels: i32,
        internal_format: u32,
        width: i32,
        height: i32,
        depth: i32,
    ) {
        self.push_op(CmdOp::TexStorage3D);
        self.push_u32(target);
        self.push_i32(levels);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
        self.push_i32(depth);
    }

    fn push_compressed_blob(&mut self, data: &[u8]) {
        self.push_u8(0);
        self.push_blob(data);
    }

    fn push_compressed_pbo(&mut self, image_size: i32, offset: u32) {
        self.push_u8(1);
        self.push_i32(image_size);
        self.push_u32(offset);
    }

    /// Encodes `glCompressedTexImage2D` with inline block bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_image_2d(
        &mut self,
        target: u32,
        level: i32,
        internal_format: u32,
        width: i32,
        height: i32,
        border: i32,
        data: &[u8],
    ) {
        self.push_op(CmdOp::CompressedTexImage2D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
        self.push_i32(border);
        self.push_compressed_blob(data);
    }

    /// Encodes the WebGL 2 PBO overload of `glCompressedTexImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_image_2d_pbo(
        &mut self,
        target: u32,
        level: i32,
        internal_format: u32,
        width: i32,
        height: i32,
        border: i32,
        image_size: i32,
        offset: u32,
    ) {
        self.push_op(CmdOp::CompressedTexImage2D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
        self.push_i32(border);
        self.push_compressed_pbo(image_size, offset);
    }

    /// Encodes `glCompressedTexSubImage2D` with inline block bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_sub_image_2d(
        &mut self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        data: &[u8],
    ) {
        self.push_op(CmdOp::CompressedTexSubImage2D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_i32(x);
        self.push_i32(y);
        self.push_i32(width);
        self.push_i32(height);
        self.push_u32(format);
        self.push_compressed_blob(data);
    }

    /// Encodes the WebGL 2 PBO overload of `glCompressedTexSubImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_sub_image_2d_pbo(
        &mut self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        image_size: i32,
        offset: u32,
    ) {
        self.push_op(CmdOp::CompressedTexSubImage2D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_i32(x);
        self.push_i32(y);
        self.push_i32(width);
        self.push_i32(height);
        self.push_u32(format);
        self.push_compressed_pbo(image_size, offset);
    }

    /// Encodes `glCompressedTexImage3D` with inline block bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_image_3d(
        &mut self,
        target: u32,
        level: i32,
        internal_format: u32,
        width: i32,
        height: i32,
        depth: i32,
        border: i32,
        data: &[u8],
    ) {
        self.push_op(CmdOp::CompressedTexImage3D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
        self.push_i32(depth);
        self.push_i32(border);
        self.push_compressed_blob(data);
    }

    /// Encodes the WebGL 2 PBO overload of `glCompressedTexImage3D`.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_image_3d_pbo(
        &mut self,
        target: u32,
        level: i32,
        internal_format: u32,
        width: i32,
        height: i32,
        depth: i32,
        border: i32,
        image_size: i32,
        offset: u32,
    ) {
        self.push_op(CmdOp::CompressedTexImage3D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
        self.push_i32(depth);
        self.push_i32(border);
        self.push_compressed_pbo(image_size, offset);
    }

    /// Encodes `glCompressedTexSubImage3D` with inline block bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_sub_image_3d(
        &mut self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        data: &[u8],
    ) {
        self.push_op(CmdOp::CompressedTexSubImage3D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_i32(x);
        self.push_i32(y);
        self.push_i32(z);
        self.push_i32(width);
        self.push_i32(height);
        self.push_i32(depth);
        self.push_u32(format);
        self.push_compressed_blob(data);
    }

    /// Encodes the WebGL 2 PBO overload of `glCompressedTexSubImage3D`.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_sub_image_3d_pbo(
        &mut self,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        image_size: i32,
        offset: u32,
    ) {
        self.push_op(CmdOp::CompressedTexSubImage3D);
        self.push_u32(target);
        self.push_i32(level);
        self.push_i32(x);
        self.push_i32(y);
        self.push_i32(z);
        self.push_i32(width);
        self.push_i32(height);
        self.push_i32(depth);
        self.push_u32(format);
        self.push_compressed_pbo(image_size, offset);
    }

    /// Encodes `glFramebufferTextureLayer`.
    pub fn framebuffer_texture_layer(
        &mut self,
        target: u32,
        attachment: u32,
        texture: u32,
        level: i32,
        layer: i32,
    ) {
        self.push_op(CmdOp::FramebufferTextureLayer);
        self.push_u32(target);
        self.push_u32(attachment);
        self.push_u32(texture);
        self.push_i32(level);
        self.push_i32(layer);
    }

    /// Encodes `glRenderbufferStorageMultisample`.
    pub fn renderbuffer_storage_multisample(
        &mut self,
        target: u32,
        samples: i32,
        internal_format: u32,
        width: i32,
        height: i32,
    ) {
        self.push_op(CmdOp::RenderbufferStorageMultisample);
        self.push_u32(target);
        self.push_i32(samples);
        self.push_u32(internal_format);
        self.push_i32(width);
        self.push_i32(height);
    }

    /// Encodes `glInvalidateFramebuffer(target, attachments)`.
    pub fn invalidate_framebuffer(&mut self, target: u32, attachments: &[u32]) {
        self.push_op(CmdOp::InvalidateFramebuffer);
        self.push_u32(target);
        self.push_u32s(attachments);
    }

    /// Encodes `glBindTransformFeedback(target, id)`.
    pub fn bind_transform_feedback(&mut self, target: u32, id: u32) {
        self.push_op(CmdOp::BindTransformFeedback);
        self.push_u32(target);
        self.push_u32(id);
    }

    /// Encodes `glBeginTransformFeedback(primitiveMode)`.
    pub fn begin_transform_feedback(&mut self, primitive_mode: u32) {
        self.push_op(CmdOp::BeginTransformFeedback);
        self.push_u32(primitive_mode);
    }

    /// Encodes `glEndTransformFeedback()`.
    pub fn end_transform_feedback(&mut self) {
        self.push_op(CmdOp::EndTransformFeedback);
    }

    /// Encodes `glPauseTransformFeedback()`.
    pub fn pause_transform_feedback(&mut self) {
        self.push_op(CmdOp::PauseTransformFeedback);
    }

    /// Encodes `glResumeTransformFeedback()`.
    pub fn resume_transform_feedback(&mut self) {
        self.push_op(CmdOp::ResumeTransformFeedback);
    }

    /// Encodes `glSampleCoverage(value, invert)`.
    pub fn sample_coverage(&mut self, value: f32, invert: bool) {
        self.push_op(CmdOp::SampleCoverage);
        self.push_f32(value);
        self.push_u32(u32::from(invert));
    }
}

/// Bounds-checked little-endian reader over one command buffer.
struct CmdReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

/// Which field a truncated read was decoding; formatted only at the error exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Truncated {
    U8,
    U32,
    Bytes,
    Floats,
    Ints,
}

impl Truncated {
    fn what(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U32 => "u32",
            Self::Bytes => "byte array",
            Self::Floats => "float array",
            Self::Ints => "int array",
        }
    }
}

/// Which boolean flag a malformed byte was decoding; formatted only at the error exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlagKind {
    DepthMask,
    Normalized,
    Transpose,
    TexImageData,
    TexImage3DData,
    CompressedDataMode,
}

impl FlagKind {
    fn what(self) -> &'static str {
        match self {
            Self::DepthMask => "depth mask",
            Self::Normalized => "normalized",
            Self::Transpose => "transpose",
            Self::TexImageData => "tex image data present",
            Self::TexImage3DData => "tex image 3d data present",
            Self::CompressedDataMode => "compressed data mode",
        }
    }
}

/// Zero-allocation decoder failure; the diagnostic string is built once at the public boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodeError {
    Truncated(Truncated),
    ColorMask(u8),
    Flag(FlagKind, u8),
}

impl<'a> CmdReader<'a> {
    #[inline(always)]
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    #[inline(always)]
    fn position(&self) -> usize {
        self.pos
    }

    #[inline(always)]
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    #[inline(always)]
    fn take(&mut self, len: usize, what: Truncated) -> Result<&'a [u8], DecodeError> {
        let Some(end) = self.pos.checked_add(len) else {
            return Err(DecodeError::Truncated(what));
        };
        let Some(slice) = self.bytes.get(self.pos..end) else {
            return Err(DecodeError::Truncated(what));
        };
        self.pos = end;
        Ok(slice)
    }

    #[inline(always)]
    fn u8(&mut self) -> Result<u8, DecodeError> {
        let Some(&value) = self.bytes.get(self.pos) else {
            return Err(DecodeError::Truncated(Truncated::U8));
        };
        self.pos += 1;
        Ok(value)
    }

    #[inline(always)]
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let Some(bytes) = self
            .bytes
            .get(self.pos..self.pos + 4)
            .and_then(|slice| <[u8; 4]>::try_from(slice).ok())
        else {
            return Err(DecodeError::Truncated(Truncated::U32));
        };
        self.pos += 4;
        Ok(u32::from_le_bytes(bytes))
    }

    #[inline(always)]
    fn i32(&mut self) -> Result<i32, DecodeError> {
        self.u32().map(|value| value as i32)
    }

    #[inline(always)]
    fn f32(&mut self) -> Result<f32, DecodeError> {
        self.u32().map(f32::from_bits)
    }

    #[inline(always)]
    fn blob(&mut self) -> Result<&'a [u8], DecodeError> {
        let len = self.u32()? as usize;
        self.take(len, Truncated::Bytes)
    }

    /// Reads a `u32` count and that many `f32`s as one bounds-checked bulk slice.
    fn f32s_into(&mut self, out: &mut Vec<f32>) -> Result<(), DecodeError> {
        let count = self.u32()? as usize;
        let byte_len = match count.checked_mul(4) {
            Some(byte_len) => byte_len,
            None => return Err(DecodeError::Truncated(Truncated::Floats)),
        };
        let raw = self.take(byte_len, Truncated::Floats)?;
        out.clear();
        out.extend(
            raw.as_chunks::<4>()
                .0
                .iter()
                .map(|&bytes| f32::from_le_bytes(bytes)),
        );
        Ok(())
    }

    /// Reads a `u32` count and that many `i32`s as one bounds-checked bulk slice.
    fn i32s_into(&mut self, out: &mut Vec<i32>) -> Result<(), DecodeError> {
        let count = self.u32()? as usize;
        let byte_len = match count.checked_mul(4) {
            Some(byte_len) => byte_len,
            None => return Err(DecodeError::Truncated(Truncated::Ints)),
        };
        let raw = self.take(byte_len, Truncated::Ints)?;
        out.clear();
        out.extend(
            raw.as_chunks::<4>()
                .0
                .iter()
                .map(|&bytes| i32::from_le_bytes(bytes)),
        );
        Ok(())
    }

    /// Reads a `u32` count followed by that many `u32`s, keeping at most `max` values.
    /// The rest are consumed so the stream stays aligned, letting the GL layer reject the
    /// over-limit call with `INVALID_VALUE` instead of aborting the batch.
    #[inline(never)]
    fn u32s_into(&mut self, max: usize, out: &mut Vec<u32>) -> Result<(), DecodeError> {
        let count = self.u32()? as usize;
        let keep = count.min(max);
        let byte_len = match count.checked_mul(4) {
            Some(byte_len) => byte_len,
            None => return Err(DecodeError::Truncated(Truncated::U32)),
        };
        let raw = self.take(byte_len, Truncated::U32)?;
        let chunks = raw.as_chunks::<4>().0;
        let kept = chunks.get(..keep).unwrap_or(&[]);
        out.clear();
        out.extend(kept.iter().map(|&bytes| u32::from_le_bytes(bytes)));
        Ok(())
    }
}

#[inline(always)]
fn decode_bool(value: u8, kind: FlagKind) -> Result<bool, DecodeError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DecodeError::Flag(kind, value)),
    }
}

/// Scratch buffers reused across command batches to avoid per-batch allocation.
struct Scratch {
    floats: Vec<f32>,
    ints: Vec<i32>,
    u32s: Vec<u32>,
}

impl Scratch {
    const fn new() -> Self {
        Self {
            floats: Vec::new(),
            ints: Vec::new(),
            u32s: Vec::new(),
        }
    }
}

thread_local! {
    /// Scratch reused by `execute_commands` to avoid per-batch allocation.
    static SCRATCH: RefCell<Scratch> = const { RefCell::new(Scratch::new()) };
}

/// Element capacity a scratch vector keeps between batches; larger buffers are freed.
const SCRATCH_KEEP_ELEMS: usize = 4096;

/// Frees a scratch buffer a batch grew past `SCRATCH_KEEP_ELEMS`, so one huge
/// upload never pins RAM for the rest of the session.
#[cold]
#[inline(never)]
fn shrink_scratch(scratch: &mut Scratch) {
    shrink_vec(&mut scratch.floats);
    shrink_vec(&mut scratch.ints);
    shrink_vec(&mut scratch.u32s);
}

fn shrink_vec<T>(values: &mut Vec<T>) {
    if values.capacity() > SCRATCH_KEEP_ELEMS {
        *values = Vec::new();
    }
}

/// Builds the diagnostic for a truncated read or malformed field at the cold error exit.
#[cold]
#[inline(never)]
fn format_decode_error(
    reader: &CmdReader<'_>,
    start: usize,
    op: Option<CmdOp>,
    error: DecodeError,
) -> String {
    let detail = match error {
        DecodeError::Truncated(kind) => format!(
            "unexpected end of buffer at byte {} while reading {}",
            reader.position(),
            kind.what()
        ),
        DecodeError::ColorMask(mask) => {
            format!("invalid color mask 0x{mask:02X}, only 4 bits allowed")
        }
        DecodeError::Flag(kind, value) => {
            format!("invalid {} flag {value}, expected 0 or 1", kind.what())
        }
    };
    match op {
        Some(op) => format!("command at byte offset {start} (opcode {op:?}): {detail}"),
        None => format!("byte offset {start}: {detail}"),
    }
}

/// Builds the diagnostic for an unrecognized opcode byte at the cold error exit.
#[cold]
#[inline(never)]
fn format_unknown_opcode(start: usize, byte: u8) -> String {
    format!("unknown opcode 0x{byte:02X} at byte offset {start}")
}

/// Executes every command in `bytes` against `ctx`, returning how many ran.
/// Truncated or malformed input returns an error naming the byte offset and opcode.
#[inline(never)]
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn execute_commands(ctx: &mut GlContext, bytes: &[u8]) -> Result<usize, String> {
    run_with_thread_scratch(ctx, bytes)
}

/// Dispatches to the thread-local scratch, falling back to private vectors when unavailable.
#[inline(never)]
fn run_with_thread_scratch(ctx: &mut GlContext, bytes: &[u8]) -> Result<usize, String> {
    // A thread-local torn down at thread exit, or re-entry below, uses private vectors.
    match SCRATCH.try_with(|scratch| execute_with_scratch(ctx, bytes, scratch)) {
        Ok(result) => result,
        Err(_) => run_commands_private(ctx, bytes),
    }
}

/// Runs one batch against the shared scratch, freeing an oversized buffer afterwards.
#[inline(never)]
fn execute_with_scratch(
    ctx: &mut GlContext,
    bytes: &[u8],
    scratch: &RefCell<Scratch>,
) -> Result<usize, String> {
    let Ok(mut scratch) = scratch.try_borrow_mut() else {
        return run_commands_private(ctx, bytes);
    };
    let result = run_commands(ctx, bytes, &mut scratch);
    shrink_scratch(&mut scratch);
    result
}

/// Runs one batch with private scratch vectors when the thread-local is unavailable.
#[cold]
#[inline(never)]
fn run_commands_private(ctx: &mut GlContext, bytes: &[u8]) -> Result<usize, String> {
    let mut scratch = Scratch::new();
    run_commands(ctx, bytes, &mut scratch)
}

/// Decodes and applies one whole buffer; the caller owns the reusable array scratch.
#[inline(never)]
fn run_commands(ctx: &mut GlContext, bytes: &[u8], scratch: &mut Scratch) -> Result<usize, String> {
    let mut reader = CmdReader::new(bytes);
    let mut executed = 0usize;
    while reader.remaining() > 0 {
        let start = reader.position();
        let byte = match reader.u8() {
            Ok(byte) => byte,
            Err(error) => return Err(format_decode_error(&reader, start, None, error)),
        };
        let Some(op) = CmdOp::from_u8(byte) else {
            return Err(format_unknown_opcode(start, byte));
        };
        match decode_command(
            ctx,
            op,
            &mut reader,
            &mut scratch.floats,
            &mut scratch.ints,
            &mut scratch.u32s,
        ) {
            Ok(()) => executed += 1,
            Err(error) => return Err(format_decode_error(&reader, start, Some(op), error)),
        }
    }
    Ok(executed)
}

#[inline(never)]
fn decode_command(
    ctx: &mut GlContext,
    op: CmdOp,
    reader: &mut CmdReader<'_>,
    floats: &mut Vec<f32>,
    ints: &mut Vec<i32>,
    u32s: &mut Vec<u32>,
) -> Result<(), DecodeError> {
    match op {
        CmdOp::Enable => ctx.enable(reader.u32()?),
        CmdOp::Disable => ctx.disable(reader.u32()?),
        CmdOp::Viewport => {
            let x = reader.i32()?;
            let y = reader.i32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            ctx.viewport(x, y, width, height);
        }
        CmdOp::Scissor => {
            let x = reader.i32()?;
            let y = reader.i32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            ctx.scissor(x, y, width, height);
        }
        CmdOp::ColorMask => {
            let mask = reader.u8()?;
            if mask & !0x0F != 0 {
                return Err(DecodeError::ColorMask(mask));
            }
            ctx.color_mask(mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0);
        }
        CmdOp::DepthMask => {
            let flag = decode_bool(reader.u8()?, FlagKind::DepthMask)?;
            ctx.depth_mask(flag);
        }
        CmdOp::DepthFunc => ctx.depth_func(reader.u32()?),
        CmdOp::Clear => ctx.clear(reader.u32()?),
        CmdOp::BlendFunc => {
            let sfactor = reader.u32()?;
            let dfactor = reader.u32()?;
            ctx.blend_func(sfactor, dfactor);
        }
        CmdOp::BlendFuncSeparate => {
            let src_rgb = reader.u32()?;
            let dst_rgb = reader.u32()?;
            let src_alpha = reader.u32()?;
            let dst_alpha = reader.u32()?;
            ctx.blend_func_separate(src_rgb, dst_rgb, src_alpha, dst_alpha);
        }
        CmdOp::BlendEquation => ctx.blend_equation(reader.u32()?),
        CmdOp::BlendEquationSeparate => {
            let rgb = reader.u32()?;
            let alpha = reader.u32()?;
            ctx.blend_equation_separate(rgb, alpha);
        }
        CmdOp::CullFace => ctx.cull_face(reader.u32()?),
        CmdOp::BindBuffer => {
            let target = reader.u32()?;
            let id = reader.u32()?;
            ctx.bind_buffer(target, id);
        }
        CmdOp::BindVertexArray => ctx.bind_vertex_array(reader.u32()?),
        CmdOp::UseProgram => ctx.use_program(reader.u32()?),
        CmdOp::Uniform1fv => {
            let location = reader.i32()?;
            reader.f32s_into(floats)?;
            ctx.uniform1fv(location, floats.as_slice());
        }
        CmdOp::Uniform2fv => {
            let location = reader.i32()?;
            reader.f32s_into(floats)?;
            ctx.uniform2fv(location, floats.as_slice());
        }
        CmdOp::Uniform3fv => {
            let location = reader.i32()?;
            reader.f32s_into(floats)?;
            ctx.uniform3fv(location, floats.as_slice());
        }
        CmdOp::Uniform4fv => {
            let location = reader.i32()?;
            reader.f32s_into(floats)?;
            ctx.uniform4fv(location, floats.as_slice());
        }
        CmdOp::Uniform1iv => {
            let location = reader.i32()?;
            reader.i32s_into(ints)?;
            ctx.uniform1iv(location, ints.as_slice());
        }
        CmdOp::Uniform2iv => {
            let location = reader.i32()?;
            reader.i32s_into(ints)?;
            ctx.uniform2iv(location, ints.as_slice());
        }
        CmdOp::Uniform3iv => {
            let location = reader.i32()?;
            reader.i32s_into(ints)?;
            ctx.uniform3iv(location, ints.as_slice());
        }
        CmdOp::Uniform4iv => {
            let location = reader.i32()?;
            reader.i32s_into(ints)?;
            ctx.uniform4iv(location, ints.as_slice());
        }
        CmdOp::UniformMatrix2fv => {
            let location = reader.i32()?;
            let transpose = decode_bool(reader.u8()?, FlagKind::Transpose)?;
            reader.f32s_into(floats)?;
            ctx.uniform_matrix2fv(location, transpose, floats.as_slice());
        }
        CmdOp::UniformMatrix3fv => {
            let location = reader.i32()?;
            let transpose = decode_bool(reader.u8()?, FlagKind::Transpose)?;
            reader.f32s_into(floats)?;
            ctx.uniform_matrix3fv(location, transpose, floats.as_slice());
        }
        CmdOp::UniformMatrix4fv => {
            let location = reader.i32()?;
            let transpose = decode_bool(reader.u8()?, FlagKind::Transpose)?;
            reader.f32s_into(floats)?;
            ctx.uniform_matrix4fv(location, transpose, floats.as_slice());
        }
        CmdOp::ActiveTexture => ctx.active_texture(reader.u32()?),
        CmdOp::BindTexture => {
            let target = reader.u32()?;
            let id = reader.u32()?;
            ctx.bind_texture(target, id);
        }
        CmdOp::DrawArrays => {
            let mode = reader.u32()?;
            let first = reader.i32()?;
            let count = reader.i32()?;
            ctx.draw_arrays(mode, first, count);
        }
        CmdOp::DrawElements => {
            let mode = reader.u32()?;
            let count = reader.i32()?;
            let ty = reader.u32()?;
            let offset = reader.u32()?;
            ctx.draw_elements(mode, count, ty, offset as usize);
        }
        CmdOp::DrawArraysInstanced => {
            let mode = reader.u32()?;
            let first = reader.i32()?;
            let count = reader.i32()?;
            let instance_count = reader.i32()?;
            ctx.draw_arrays_instanced(mode, first, count, instance_count);
        }
        CmdOp::DrawElementsInstanced => {
            let mode = reader.u32()?;
            let count = reader.i32()?;
            let ty = reader.u32()?;
            let offset = reader.u32()?;
            let instance_count = reader.i32()?;
            ctx.draw_elements_instanced(mode, count, ty, offset as usize, instance_count);
        }
        CmdOp::TexParameteri
        | CmdOp::PixelStorei
        | CmdOp::TexImage2D
        | CmdOp::TexSubImage2D
        | CmdOp::TexStorage2D
        | CmdOp::GenerateMipmap
        | CmdOp::BindSampler
        | CmdOp::SamplerParameteri
        | CmdOp::CopyTexSubImage2D
        | CmdOp::TexImage3D
        | CmdOp::TexSubImage3D
        | CmdOp::TexStorage3D
        | CmdOp::CompressedTexImage2D
        | CmdOp::CompressedTexSubImage2D
        | CmdOp::CompressedTexImage3D
        | CmdOp::CompressedTexSubImage3D => decode_texture_cmd(ctx, op, reader)?,
        CmdOp::BindFramebuffer
        | CmdOp::FramebufferTexture2D
        | CmdOp::FramebufferRenderbuffer
        | CmdOp::DrawBuffers
        | CmdOp::ReadBuffer
        | CmdOp::BindRenderbuffer
        | CmdOp::RenderbufferStorage
        | CmdOp::BlitFramebuffer
        | CmdOp::ClearBufferfv
        | CmdOp::FramebufferTextureLayer
        | CmdOp::RenderbufferStorageMultisample
        | CmdOp::InvalidateFramebuffer => decode_fbo_cmd(ctx, op, reader, floats, u32s)?,
        _ => decode_program_misc_cmd(ctx, op, reader)?,
    }
    Ok(())
}

#[inline(never)]
fn decode_texture_cmd(
    ctx: &mut GlContext,
    op: CmdOp,
    reader: &mut CmdReader<'_>,
) -> Result<(), DecodeError> {
    match op {
        CmdOp::TexParameteri => {
            let target = reader.u32()?;
            let pname = reader.u32()?;
            let param = reader.i32()?;
            ctx.tex_parameteri(target, pname, param);
        }
        CmdOp::PixelStorei => {
            let pname = reader.u32()?;
            let param = reader.i32()?;
            ctx.pixel_storei(pname, param);
        }
        CmdOp::TexImage2D => {
            let target = reader.u32()?;
            let level = reader.i32()?;
            let internal_format = reader.u32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            let format = reader.u32()?;
            let ty = reader.u32()?;
            let has_data = decode_bool(reader.u8()?, FlagKind::TexImageData)?;
            let data = if has_data { Some(reader.blob()?) } else { None };
            ctx.tex_image_2d(
                target,
                level,
                internal_format,
                width,
                height,
                format,
                ty,
                data,
            );
        }
        CmdOp::TexSubImage2D => {
            let target = reader.u32()?;
            let level = reader.i32()?;
            let x = reader.i32()?;
            let y = reader.i32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            let format = reader.u32()?;
            let ty = reader.u32()?;
            let data = reader.blob()?;
            ctx.tex_sub_image_2d(target, level, x, y, width, height, format, ty, data);
        }
        CmdOp::TexStorage2D => {
            let target = reader.u32()?;
            let levels = reader.i32()?;
            let internal_format = reader.u32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            ctx.tex_storage_2d(target, levels, internal_format, width, height);
        }
        CmdOp::GenerateMipmap => ctx.generate_mipmap(reader.u32()?),
        CmdOp::BindSampler => {
            let unit = reader.u32()?;
            let id = reader.u32()?;
            ctx.bind_sampler(unit, id);
        }
        CmdOp::SamplerParameteri => {
            let sampler = reader.u32()?;
            let pname = reader.u32()?;
            let param = reader.i32()?;
            ctx.sampler_parameteri(sampler, pname, param);
        }
        CmdOp::CopyTexSubImage2D => {
            let target = reader.u32()?;
            let level = reader.i32()?;
            let xoffset = reader.i32()?;
            let yoffset = reader.i32()?;
            let x = reader.i32()?;
            let y = reader.i32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            ctx.copy_tex_sub_image_2d(target, level, xoffset, yoffset, x, y, width, height);
        }
        CmdOp::TexImage3D => {
            let target = reader.u32()?;
            let level = reader.i32()?;
            let internal_format = reader.u32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            let depth = reader.i32()?;
            let format = reader.u32()?;
            let ty = reader.u32()?;
            let has_data = decode_bool(reader.u8()?, FlagKind::TexImage3DData)?;
            let data = if has_data { Some(reader.blob()?) } else { None };
            ctx.tex_image_3d(
                target,
                level,
                internal_format,
                width,
                height,
                depth,
                format,
                ty,
                data,
            );
        }
        CmdOp::TexSubImage3D => {
            let target = reader.u32()?;
            let level = reader.i32()?;
            let x = reader.i32()?;
            let y = reader.i32()?;
            let z = reader.i32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            let depth = reader.i32()?;
            let format = reader.u32()?;
            let ty = reader.u32()?;
            let data = reader.blob()?;
            ctx.tex_sub_image_3d(
                target, level, x, y, z, width, height, depth, format, ty, data,
            );
        }
        CmdOp::TexStorage3D => {
            let target = reader.u32()?;
            let levels = reader.i32()?;
            let internal_format = reader.u32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            let depth = reader.i32()?;
            ctx.tex_storage_3d(target, levels, internal_format, width, height, depth);
        }
        CmdOp::CompressedTexImage2D => {
            let target = reader.u32()?;
            let level = reader.i32()?;
            let internal_format = reader.u32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            let border = reader.i32()?;
            let pbo = decode_bool(reader.u8()?, FlagKind::CompressedDataMode)?;
            if pbo {
                let image_size = reader.i32()?;
                let offset = reader.u32()?;
                ctx.compressed_tex_image_2d_pbo(
                    target,
                    level,
                    internal_format,
                    width,
                    height,
                    border,
                    image_size,
                    i64::from(offset),
                );
            } else {
                let data = reader.blob()?;
                ctx.compressed_tex_image_2d(
                    target,
                    level,
                    internal_format,
                    width,
                    height,
                    border,
                    data,
                );
            }
        }
        CmdOp::CompressedTexSubImage2D => {
            let target = reader.u32()?;
            let level = reader.i32()?;
            let x = reader.i32()?;
            let y = reader.i32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            let format = reader.u32()?;
            let pbo = decode_bool(reader.u8()?, FlagKind::CompressedDataMode)?;
            if pbo {
                let image_size = reader.i32()?;
                let offset = reader.u32()?;
                ctx.compressed_tex_sub_image_2d_pbo(
                    target,
                    level,
                    x,
                    y,
                    width,
                    height,
                    format,
                    image_size,
                    i64::from(offset),
                );
            } else {
                let data = reader.blob()?;
                ctx.compressed_tex_sub_image_2d(target, level, x, y, width, height, format, data);
            }
        }
        CmdOp::CompressedTexImage3D => {
            let target = reader.u32()?;
            let level = reader.i32()?;
            let internal_format = reader.u32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            let depth = reader.i32()?;
            let border = reader.i32()?;
            let pbo = decode_bool(reader.u8()?, FlagKind::CompressedDataMode)?;
            if pbo {
                let image_size = reader.i32()?;
                let offset = reader.u32()?;
                ctx.compressed_tex_image_3d_pbo(
                    target,
                    level,
                    internal_format,
                    width,
                    height,
                    depth,
                    border,
                    image_size,
                    i64::from(offset),
                );
            } else {
                let data = reader.blob()?;
                ctx.compressed_tex_image_3d(
                    target,
                    level,
                    internal_format,
                    width,
                    height,
                    depth,
                    border,
                    data,
                );
            }
        }
        CmdOp::CompressedTexSubImage3D => {
            let target = reader.u32()?;
            let level = reader.i32()?;
            let x = reader.i32()?;
            let y = reader.i32()?;
            let z = reader.i32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            let depth = reader.i32()?;
            let format = reader.u32()?;
            let pbo = decode_bool(reader.u8()?, FlagKind::CompressedDataMode)?;
            if pbo {
                let image_size = reader.i32()?;
                let offset = reader.u32()?;
                ctx.compressed_tex_sub_image_3d_pbo(
                    target,
                    level,
                    x,
                    y,
                    z,
                    width,
                    height,
                    depth,
                    format,
                    image_size,
                    i64::from(offset),
                );
            } else {
                let data = reader.blob()?;
                ctx.compressed_tex_sub_image_3d(
                    target, level, x, y, z, width, height, depth, format, data,
                );
            }
        }
        _ => {}
    }
    Ok(())
}

#[inline(never)]
fn decode_fbo_cmd(
    ctx: &mut GlContext,
    op: CmdOp,
    reader: &mut CmdReader<'_>,
    floats: &mut Vec<f32>,
    u32s: &mut Vec<u32>,
) -> Result<(), DecodeError> {
    match op {
        CmdOp::BindFramebuffer => {
            let target = reader.u32()?;
            let id = reader.u32()?;
            ctx.bind_framebuffer(target, id);
        }
        CmdOp::FramebufferTexture2D => {
            let target = reader.u32()?;
            let attachment = reader.u32()?;
            let textarget = reader.u32()?;
            let texture = reader.u32()?;
            let level = reader.i32()?;
            ctx.framebuffer_texture_2d(target, attachment, textarget, texture, level);
        }
        CmdOp::FramebufferRenderbuffer => {
            let target = reader.u32()?;
            let attachment = reader.u32()?;
            let renderbuffer_target = reader.u32()?;
            let renderbuffer = reader.u32()?;
            ctx.framebuffer_renderbuffer(target, attachment, renderbuffer_target, renderbuffer);
        }
        CmdOp::DrawBuffers => {
            // Keep one extra so `gl.rs` sees the over-limit length and sets INVALID_VALUE.
            reader.u32s_into(MAX_MRT_OUTPUTS + 1, u32s)?;
            ctx.draw_buffers(u32s.as_slice());
        }
        CmdOp::ReadBuffer => ctx.read_buffer(reader.u32()?),
        CmdOp::BindRenderbuffer => {
            let target = reader.u32()?;
            let id = reader.u32()?;
            ctx.bind_renderbuffer(target, id);
        }
        CmdOp::RenderbufferStorage => {
            let target = reader.u32()?;
            let internal_format = reader.u32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            ctx.renderbuffer_storage(target, internal_format, width, height);
        }
        CmdOp::BlitFramebuffer => {
            let src_x0 = reader.i32()?;
            let src_y0 = reader.i32()?;
            let src_x1 = reader.i32()?;
            let src_y1 = reader.i32()?;
            let dst_x0 = reader.i32()?;
            let dst_y0 = reader.i32()?;
            let dst_x1 = reader.i32()?;
            let dst_y1 = reader.i32()?;
            let mask = reader.u32()?;
            let filter = reader.u32()?;
            ctx.blit_framebuffer(
                src_x0, src_y0, src_x1, src_y1, dst_x0, dst_y0, dst_x1, dst_y1, mask, filter,
            );
        }
        CmdOp::ClearBufferfv => {
            let buffer = reader.u32()?;
            let drawbuffer = reader.u32()?;
            reader.f32s_into(floats)?;
            ctx.clear_bufferfv(buffer, drawbuffer, floats.as_slice());
        }
        CmdOp::FramebufferTextureLayer => {
            let target = reader.u32()?;
            let attachment = reader.u32()?;
            let texture = reader.u32()?;
            let level = reader.i32()?;
            let layer = reader.i32()?;
            ctx.framebuffer_texture_layer(target, attachment, texture, level, layer);
        }
        CmdOp::RenderbufferStorageMultisample => {
            let target = reader.u32()?;
            let samples = reader.i32()?;
            let internal_format = reader.u32()?;
            let width = reader.i32()?;
            let height = reader.i32()?;
            ctx.renderbuffer_storage_multisample(target, samples, internal_format, width, height);
        }
        CmdOp::InvalidateFramebuffer => {
            let target = reader.u32()?;
            // Keep one extra so `gl.rs` sees an over-limit list and rejects it cleanly.
            reader.u32s_into(MAX_MRT_OUTPUTS + 2, u32s)?;
            ctx.invalidate_framebuffer(target, u32s.as_slice());
        }
        _ => {}
    }
    Ok(())
}

#[inline(never)]
fn decode_program_misc_cmd(
    ctx: &mut GlContext,
    op: CmdOp,
    reader: &mut CmdReader<'_>,
) -> Result<(), DecodeError> {
    match op {
        CmdOp::DepthRange => {
            let near = reader.u32()?;
            let far = reader.u32()?;
            ctx.depth_range(f32::from_bits(near), f32::from_bits(far));
        }
        CmdOp::ClearColor => {
            let red = reader.u32()?;
            let green = reader.u32()?;
            let blue = reader.u32()?;
            let alpha = reader.u32()?;
            ctx.clear_color(
                f32::from_bits(red),
                f32::from_bits(green),
                f32::from_bits(blue),
                f32::from_bits(alpha),
            );
        }
        CmdOp::ClearDepth => ctx.clear_depth(reader.f32()?),
        CmdOp::ClearStencil => ctx.clear_stencil(reader.i32()?),
        CmdOp::BlendColor => {
            let red = reader.u32()?;
            let green = reader.u32()?;
            let blue = reader.u32()?;
            let alpha = reader.u32()?;
            ctx.blend_color(
                f32::from_bits(red),
                f32::from_bits(green),
                f32::from_bits(blue),
                f32::from_bits(alpha),
            );
        }
        CmdOp::StencilFunc => {
            let func = reader.u32()?;
            let ref_value = reader.i32()?;
            let mask = reader.u32()?;
            ctx.stencil_func(func, ref_value, mask);
        }
        CmdOp::StencilFuncSeparate => {
            let face = reader.u32()?;
            let func = reader.u32()?;
            let ref_value = reader.i32()?;
            let mask = reader.u32()?;
            ctx.stencil_func_separate(face, func, ref_value, mask);
        }
        CmdOp::StencilOp => {
            let fail = reader.u32()?;
            let zfail = reader.u32()?;
            let zpass = reader.u32()?;
            ctx.stencil_op(fail, zfail, zpass);
        }
        CmdOp::StencilOpSeparate => {
            let face = reader.u32()?;
            let fail = reader.u32()?;
            let zfail = reader.u32()?;
            let zpass = reader.u32()?;
            ctx.stencil_op_separate(face, fail, zfail, zpass);
        }
        CmdOp::StencilMask => ctx.stencil_mask(reader.u32()?),
        CmdOp::StencilMaskSeparate => {
            let face = reader.u32()?;
            let mask = reader.u32()?;
            ctx.stencil_mask_separate(face, mask);
        }
        CmdOp::FrontFace => ctx.front_face(reader.u32()?),
        CmdOp::PolygonOffset => {
            let factor = reader.u32()?;
            let units = reader.u32()?;
            ctx.polygon_offset(f32::from_bits(factor), f32::from_bits(units));
        }
        CmdOp::LineWidth => ctx.line_width(reader.f32()?),
        CmdOp::BufferData => {
            let target = reader.u32()?;
            let data = reader.blob()?;
            ctx.buffer_data(target, data);
        }
        CmdOp::BufferDataZeroed => {
            let target = reader.u32()?;
            let size = reader.u32()?;
            ctx.buffer_data_zeroed(target, size as usize);
        }
        CmdOp::BufferSubData => {
            let target = reader.u32()?;
            let offset = reader.u32()?;
            let data = reader.blob()?;
            ctx.buffer_sub_data(target, offset as usize, data);
        }
        CmdOp::BindBufferBase => {
            let target = reader.u32()?;
            let index = reader.u32()?;
            let id = reader.u32()?;
            ctx.bind_buffer_base(target, index, id);
        }
        CmdOp::BindBufferRange => {
            let target = reader.u32()?;
            let index = reader.u32()?;
            let id = reader.u32()?;
            let offset = reader.u32()?;
            let size = reader.u32()?;
            ctx.bind_buffer_range(target, index, id, offset as usize, size as usize);
        }
        CmdOp::EnableVertexAttribArray => ctx.enable_vertex_attrib_array(reader.u32()?),
        CmdOp::DisableVertexAttribArray => ctx.disable_vertex_attrib_array(reader.u32()?),
        CmdOp::VertexAttribPointer => {
            let location = reader.u32()?;
            let size = reader.i32()?;
            let ty = reader.u32()?;
            let normalized = decode_bool(reader.u8()?, FlagKind::Normalized)?;
            let stride = reader.i32()?;
            let offset = reader.u32()?;
            ctx.vertex_attrib_pointer(location, size, ty, normalized, stride, offset as usize);
        }
        CmdOp::VertexAttribIPointer => {
            let location = reader.u32()?;
            let size = reader.i32()?;
            let ty = reader.u32()?;
            let stride = reader.i32()?;
            let offset = reader.u32()?;
            ctx.vertex_attrib_i_pointer(location, size, ty, stride, offset as usize);
        }
        CmdOp::VertexAttribDivisor => {
            let location = reader.u32()?;
            let divisor = reader.u32()?;
            ctx.vertex_attrib_divisor(location, divisor);
        }
        CmdOp::VertexAttrib4f => {
            let location = reader.u32()?;
            let x = reader.u32()?;
            let y = reader.u32()?;
            let z = reader.u32()?;
            let w = reader.u32()?;
            ctx.vertex_attrib_4f(
                location,
                f32::from_bits(x),
                f32::from_bits(y),
                f32::from_bits(z),
                f32::from_bits(w),
            );
        }
        CmdOp::UniformBlockBinding => {
            let program = reader.u32()?;
            let block = reader.u32()?;
            let binding = reader.u32()?;
            ctx.uniform_block_binding(program, block, binding);
        }
        CmdOp::CopyBufferSubData => {
            let read_target = reader.u32()?;
            let write_target = reader.u32()?;
            let read_offset = reader.u32()? as usize;
            let write_offset = reader.u32()? as usize;
            let size = reader.u32()? as usize;
            ctx.copy_buffer_sub_data(read_target, write_target, read_offset, write_offset, size);
        }
        CmdOp::BindTransformFeedback => {
            let target = reader.u32()?;
            let id = reader.u32()?;
            ctx.bind_transform_feedback(target, id);
        }
        CmdOp::BeginTransformFeedback => ctx.begin_transform_feedback(reader.u32()?),
        CmdOp::EndTransformFeedback => ctx.end_transform_feedback(),
        CmdOp::PauseTransformFeedback => ctx.pause_transform_feedback(),
        CmdOp::ResumeTransformFeedback => ctx.resume_transform_feedback(),
        CmdOp::SampleCoverage => {
            let value = reader.f32()?;
            let invert = reader.u32()?;
            ctx.sample_coverage(value, invert != 0);
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gl::constants;
    use crate::gl::{ContextConfig, GlContext, ParameterValue, DEFAULT_MAX_MEMORY_BYTES};
    use crate::shader::ir::GlApi;

    const VS: &str = "precision highp float;\n\
        attribute vec2 a_pos;\n\
        varying vec2 v_uv;\n\
        void main() {\n\
            v_uv = a_pos * 0.5 + 0.5;\n\
            gl_Position = vec4(a_pos, 0.0, 1.0);\n\
        }";

    const FS: &str = "precision mediump float;\n\
        varying vec2 v_uv;\n\
        uniform sampler2D u_tex;\n\
        uniform vec4 u_tint;\n\
        void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_tint; }";

    fn context() -> GlContext {
        GlContext::new(ContextConfig {
            width: 8,
            height: 8,
            api: GlApi::WebGl1,
            depth: false,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context")
    }

    fn link_scene(ctx: &mut GlContext) -> u32 {
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs, VS);
        assert!(
            ctx.compile_shader(vs),
            "vertex log: {}",
            ctx.get_shader_info_log(vs)
        );
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, FS);
        assert!(
            ctx.compile_shader(fs),
            "fragment log: {}",
            ctx.get_shader_info_log(fs)
        );
        let program = ctx.create_program();
        ctx.attach_shader(program, vs);
        ctx.attach_shader(program, fs);
        ctx.bind_attrib_location(program, 0, "a_pos");
        assert!(
            ctx.link_program(program),
            "link log: {}",
            ctx.get_program_info_log(program)
        );
        program
    }

    #[test]
    fn replays_full_scene_through_command_buffer() {
        let mut ctx = context();
        let program = link_scene(&mut ctx);
        let u_tex = ctx.get_uniform_location(program, "u_tex");
        let u_tint = ctx.get_uniform_location(program, "u_tint");
        assert!(u_tex >= 0, "u_tex location {u_tex}");
        assert!(u_tint >= 0, "u_tint location {u_tint}");
        let buffer = ctx.create_buffer();
        let texture = ctx.create_texture();

        let mut vertices = Vec::new();
        let corners = [
            (-1.0f32, -1.0f32),
            (1.0, -1.0),
            (-1.0, 1.0),
            (-1.0, 1.0),
            (1.0, -1.0),
            (1.0, 1.0),
        ];
        for (x, y) in corners {
            vertices.extend_from_slice(&x.to_le_bytes());
            vertices.extend_from_slice(&y.to_le_bytes());
        }
        let texels = [255u8; 4];

        let mut writer = CmdWriter::new();
        writer.viewport(0, 0, 8, 8);
        writer.clear_color(0.0, 0.0, 1.0, 1.0);
        writer.clear_bits(constants::COLOR_BUFFER_BIT);
        let clear_len = writer.as_bytes().len();
        writer.active_texture(constants::TEXTURE0);
        writer.bind_texture(constants::TEXTURE_2D, texture);
        writer.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&texels),
        );
        writer.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::NEAREST as i32,
        );
        writer.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MAG_FILTER,
            constants::NEAREST as i32,
        );
        writer.bind_buffer(constants::ARRAY_BUFFER, buffer);
        writer.buffer_data(constants::ARRAY_BUFFER, &vertices);
        writer.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
        writer.enable_vertex_attrib_array(0);
        writer.use_program(program);
        writer.uniform1iv(u_tex, &[0]);
        writer.uniform4fv(u_tint, &[0.0, 1.0, 0.0, 1.0]);
        writer.draw_arrays(constants::TRIANGLES, 0, 6);

        let prefix = execute_commands(&mut ctx, &writer.as_bytes()[..clear_len]).expect("clear");
        assert_eq!(prefix, 3);
        assert_eq!(ctx.read_pixels(4, 4, 1, 1), vec![0, 0, 255, 255]);

        let executed = execute_commands(&mut ctx, writer.as_bytes()).expect("scene replay");
        assert_eq!(executed, 16);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.read_pixels(4, 4, 1, 1), vec![0, 255, 0, 255]);

        writer.clear();
        assert!(writer.as_bytes().is_empty());
    }

    fn sample_stream() -> (Vec<u8>, Vec<usize>) {
        fn push(ends: &mut Vec<usize>, writer: &mut CmdWriter, build: impl FnOnce(&mut CmdWriter)) {
            build(writer);
            ends.push(writer.as_bytes().len());
        }

        let mut writer = CmdWriter::new();
        let mut ends = Vec::new();
        push(&mut ends, &mut writer, |w| w.enable(constants::DEPTH_TEST));
        push(&mut ends, &mut writer, |w| w.disable(constants::BLEND));
        push(&mut ends, &mut writer, |w| w.viewport(0, 0, 8, 8));
        push(&mut ends, &mut writer, |w| w.scissor(0, 0, 8, 8));
        push(&mut ends, &mut writer, |w| {
            w.color_mask(true, false, true, false)
        });
        push(&mut ends, &mut writer, |w| w.depth_mask(false));
        push(&mut ends, &mut writer, |w| w.depth_func(constants::LESS));
        push(&mut ends, &mut writer, |w| w.depth_range(0.0, 1.0));
        push(&mut ends, &mut writer, |w| {
            w.clear_color(0.0, 0.0, 0.0, 1.0)
        });
        push(&mut ends, &mut writer, |w| w.clear_depth(1.0));
        push(&mut ends, &mut writer, |w| w.clear_stencil(0));
        push(&mut ends, &mut writer, |w| {
            w.clear_bits(constants::COLOR_BUFFER_BIT)
        });
        push(&mut ends, &mut writer, |w| {
            w.blend_func(constants::ONE, constants::ZERO)
        });
        push(&mut ends, &mut writer, |w| {
            w.blend_func_separate(
                constants::ONE,
                constants::ZERO,
                constants::ONE,
                constants::ZERO,
            )
        });
        push(&mut ends, &mut writer, |w| {
            w.blend_equation(constants::FUNC_ADD)
        });
        push(&mut ends, &mut writer, |w| {
            w.blend_equation_separate(constants::FUNC_ADD, constants::FUNC_ADD)
        });
        push(&mut ends, &mut writer, |w| {
            w.blend_color(0.0, 0.0, 0.0, 1.0)
        });
        push(&mut ends, &mut writer, |w| {
            w.stencil_func(constants::ALWAYS, 0, 0xFF)
        });
        push(&mut ends, &mut writer, |w| {
            w.stencil_func_separate(constants::FRONT, constants::ALWAYS, 0, 0xFF)
        });
        push(&mut ends, &mut writer, |w| {
            w.stencil_op(constants::KEEP, constants::KEEP, constants::KEEP)
        });
        push(&mut ends, &mut writer, |w| {
            w.stencil_op_separate(
                constants::FRONT,
                constants::KEEP,
                constants::KEEP,
                constants::KEEP,
            )
        });
        push(&mut ends, &mut writer, |w| w.stencil_mask(0xFF));
        push(&mut ends, &mut writer, |w| {
            w.stencil_mask_separate(constants::FRONT, 0xFF)
        });
        push(&mut ends, &mut writer, |w| w.cull_face(constants::BACK));
        push(&mut ends, &mut writer, |w| w.front_face(constants::CCW));
        push(&mut ends, &mut writer, |w| w.polygon_offset(0.0, 0.0));
        push(&mut ends, &mut writer, |w| w.line_width(1.0));
        push(&mut ends, &mut writer, |w| {
            w.bind_buffer(constants::ARRAY_BUFFER, 1)
        });
        push(&mut ends, &mut writer, |w| {
            w.buffer_data(constants::ARRAY_BUFFER, &[1, 2, 3])
        });
        push(&mut ends, &mut writer, |w| {
            w.buffer_data_zeroed(constants::ARRAY_BUFFER, 16)
        });
        push(&mut ends, &mut writer, |w| {
            w.buffer_sub_data(constants::ARRAY_BUFFER, 0, &[1])
        });
        push(&mut ends, &mut writer, |w| {
            w.bind_buffer_base(constants::UNIFORM_BUFFER, 0, 1)
        });
        push(&mut ends, &mut writer, |w| {
            w.bind_buffer_range(constants::UNIFORM_BUFFER, 0, 1, 0, 16)
        });
        push(&mut ends, &mut writer, |w| w.bind_vertex_array(1));
        push(&mut ends, &mut writer, |w| w.enable_vertex_attrib_array(0));
        push(&mut ends, &mut writer, |w| w.disable_vertex_attrib_array(0));
        push(&mut ends, &mut writer, |w| {
            w.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 12, 0)
        });
        push(&mut ends, &mut writer, |w| {
            w.vertex_attrib_i_pointer(0, 3, constants::INT, 12, 0)
        });
        push(&mut ends, &mut writer, |w| w.vertex_attrib_divisor(0, 1));
        push(&mut ends, &mut writer, |w| {
            w.vertex_attrib_4f(0, 0.0, 0.0, 0.0, 1.0)
        });
        push(&mut ends, &mut writer, |w| w.use_program(1));
        push(&mut ends, &mut writer, |w| w.uniform_block_binding(1, 0, 0));
        push(&mut ends, &mut writer, |w| w.uniform1fv(0, &[1.0]));
        push(&mut ends, &mut writer, |w| w.uniform2fv(0, &[1.0, 0.0]));
        push(&mut ends, &mut writer, |w| {
            w.uniform3fv(0, &[1.0, 0.0, 0.0])
        });
        push(&mut ends, &mut writer, |w| {
            w.uniform4fv(0, &[1.0, 0.0, 0.0, 1.0])
        });
        push(&mut ends, &mut writer, |w| w.uniform1iv(0, &[0]));
        push(&mut ends, &mut writer, |w| w.uniform2iv(0, &[0, 1]));
        push(&mut ends, &mut writer, |w| w.uniform3iv(0, &[0, 1, 2]));
        push(&mut ends, &mut writer, |w| w.uniform4iv(0, &[0, 1, 2, 3]));
        push(&mut ends, &mut writer, |w| {
            w.uniform_matrix2fv(0, false, &[1.0; 4])
        });
        push(&mut ends, &mut writer, |w| {
            w.uniform_matrix3fv(0, false, &[1.0; 9])
        });
        push(&mut ends, &mut writer, |w| {
            w.uniform_matrix4fv(0, false, &[1.0; 16])
        });
        push(&mut ends, &mut writer, |w| {
            w.active_texture(constants::TEXTURE0)
        });
        push(&mut ends, &mut writer, |w| {
            w.bind_texture(constants::TEXTURE_2D, 1)
        });
        push(&mut ends, &mut writer, |w| {
            w.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MIN_FILTER, 0x2600)
        });
        push(&mut ends, &mut writer, |w| {
            w.pixel_storei(constants::UNPACK_ALIGNMENT, 4)
        });
        push(&mut ends, &mut writer, |w| {
            w.tex_image_2d(
                constants::TEXTURE_2D,
                0,
                constants::RGBA8,
                1,
                1,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                Some(&[0u8; 4]),
            )
        });
        push(&mut ends, &mut writer, |w| {
            w.tex_image_2d(
                constants::TEXTURE_2D,
                0,
                constants::RGBA8,
                1,
                1,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                None,
            )
        });
        push(&mut ends, &mut writer, |w| {
            w.tex_sub_image_2d(
                constants::TEXTURE_2D,
                0,
                0,
                0,
                1,
                1,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                &[0u8; 4],
            )
        });
        push(&mut ends, &mut writer, |w| {
            w.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 1, 1)
        });
        push(&mut ends, &mut writer, |w| {
            w.generate_mipmap(constants::TEXTURE_2D)
        });
        push(&mut ends, &mut writer, |w| w.bind_sampler(0, 1));
        push(&mut ends, &mut writer, |w| {
            w.sampler_parameteri(1, constants::TEXTURE_MIN_FILTER, 0x2600)
        });
        push(&mut ends, &mut writer, |w| {
            w.bind_framebuffer(constants::FRAMEBUFFER, 1)
        });
        push(&mut ends, &mut writer, |w| {
            w.framebuffer_texture_2d(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0,
                constants::TEXTURE_2D,
                1,
                0,
            )
        });
        push(&mut ends, &mut writer, |w| {
            w.framebuffer_renderbuffer(
                constants::FRAMEBUFFER,
                constants::DEPTH_ATTACHMENT,
                constants::RENDERBUFFER,
                1,
            )
        });
        push(&mut ends, &mut writer, |w| {
            w.draw_buffers(&[constants::COLOR_ATTACHMENT0])
        });
        push(&mut ends, &mut writer, |w| {
            w.read_buffer(constants::COLOR_ATTACHMENT0)
        });
        push(&mut ends, &mut writer, |w| {
            w.bind_renderbuffer(constants::RENDERBUFFER, 1)
        });
        push(&mut ends, &mut writer, |w| {
            w.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 8, 8)
        });
        push(&mut ends, &mut writer, |w| {
            w.blit_framebuffer(
                0,
                0,
                8,
                8,
                0,
                0,
                8,
                8,
                constants::COLOR_BUFFER_BIT,
                constants::NEAREST,
            )
        });
        push(&mut ends, &mut writer, |w| {
            w.draw_arrays(constants::TRIANGLES, 0, 3)
        });
        push(&mut ends, &mut writer, |w| {
            w.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0)
        });
        push(&mut ends, &mut writer, |w| {
            w.draw_arrays_instanced(constants::TRIANGLES, 0, 3, 1)
        });
        push(&mut ends, &mut writer, |w| {
            w.draw_elements_instanced(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0, 1)
        });
        push(&mut ends, &mut writer, |w| {
            w.copy_buffer_sub_data(
                constants::COPY_READ_BUFFER,
                constants::COPY_WRITE_BUFFER,
                0,
                0,
                4,
            )
        });
        push(&mut ends, &mut writer, |w| {
            w.clear_bufferfv(constants::COLOR, 0, &[0.0, 0.0, 0.0, 1.0])
        });
        push(&mut ends, &mut writer, |w| {
            w.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1)
        });
        (writer.as_bytes().to_vec(), ends)
    }

    #[test]
    fn truncated_buffers_never_panic_and_report_errors() {
        let (bytes, ends) = sample_stream();
        assert_eq!(ends.len(), 79);
        assert_eq!(ends.last().copied(), Some(bytes.len()));

        let mut seen = Vec::new();
        let mut cursor = 0;
        for &end in &ends {
            seen.push(bytes[cursor]);
            cursor = end;
        }
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(
            seen,
            (1u8..=78).collect::<Vec<u8>>(),
            "every opcode is encoded once"
        );

        let mut ctx = context();
        assert_eq!(
            execute_commands(&mut ctx, &bytes).expect("full stream"),
            ends.len()
        );
        assert!(execute_commands(&mut ctx, &[]).is_ok());

        let mut start = 0;
        for (index, &end) in ends.iter().enumerate() {
            let prefix = execute_commands(&mut ctx, &bytes[..end]);
            assert_eq!(prefix.expect("command boundary"), index + 1);
            for cut in start + 1..end {
                let result = execute_commands(&mut ctx, &bytes[..cut]);
                assert!(
                    result.is_err(),
                    "command {index} cut at byte {cut} of {end} decoded successfully"
                );
            }
            start = end;
        }
        assert_eq!(start, bytes.len());
    }

    #[test]
    fn unknown_opcode_returns_error_without_panicking() {
        let mut ctx = context();
        for byte in [0u8, 0x7E, 0xEE, 0xFF] {
            let Err(message) = execute_commands(&mut ctx, &[byte]) else {
                panic!("opcode 0x{byte:02X} decoded successfully");
            };
            assert!(message.contains("unknown opcode"), "{message}");
            assert!(message.contains("byte offset 0"), "{message}");
        }

        let mut writer = CmdWriter::new();
        writer.clear_color(0.0, 0.0, 0.0, 1.0);
        let mut bytes = writer.as_bytes().to_vec();
        let offset = bytes.len();
        bytes.push(0x7F);
        let Err(message) = execute_commands(&mut ctx, &bytes) else {
            panic!("trailing unknown opcode decoded successfully");
        };
        assert!(message.contains("unknown opcode"), "{message}");
        assert!(
            message.contains(&format!("byte offset {offset}")),
            "{message}"
        );
    }

    #[test]
    fn decodes_volume_multisample_and_invalidate_commands() {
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
        let tex = ctx.create_texture();
        let fbo = ctx.create_framebuffer();
        let rb = ctx.create_renderbuffer();
        let mut writer = CmdWriter::new();
        writer.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
        writer.tex_storage_3d(constants::TEXTURE_2D_ARRAY, 1, constants::RGBA8, 2, 2, 2);
        writer.tex_sub_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            0,
            0,
            0,
            1,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &[1, 2, 3, 4],
        );
        writer.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        writer.framebuffer_texture_layer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            tex,
            0,
            0,
        );
        writer.bind_renderbuffer(constants::RENDERBUFFER, rb);
        writer.renderbuffer_storage_multisample(constants::RENDERBUFFER, 2, constants::RGBA8, 2, 2);
        writer.invalidate_framebuffer(constants::FRAMEBUFFER, &[constants::COLOR_ATTACHMENT0]);
        assert_eq!(
            execute_commands(&mut ctx, writer.as_bytes()).expect("execute"),
            8
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // A truncated `TexImage3D` is reported, never panics.
        let Err(message) = execute_commands(&mut ctx, &[CmdOp::TexImage3D as u8]) else {
            panic!("truncated TexImage3D decoded successfully");
        };
        assert!(message.contains("unexpected end of buffer"), "{message}");
    }

    #[test]
    fn sample_coverage_command_sets_value_and_invert_state() {
        let mut ctx = context();
        let mut writer = CmdWriter::new();
        writer.sample_coverage(0.25, true);
        assert_eq!(
            execute_commands(&mut ctx, writer.as_bytes()).expect("sample coverage"),
            1
        );
        assert_eq!(
            ctx.get_parameter(constants::SAMPLE_COVERAGE_VALUE),
            ParameterValue::Float(0.25)
        );
        assert_eq!(
            ctx.get_parameter(constants::SAMPLE_COVERAGE_INVERT),
            ParameterValue::Bool(true)
        );

        // Negative controls: a truncated command leaves state untouched, and Rust clamps values.
        let mut writer = CmdWriter::new();
        writer.sample_coverage(2.5, false);
        let bytes = writer.as_bytes().to_vec();
        let Err(message) = execute_commands(&mut ctx, &bytes[..bytes.len() - 1]) else {
            panic!("truncated sample coverage decoded successfully");
        };
        assert!(message.contains("unexpected end of buffer"), "{message}");
        assert_eq!(
            ctx.get_parameter(constants::SAMPLE_COVERAGE_VALUE),
            ParameterValue::Float(0.25)
        );
        assert_eq!(
            ctx.get_parameter(constants::SAMPLE_COVERAGE_INVERT),
            ParameterValue::Bool(true)
        );
        assert_eq!(
            execute_commands(&mut ctx, &bytes).expect("clamped sample coverage"),
            1
        );
        assert_eq!(
            ctx.get_parameter(constants::SAMPLE_COVERAGE_VALUE),
            ParameterValue::Float(1.0)
        );
        assert_eq!(
            ctx.get_parameter(constants::SAMPLE_COVERAGE_INVERT),
            ParameterValue::Bool(false)
        );
    }

    #[test]
    fn blit_out_of_range_source_rect_decodes_without_panicking() {
        let mut ctx = context();
        ctx.clear_color(0.0, 1.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let mut writer = CmdWriter::new();
        // An 16-wide source rect over the 8-wide default target used to panic in target.rs.
        writer.blit_framebuffer(
            0,
            0,
            16,
            4,
            0,
            0,
            8,
            8,
            constants::COLOR_BUFFER_BIT,
            constants::NEAREST,
        );
        let executed = execute_commands(&mut ctx, writer.as_bytes()).expect("clipped blit");
        assert_eq!(executed, 1);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(&ctx.framebuffer_rgba8()[0..4], &[0, 255, 0, 255]);
    }

    #[test]
    fn over_limit_draw_buffers_forwards_and_continues_the_batch() {
        let mut ctx = context();
        let mut writer = CmdWriter::new();
        writer.draw_buffers(&[constants::COLOR_ATTACHMENT0; MAX_MRT_OUTPUTS + 1]);
        // A following command proves the batch did not abort on the over-limit call.
        writer.clear_bits(constants::COLOR_BUFFER_BIT);
        let executed = execute_commands(&mut ctx, writer.as_bytes()).expect("batch continues");
        assert_eq!(executed, 2);
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    fn scratch_arrays() -> (Vec<f32>, Vec<i32>) {
        SCRATCH.with(|scratch| {
            let scratch = scratch.borrow();
            (scratch.floats.clone(), scratch.ints.clone())
        })
    }

    #[test]
    fn truncated_array_commands_report_errors() {
        let mut ctx = context();
        let mut writer = CmdWriter::new();
        writer.uniform4fv(0, &[1.0, 2.0, 3.0, 4.0]);
        let floats = writer.as_bytes().to_vec();
        let Err(message) = execute_commands(&mut ctx, &floats[..floats.len() - 1]) else {
            panic!("truncated float array decoded successfully");
        };
        assert!(message.contains("unexpected end of buffer"), "{message}");

        let mut writer = CmdWriter::new();
        writer.uniform4iv(0, &[1, 2, 3, 4]);
        let ints = writer.as_bytes().to_vec();
        let Err(message) = execute_commands(&mut ctx, &ints[..ints.len() - 2]) else {
            panic!("truncated int array decoded successfully");
        };
        assert!(message.contains("unexpected end of buffer"), "{message}");
    }

    #[test]
    fn bulk_array_decode_matches_values_and_reuses_scratch() {
        let mut ctx = context();
        let floats: Vec<f32> = (0..2048).map(|i| i as f32 * 0.5 - 7.0).collect();
        let ints: Vec<i32> = (0..300).map(|i| i * 3 - 500).collect();
        let mut writer = CmdWriter::new();
        writer.uniform4fv(0, &floats);
        writer.uniform4iv(0, &ints);
        assert_eq!(
            execute_commands(&mut ctx, writer.as_bytes()).expect("array batch"),
            2
        );
        assert_eq!(scratch_arrays(), (floats, ints));

        // A shorter batch on the same thread must not decode onto the previous values.
        let mut writer = CmdWriter::new();
        writer.uniform1fv(0, &[0.25, -1.0, 3.5]);
        writer.uniform1iv(0, &[4, -5]);
        assert_eq!(
            execute_commands(&mut ctx, writer.as_bytes()).expect("short batch"),
            2
        );
        assert_eq!(scratch_arrays(), (vec![0.25, -1.0, 3.5], vec![4, -5]));
    }

    #[test]
    fn oversized_array_batch_releases_its_scratch_buffer() {
        let mut ctx = context();
        let big: Vec<f32> = vec![1.0; SCRATCH_KEEP_ELEMS + 8];
        let mut writer = CmdWriter::new();
        writer.uniform1fv(0, &big);
        assert_eq!(
            execute_commands(&mut ctx, writer.as_bytes()).expect("big batch"),
            1
        );
        let capacity = SCRATCH.with(|scratch| scratch.borrow().floats.capacity());
        assert!(
            capacity <= SCRATCH_KEEP_ELEMS,
            "scratch kept {capacity} floats"
        );
    }

    #[test]
    fn compressed_texture_commands_round_trip() {
        let mut ctx = GlContext::new(ContextConfig {
            width: 4,
            height: 4,
            api: GlApi::WebGl2,
            depth: false,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context");
        ctx.enable_extension("WEBGL_compressed_texture_s3tc");
        let format = constants::COMPRESSED_RGB_S3TC_DXT1_EXT;
        let red = [0x00u8, 0xF8, 0x00, 0x00, 0, 0, 0, 0];
        let green = [0xE0u8, 0x07, 0x00, 0x00, 0, 0, 0, 0];
        let tex2d = ctx.create_texture();
        let tex3d = ctx.create_texture();
        let pbo = ctx.create_buffer();
        let mut pbo_data = vec![0xAAu8; 4];
        pbo_data.extend_from_slice(&red);
        pbo_data.extend_from_slice(&green);
        let baseline = ctx.memory_used_bytes();
        let mut writer = CmdWriter::new();
        writer.bind_texture(constants::TEXTURE_2D, tex2d);
        writer.compressed_tex_image_2d(constants::TEXTURE_2D, 0, format, 4, 4, 0, &red);
        writer.compressed_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 4, 4, format, &green);
        writer.bind_texture(constants::TEXTURE_2D_ARRAY, tex3d);
        writer.compressed_tex_image_3d(constants::TEXTURE_2D_ARRAY, 0, format, 4, 4, 1, 0, &red);
        writer.compressed_tex_sub_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            0,
            0,
            0,
            4,
            4,
            1,
            format,
            &green,
        );
        writer.bind_buffer(constants::PIXEL_UNPACK_BUFFER, pbo);
        writer.buffer_data(constants::PIXEL_UNPACK_BUFFER, &pbo_data);
        writer.compressed_tex_image_2d_pbo(constants::TEXTURE_2D, 0, format, 4, 4, 0, 8, 4);
        writer.compressed_tex_sub_image_2d_pbo(constants::TEXTURE_2D, 0, 0, 0, 4, 4, format, 8, 12);
        writer.compressed_tex_image_3d_pbo(
            constants::TEXTURE_2D_ARRAY,
            0,
            format,
            4,
            4,
            1,
            0,
            8,
            4,
        );
        writer.compressed_tex_sub_image_3d_pbo(
            constants::TEXTURE_2D_ARRAY,
            0,
            0,
            0,
            0,
            4,
            4,
            1,
            format,
            8,
            12,
        );
        assert_eq!(
            execute_commands(&mut ctx, writer.as_bytes()).expect("compressed commands"),
            12
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let level_bytes = 2 * 8;
        assert_eq!(
            ctx.memory_used_bytes(),
            baseline + pbo_data.len() + level_bytes
        );
        let bytes = writer.as_bytes();
        let Err(message) = execute_commands(&mut ctx, &bytes[..bytes.len() - 1]) else {
            panic!("truncated compressed commands decoded successfully");
        };
        assert!(message.contains("unexpected end of buffer"), "{message}");
    }
}
