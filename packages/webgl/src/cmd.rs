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

/// Generates the opcode enum and its byte decoder from one stable table.
macro_rules! cmd_ops {
    ($($name:ident = $value:literal),* $(,)?) => {
        /// Wire-format opcode for one command; values are stable.
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum CmdOp {
            $($name = $value,)*
        }

        impl CmdOp {
            /// Decodes an opcode byte, returning `None` for unknown values.
            pub fn from_u8(byte: u8) -> Option<Self> {
                Some(match byte {
                    $($value => Self::$name,)*
                    _ => return None,
                })
            }
        }
    };
}

cmd_ops! {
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

    #[inline(always)]
    fn push_field<T: PushArg>(&mut self, value: T) {
        value.push_arg(self);
    }
}

/// Pushes one command argument in its canonical little-endian wire encoding.
trait PushArg {
    fn push_arg(self, writer: &mut CmdWriter);
}

impl PushArg for u32 {
    #[inline(always)]
    fn push_arg(self, writer: &mut CmdWriter) {
        writer.push_u32(self);
    }
}

impl PushArg for i32 {
    #[inline(always)]
    fn push_arg(self, writer: &mut CmdWriter) {
        writer.push_i32(self);
    }
}

impl PushArg for f32 {
    #[inline(always)]
    fn push_arg(self, writer: &mut CmdWriter) {
        writer.push_f32(self);
    }
}

impl PushArg for bool {
    #[inline(always)]
    fn push_arg(self, writer: &mut CmdWriter) {
        writer.push_u8(u8::from(self));
    }
}

impl<'a> PushArg for &'a [u8] {
    #[inline(always)]
    fn push_arg(self, writer: &mut CmdWriter) {
        writer.push_blob(self);
    }
}

impl<'a> PushArg for &'a [f32] {
    #[inline(always)]
    fn push_arg(self, writer: &mut CmdWriter) {
        writer.push_f32s(self);
    }
}

impl<'a> PushArg for &'a [i32] {
    #[inline(always)]
    fn push_arg(self, writer: &mut CmdWriter) {
        writer.push_i32s(self);
    }
}

impl<'a> PushArg for &'a [u32] {
    #[inline(always)]
    fn push_arg(self, writer: &mut CmdWriter) {
        writer.push_u32s(self);
    }
}

/// A `null` pixel pointer encodes as a `0` flag with no blob, matching WebGL.
impl<'a> PushArg for Option<&'a [u8]> {
    #[inline(always)]
    fn push_arg(self, writer: &mut CmdWriter) {
        match self {
            Some(data) => {
                writer.push_u8(1);
                writer.push_blob(data);
            }
            None => writer.push_u8(0),
        }
    }
}

/// Generates `CmdWriter` methods: one opcode byte, then each argument in order.
macro_rules! writer_cmds {
    ($(
        $(#[$doc:meta])*
        fn $name:ident($($arg:ident : $ty:ty),* $(,)?) => $op:ident;
    )*) => {
        impl CmdWriter {
            $(
                $(#[$doc])*
                #[allow(clippy::too_many_arguments)]
                pub fn $name(&mut self, $($arg: $ty),*) {
                    self.push_op(CmdOp::$op);
                    $(self.push_field($arg);)*
                }
            )*
        }
    };
}

writer_cmds! {
    /// Encodes `glEnable(cap)`.
    fn enable(cap: u32) => Enable;
    /// Encodes `glDisable(cap)`.
    fn disable(cap: u32) => Disable;
    /// Encodes `glViewport(x, y, width, height)`.
    fn viewport(
        x: i32, y: i32, width: i32, height: i32
    ) => Viewport;
    /// Encodes `glScissor(x, y, width, height)`.
    fn scissor(
        x: i32, y: i32, width: i32, height: i32
    ) => Scissor;
    /// Encodes `glDepthMask(flag)`.
    fn depth_mask(flag: bool) => DepthMask;
    /// Encodes `glDepthFunc(func)`.
    fn depth_func(func: u32) => DepthFunc;
    /// Encodes `glDepthRange(near, far)`.
    fn depth_range(near: f32, far: f32) => DepthRange;
    /// Encodes `glClearColor(r, g, b, a)`.
    fn clear_color(
        red: f32, green: f32, blue: f32, alpha: f32
    ) => ClearColor;
    /// Encodes `glClearDepth(depth)`.
    fn clear_depth(depth: f32) => ClearDepth;
    /// Encodes `glClearStencil(value)`.
    fn clear_stencil(value: i32) => ClearStencil;
    /// Encodes `glClear(mask)`; named `clear_bits` because `clear` resets the buffer.
    fn clear_bits(mask: u32) => Clear;
    /// Encodes `glBlendFunc(sfactor, dfactor)`.
    fn blend_func(sfactor: u32, dfactor: u32) => BlendFunc;
    /// Encodes `glBlendFuncSeparate`.
    fn blend_func_separate(
        src_rgb: u32, dst_rgb: u32, src_alpha: u32, dst_alpha: u32
    ) => BlendFuncSeparate;
    /// Encodes `glBlendEquation(mode)`.
    fn blend_equation(mode: u32) => BlendEquation;
    /// Encodes `glBlendEquationSeparate(rgb, alpha)`.
    fn blend_equation_separate(rgb: u32, alpha: u32) => BlendEquationSeparate;
    /// Encodes `glBlendColor(r, g, b, a)`.
    fn blend_color(
        red: f32, green: f32, blue: f32, alpha: f32
    ) => BlendColor;
    /// Encodes `glStencilFunc(func, ref_value, mask)`.
    fn stencil_func(func: u32, ref_value: i32, mask: u32) => StencilFunc;
    /// Encodes `glStencilFuncSeparate`.
    fn stencil_func_separate(
        face: u32, func: u32, ref_value: i32, mask: u32
    ) => StencilFuncSeparate;
    /// Encodes `glStencilOp(fail, zfail, zpass)`.
    fn stencil_op(fail: u32, zfail: u32, zpass: u32) => StencilOp;
    /// Encodes `glStencilOpSeparate`.
    fn stencil_op_separate(
        face: u32, fail: u32, zfail: u32, zpass: u32
    ) => StencilOpSeparate;
    /// Encodes `glStencilMask(mask)`.
    fn stencil_mask(mask: u32) => StencilMask;
    /// Encodes `glStencilMaskSeparate(face, mask)`.
    fn stencil_mask_separate(face: u32, mask: u32) => StencilMaskSeparate;
    /// Encodes `glCullFace(mode)`.
    fn cull_face(mode: u32) => CullFace;
    /// Encodes `glFrontFace(mode)`.
    fn front_face(mode: u32) => FrontFace;
    /// Encodes `glPolygonOffset(factor, units)`.
    fn polygon_offset(factor: f32, units: f32) => PolygonOffset;
    /// Encodes `glLineWidth(width)`.
    fn line_width(width: f32) => LineWidth;
    /// Encodes `glBindBuffer(target, id)`.
    fn bind_buffer(target: u32, id: u32) => BindBuffer;
    /// Encodes `glBufferData(target, data)`.
    fn buffer_data(target: u32, data: &[u8]) => BufferData;
    /// Encodes `glBufferData(target, size, null)`, zero-filled on the context side.
    fn buffer_data_zeroed(target: u32, size: u32) => BufferDataZeroed;
    /// Encodes `glBufferSubData(target, offset, data)`.
    fn buffer_sub_data(
        target: u32, offset: u32, data: &[u8]
    ) => BufferSubData;
    /// Encodes `glBindBufferBase(target, index, id)`.
    fn bind_buffer_base(target: u32, index: u32, id: u32) => BindBufferBase;
    /// Encodes `glBindBufferRange(target, index, id, offset, size)`.
    fn bind_buffer_range(
        target: u32, index: u32, id: u32, offset: u32, size: u32
    ) => BindBufferRange;
    /// Encodes `glBindVertexArray(id)`.
    fn bind_vertex_array(id: u32) => BindVertexArray;
    /// Encodes `glEnableVertexAttribArray(location)`.
    fn enable_vertex_attrib_array(location: u32) => EnableVertexAttribArray;
    /// Encodes `glDisableVertexAttribArray(location)`.
    fn disable_vertex_attrib_array(location: u32) => DisableVertexAttribArray;
    /// Encodes `glVertexAttribPointer`.
    fn vertex_attrib_pointer(
        location: u32, size: i32, ty: u32,
        normalized: bool, stride: i32, offset: u32
    ) => VertexAttribPointer;
    /// Encodes `glVertexAttribIPointer`.
    fn vertex_attrib_i_pointer(
        location: u32, size: i32, ty: u32, stride: i32, offset: u32
    ) => VertexAttribIPointer;
    /// Encodes `glVertexAttribDivisor(location, divisor)`.
    fn vertex_attrib_divisor(location: u32, divisor: u32) => VertexAttribDivisor;
    /// Encodes `glVertexAttrib4f(location, x, y, z, w)`.
    fn vertex_attrib_4f(
        location: u32, x: f32, y: f32, z: f32, w: f32
    ) => VertexAttrib4f;
    /// Encodes `glUseProgram(program)`.
    fn use_program(program: u32) => UseProgram;
    /// Encodes `glUniformBlockBinding(program, block, binding)`.
    fn uniform_block_binding(
        program: u32, block: u32, binding: u32
    ) => UniformBlockBinding;
    /// Encodes `glUniform1fv(location, values)`.
    fn uniform1fv(location: i32, values: &[f32]) => Uniform1fv;
    /// Encodes `glUniform2fv(location, values)`.
    fn uniform2fv(location: i32, values: &[f32]) => Uniform2fv;
    /// Encodes `glUniform3fv(location, values)`.
    fn uniform3fv(location: i32, values: &[f32]) => Uniform3fv;
    /// Encodes `glUniform4fv(location, values)`.
    fn uniform4fv(location: i32, values: &[f32]) => Uniform4fv;
    /// Encodes `glUniform1iv(location, values)`.
    fn uniform1iv(location: i32, values: &[i32]) => Uniform1iv;
    /// Encodes `glUniform2iv(location, values)`.
    fn uniform2iv(location: i32, values: &[i32]) => Uniform2iv;
    /// Encodes `glUniform3iv(location, values)`.
    fn uniform3iv(location: i32, values: &[i32]) => Uniform3iv;
    /// Encodes `glUniform4iv(location, values)`.
    fn uniform4iv(location: i32, values: &[i32]) => Uniform4iv;
    /// Encodes `glUniformMatrix2fv(location, transpose, values)`.
    fn uniform_matrix2fv(
        location: i32, transpose: bool, values: &[f32]
    ) => UniformMatrix2fv;
    /// Encodes `glUniformMatrix3fv(location, transpose, values)`.
    fn uniform_matrix3fv(
        location: i32, transpose: bool, values: &[f32]
    ) => UniformMatrix3fv;
    /// Encodes `glUniformMatrix4fv(location, transpose, values)`.
    fn uniform_matrix4fv(
        location: i32, transpose: bool, values: &[f32]
    ) => UniformMatrix4fv;
}

writer_cmds! {
    /// Encodes `glActiveTexture(unit)`.
    fn active_texture(unit: u32) => ActiveTexture;
    /// Encodes `glBindTexture(target, id)`.
    fn bind_texture(target: u32, id: u32) => BindTexture;
    /// Encodes `glTexParameteri(target, pname, param)`.
    fn tex_parameteri(target: u32, pname: u32, param: i32) => TexParameteri;
    /// Encodes `glPixelStorei(pname, param)`.
    fn pixel_storei(pname: u32, param: i32) => PixelStorei;
    /// Encodes `glTexImage2D`; `None` data matches a `null` pixel pointer.
    fn tex_image_2d(
        target: u32, level: i32, internal_format: u32,
        width: i32, height: i32, format: u32, ty: u32, data: Option<&[u8]>
    ) => TexImage2D;
    /// Encodes `glTexSubImage2D`.
    fn tex_sub_image_2d(
        target: u32, level: i32, x: i32, y: i32,
        width: i32, height: i32, format: u32, ty: u32, data: &[u8]
    ) => TexSubImage2D;
    /// Encodes `glTexStorage2D`.
    fn tex_storage_2d(
        target: u32, levels: i32, internal_format: u32, width: i32, height: i32
    ) => TexStorage2D;
    /// Encodes `glGenerateMipmap(target)`.
    fn generate_mipmap(target: u32) => GenerateMipmap;
    /// Encodes `glBindSampler(unit, id)`.
    fn bind_sampler(unit: u32, id: u32) => BindSampler;
    /// Encodes `glSamplerParameteri(sampler, pname, param)`.
    fn sampler_parameteri(
        sampler: u32, pname: u32, param: i32
    ) => SamplerParameteri;
    /// Encodes `glBindFramebuffer(target, id)`.
    fn bind_framebuffer(target: u32, id: u32) => BindFramebuffer;
    /// Encodes `glFramebufferTexture2D`.
    fn framebuffer_texture_2d(
        target: u32, attachment: u32, textarget: u32, texture: u32, level: i32
    ) => FramebufferTexture2D;
    /// Encodes `glFramebufferRenderbuffer`.
    fn framebuffer_renderbuffer(
        target: u32, attachment: u32,
        renderbuffer_target: u32, renderbuffer: u32
    ) => FramebufferRenderbuffer;
    /// Encodes `glDrawBuffers(buffers)`.
    fn draw_buffers(buffers: &[u32]) => DrawBuffers;
    /// Encodes `glReadBuffer(src)`.
    fn read_buffer(src: u32) => ReadBuffer;
    /// Encodes `glBindRenderbuffer(target, id)`.
    fn bind_renderbuffer(target: u32, id: u32) => BindRenderbuffer;
    /// Encodes `glRenderbufferStorage(target, internal_format, width, height)`.
    fn renderbuffer_storage(
        target: u32, internal_format: u32, width: i32, height: i32
    ) => RenderbufferStorage;
    /// Encodes `glBlitFramebuffer`.
    fn blit_framebuffer(
        src_x0: i32, src_y0: i32, src_x1: i32, src_y1: i32,
        dst_x0: i32, dst_y0: i32, dst_x1: i32, dst_y1: i32,
        mask: u32, filter: u32
    ) => BlitFramebuffer;
    /// Encodes `glDrawArrays(mode, first, count)`.
    fn draw_arrays(mode: u32, first: i32, count: i32) => DrawArrays;
    /// Encodes `glDrawElements(mode, count, type, offset)`.
    fn draw_elements(
        mode: u32, count: i32, ty: u32, offset: u32
    ) => DrawElements;
    /// Encodes `glDrawArraysInstanced(mode, first, count, instance_count)`.
    fn draw_arrays_instanced(
        mode: u32, first: i32, count: i32, instance_count: i32
    ) => DrawArraysInstanced;
    /// Encodes `glDrawElementsInstanced`.
    fn draw_elements_instanced(
        mode: u32, count: i32, ty: u32, offset: u32, instance_count: i32
    ) => DrawElementsInstanced;
    /// Encodes `glCopyBufferSubData`.
    fn copy_buffer_sub_data(
        read_target: u32, write_target: u32,
        read_offset: u32, write_offset: u32, size: u32
    ) => CopyBufferSubData;
    /// Encodes `glClearBufferfv`.
    fn clear_bufferfv(
        buffer: u32, drawbuffer: u32, values: &[f32]
    ) => ClearBufferfv;
    /// Encodes `glCopyTexSubImage2D`.
    fn copy_tex_sub_image_2d(
        target: u32, level: i32, xoffset: i32, yoffset: i32,
        x: i32, y: i32, width: i32, height: i32
    ) => CopyTexSubImage2D;
    /// Encodes `glTexImage3D`; `None` data matches a `null` pixel pointer.
    fn tex_image_3d(
        target: u32, level: i32, internal_format: u32, width: i32, height: i32,
        depth: i32, format: u32, ty: u32, data: Option<&[u8]>
    ) => TexImage3D;
    /// Encodes `glTexSubImage3D`.
    fn tex_sub_image_3d(
        target: u32, level: i32, x: i32, y: i32, z: i32, width: i32,
        height: i32, depth: i32, format: u32, ty: u32, data: &[u8]
    ) => TexSubImage3D;
    /// Encodes `glTexStorage3D`.
    fn tex_storage_3d(
        target: u32, levels: i32, internal_format: u32,
        width: i32, height: i32, depth: i32
    ) => TexStorage3D;
    /// Encodes `glFramebufferTextureLayer`.
    fn framebuffer_texture_layer(
        target: u32, attachment: u32, texture: u32, level: i32, layer: i32
    ) => FramebufferTextureLayer;
    /// Encodes `glRenderbufferStorageMultisample`.
    fn renderbuffer_storage_multisample(
        target: u32, samples: i32, internal_format: u32, width: i32, height: i32
    ) => RenderbufferStorageMultisample;
    /// Encodes `glInvalidateFramebuffer(target, attachments)`.
    fn invalidate_framebuffer(
        target: u32, attachments: &[u32]
    ) => InvalidateFramebuffer;
    /// Encodes `glBindTransformFeedback(target, id)`.
    fn bind_transform_feedback(
        target: u32, id: u32
    ) => BindTransformFeedback;
    /// Encodes `glBeginTransformFeedback(primitiveMode)`.
    fn begin_transform_feedback(
        primitive_mode: u32
    ) => BeginTransformFeedback;
    /// Encodes `glEndTransformFeedback()`.
    fn end_transform_feedback() => EndTransformFeedback;
    /// Encodes `glPauseTransformFeedback()`.
    fn pause_transform_feedback() => PauseTransformFeedback;
    /// Encodes `glResumeTransformFeedback()`.
    fn resume_transform_feedback() => ResumeTransformFeedback;
}

/// Generates the inline-blob and PBO overload pair of one compressed-texture op.
macro_rules! compressed_cmds {
    ($(
        $(#[$doc:meta])*
        fn $blob:ident / $pbo:ident => $op:ident($($arg:ident : $ty:ty),* $(,)?);
    )*) => {
        impl CmdWriter {
            $(
                $(#[$doc])*
                #[allow(clippy::too_many_arguments)]
                pub fn $blob(&mut self, $($arg: $ty),*, data: &[u8]) {
                    self.push_op(CmdOp::$op);
                    $(self.push_field($arg);)*
                    self.push_compressed_blob(data);
                }

                /// Encodes the WebGL 2 PBO overload of the same command.
                #[allow(clippy::too_many_arguments)]
                pub fn $pbo(&mut self, $($arg: $ty),*, image_size: i32, offset: u32) {
                    self.push_op(CmdOp::$op);
                    $(self.push_field($arg);)*
                    self.push_compressed_pbo(image_size, offset);
                }
            )*
        }
    };
}

compressed_cmds! {
    /// Encodes `glCompressedTexImage2D` with inline block bytes.
    fn compressed_tex_image_2d / compressed_tex_image_2d_pbo
        => CompressedTexImage2D(
            target: u32, level: i32, internal_format: u32,
            width: i32, height: i32, border: i32
        );
    /// Encodes `glCompressedTexSubImage2D` with inline block bytes.
    fn compressed_tex_sub_image_2d / compressed_tex_sub_image_2d_pbo
        => CompressedTexSubImage2D(
            target: u32, level: i32, x: i32, y: i32,
            width: i32, height: i32, format: u32
        );
    /// Encodes `glCompressedTexImage3D` with inline block bytes.
    fn compressed_tex_image_3d / compressed_tex_image_3d_pbo
        => CompressedTexImage3D(
            target: u32, level: i32, internal_format: u32,
            width: i32, height: i32, depth: i32, border: i32
        );
    /// Encodes `glCompressedTexSubImage3D` with inline block bytes.
    fn compressed_tex_sub_image_3d / compressed_tex_sub_image_3d_pbo
        => CompressedTexSubImage3D(
            target: u32, level: i32, x: i32, y: i32, z: i32,
            width: i32, height: i32, depth: i32, format: u32
        );
}

/// Commands whose arguments need custom packing rather than `PushArg` order.
impl CmdWriter {
    /// Encodes `glColorMask`, packing the four flags into one byte.
    pub fn color_mask(&mut self, red: bool, green: bool, blue: bool, alpha: bool) {
        self.push_op(CmdOp::ColorMask);
        let mask = u8::from(red) | (u8::from(green) << 1);
        let mask = mask | (u8::from(blue) << 2) | (u8::from(alpha) << 3);
        self.push_u8(mask);
    }

    /// Encodes `glSampleCoverage(value, invert)`; the flag rides as a `u32`.
    pub fn sample_coverage(&mut self, value: f32, invert: bool) {
        self.push_op(CmdOp::SampleCoverage);
        self.push_f32(value);
        self.push_u32(u32::from(invert));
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

    /// Reads a boolean flag byte, rejecting values other than 0 and 1.
    #[inline(always)]
    fn flag(&mut self, kind: FlagKind) -> Result<bool, DecodeError> {
        decode_bool(self.u8()?, kind)
    }

    /// Reads the data-present flag and then the blob when the flag is set.
    fn opt_blob(&mut self, kind: FlagKind) -> Result<Option<&'a [u8]>, DecodeError> {
        if self.flag(kind)? {
            Ok(Some(self.blob()?))
        } else {
            Ok(None)
        }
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

/// Reads each named field in order, then calls the matching `GlContext` method.
macro_rules! decode_call {
    ($ctx:ident, $reader:ident, $($field:ident = $read:expr),+ => $method:ident) => {{
        $(let $field = $read;)+
        $ctx.$method($($field),+);
    }};
}

/// Decodes `location` plus one float or int array, then calls the method.
macro_rules! decode_slice_call {
    ($ctx:ident, $reader:ident, $buf:ident, $read:ident, $method:ident) => {{
        let location = $reader.i32()?;
        $reader.$read($buf)?;
        $ctx.$method(location, $buf.as_slice());
    }};
}

/// Decodes `location`, the transpose flag, and one float array.
macro_rules! decode_matrix_call {
    ($ctx:ident, $reader:ident, $buf:ident, $method:ident) => {{
        let location = $reader.i32()?;
        let transpose = $reader.flag(FlagKind::Transpose)?;
        $reader.f32s_into($buf)?;
        $ctx.$method(location, transpose, $buf.as_slice());
    }};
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
        CmdOp::Viewport => decode_call!(ctx, reader,
            x = reader.i32()?, y = reader.i32()?,
            width = reader.i32()?, height = reader.i32()? => viewport),
        CmdOp::Scissor => decode_call!(ctx, reader,
            x = reader.i32()?, y = reader.i32()?,
            width = reader.i32()?, height = reader.i32()? => scissor),
        CmdOp::ColorMask => {
            let mask = reader.u8()?;
            if mask & !0x0F != 0 {
                return Err(DecodeError::ColorMask(mask));
            }
            ctx.color_mask(mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0);
        }
        CmdOp::DepthMask => ctx.depth_mask(reader.flag(FlagKind::DepthMask)?),
        CmdOp::DepthFunc => ctx.depth_func(reader.u32()?),
        CmdOp::Clear => ctx.clear(reader.u32()?),
        CmdOp::BlendFunc => decode_call!(ctx, reader,
            sfactor = reader.u32()?, dfactor = reader.u32()? => blend_func),
        CmdOp::BlendFuncSeparate => decode_call!(ctx, reader,
            src_rgb = reader.u32()?, dst_rgb = reader.u32()?,
            src_alpha = reader.u32()?, dst_alpha = reader.u32()? => blend_func_separate),
        CmdOp::BlendEquation => ctx.blend_equation(reader.u32()?),
        CmdOp::BlendEquationSeparate => decode_call!(ctx, reader,
            rgb = reader.u32()?, alpha = reader.u32()? => blend_equation_separate),
        CmdOp::CullFace => ctx.cull_face(reader.u32()?),
        CmdOp::BindBuffer => decode_call!(ctx, reader,
            target = reader.u32()?, id = reader.u32()? => bind_buffer),
        CmdOp::BindVertexArray => ctx.bind_vertex_array(reader.u32()?),
        CmdOp::UseProgram => ctx.use_program(reader.u32()?),
        CmdOp::Uniform1fv => decode_slice_call!(ctx, reader, floats, f32s_into, uniform1fv),
        CmdOp::Uniform2fv => decode_slice_call!(ctx, reader, floats, f32s_into, uniform2fv),
        CmdOp::Uniform3fv => decode_slice_call!(ctx, reader, floats, f32s_into, uniform3fv),
        CmdOp::Uniform4fv => decode_slice_call!(ctx, reader, floats, f32s_into, uniform4fv),
        CmdOp::Uniform1iv => decode_slice_call!(ctx, reader, ints, i32s_into, uniform1iv),
        CmdOp::Uniform2iv => decode_slice_call!(ctx, reader, ints, i32s_into, uniform2iv),
        CmdOp::Uniform3iv => decode_slice_call!(ctx, reader, ints, i32s_into, uniform3iv),
        CmdOp::Uniform4iv => decode_slice_call!(ctx, reader, ints, i32s_into, uniform4iv),
        CmdOp::UniformMatrix2fv => {
            decode_matrix_call!(ctx, reader, floats, uniform_matrix2fv)
        }
        CmdOp::UniformMatrix3fv => {
            decode_matrix_call!(ctx, reader, floats, uniform_matrix3fv)
        }
        CmdOp::UniformMatrix4fv => {
            decode_matrix_call!(ctx, reader, floats, uniform_matrix4fv)
        }
        CmdOp::ActiveTexture => ctx.active_texture(reader.u32()?),
        CmdOp::BindTexture => decode_call!(ctx, reader,
            target = reader.u32()?, id = reader.u32()? => bind_texture),
        CmdOp::DrawArrays => decode_call!(ctx, reader,
            mode = reader.u32()?, first = reader.i32()?,
            count = reader.i32()? => draw_arrays),
        CmdOp::DrawElements => decode_call!(ctx, reader,
            mode = reader.u32()?, count = reader.i32()?,
            ty = reader.u32()?, offset = reader.u32()? as usize => draw_elements),
        CmdOp::DrawArraysInstanced => decode_call!(ctx, reader,
            mode = reader.u32()?, first = reader.i32()?, count = reader.i32()?,
            instance_count = reader.i32()? => draw_arrays_instanced),
        CmdOp::DrawElementsInstanced => decode_call!(ctx, reader,
            mode = reader.u32()?, count = reader.i32()?, ty = reader.u32()?,
            offset = reader.u32()? as usize,
            instance_count = reader.i32()? => draw_elements_instanced),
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

/// Decodes a compressed-texture prefix, then the inline blob or the PBO fields.
macro_rules! decode_compressed {
    ($ctx:ident, $reader:ident, $blob:ident / $pbo:ident, $($field:ident = $read:expr),+) => {{
        $(let $field = $read;)+
        if $reader.flag(FlagKind::CompressedDataMode)? {
            let image_size = $reader.i32()?;
            let offset = $reader.u32()?;
            $ctx.$pbo($($field),*, image_size, i64::from(offset));
        } else {
            let data = $reader.blob()?;
            $ctx.$blob($($field),*, data);
        }
    }};
}

#[inline(never)]
fn decode_texture_cmd(
    ctx: &mut GlContext,
    op: CmdOp,
    reader: &mut CmdReader<'_>,
) -> Result<(), DecodeError> {
    match op {
        CmdOp::TexParameteri => decode_call!(ctx, reader,
            target = reader.u32()?, pname = reader.u32()?,
            param = reader.i32()? => tex_parameteri),
        CmdOp::PixelStorei => decode_call!(ctx, reader,
            pname = reader.u32()?, param = reader.i32()? => pixel_storei),
        CmdOp::TexImage2D => decode_call!(ctx, reader,
            target = reader.u32()?, level = reader.i32()?,
            internal_format = reader.u32()?, width = reader.i32()?,
            height = reader.i32()?, format = reader.u32()?,
            ty = reader.u32()?,
            data = reader.opt_blob(FlagKind::TexImageData)? => tex_image_2d),
        CmdOp::TexSubImage2D => decode_call!(ctx, reader,
            target = reader.u32()?, level = reader.i32()?,
            x = reader.i32()?, y = reader.i32()?,
            width = reader.i32()?, height = reader.i32()?,
            format = reader.u32()?, ty = reader.u32()?,
            data = reader.blob()? => tex_sub_image_2d),
        CmdOp::TexStorage2D => decode_call!(ctx, reader,
            target = reader.u32()?, levels = reader.i32()?,
            internal_format = reader.u32()?, width = reader.i32()?,
            height = reader.i32()? => tex_storage_2d),
        CmdOp::GenerateMipmap => ctx.generate_mipmap(reader.u32()?),
        CmdOp::BindSampler => decode_call!(ctx, reader,
            unit = reader.u32()?, id = reader.u32()? => bind_sampler),
        CmdOp::SamplerParameteri => decode_call!(ctx, reader,
            sampler = reader.u32()?, pname = reader.u32()?,
            param = reader.i32()? => sampler_parameteri),
        CmdOp::CopyTexSubImage2D => decode_call!(ctx, reader,
            target = reader.u32()?, level = reader.i32()?,
            xoffset = reader.i32()?, yoffset = reader.i32()?,
            x = reader.i32()?, y = reader.i32()?,
            width = reader.i32()?, height = reader.i32()? => copy_tex_sub_image_2d),
        CmdOp::TexImage3D => decode_call!(ctx, reader,
            target = reader.u32()?, level = reader.i32()?,
            internal_format = reader.u32()?, width = reader.i32()?,
            height = reader.i32()?, depth = reader.i32()?,
            format = reader.u32()?, ty = reader.u32()?,
            data = reader.opt_blob(FlagKind::TexImage3DData)? => tex_image_3d),
        CmdOp::TexSubImage3D => decode_call!(ctx, reader,
            target = reader.u32()?, level = reader.i32()?,
            x = reader.i32()?, y = reader.i32()?, z = reader.i32()?,
            width = reader.i32()?, height = reader.i32()?, depth = reader.i32()?,
            format = reader.u32()?, ty = reader.u32()?,
            data = reader.blob()? => tex_sub_image_3d),
        CmdOp::TexStorage3D => decode_call!(ctx, reader,
            target = reader.u32()?, levels = reader.i32()?,
            internal_format = reader.u32()?, width = reader.i32()?,
            height = reader.i32()?, depth = reader.i32()? => tex_storage_3d),
        CmdOp::CompressedTexImage2D => decode_compressed!(
            ctx,
            reader,
            compressed_tex_image_2d / compressed_tex_image_2d_pbo,
            target = reader.u32()?,
            level = reader.i32()?,
            internal_format = reader.u32()?,
            width = reader.i32()?,
            height = reader.i32()?,
            border = reader.i32()?
        ),
        CmdOp::CompressedTexSubImage2D => decode_compressed!(
            ctx,
            reader,
            compressed_tex_sub_image_2d / compressed_tex_sub_image_2d_pbo,
            target = reader.u32()?,
            level = reader.i32()?,
            x = reader.i32()?,
            y = reader.i32()?,
            width = reader.i32()?,
            height = reader.i32()?,
            format = reader.u32()?
        ),
        CmdOp::CompressedTexImage3D => decode_compressed!(
            ctx,
            reader,
            compressed_tex_image_3d / compressed_tex_image_3d_pbo,
            target = reader.u32()?,
            level = reader.i32()?,
            internal_format = reader.u32()?,
            width = reader.i32()?,
            height = reader.i32()?,
            depth = reader.i32()?,
            border = reader.i32()?
        ),
        CmdOp::CompressedTexSubImage3D => decode_compressed!(
            ctx,
            reader,
            compressed_tex_sub_image_3d / compressed_tex_sub_image_3d_pbo,
            target = reader.u32()?,
            level = reader.i32()?,
            x = reader.i32()?,
            y = reader.i32()?,
            z = reader.i32()?,
            width = reader.i32()?,
            height = reader.i32()?,
            depth = reader.i32()?,
            format = reader.u32()?
        ),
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
        CmdOp::BindFramebuffer => decode_call!(ctx, reader,
            target = reader.u32()?, id = reader.u32()? => bind_framebuffer),
        CmdOp::FramebufferTexture2D => decode_call!(ctx, reader,
            target = reader.u32()?, attachment = reader.u32()?,
            textarget = reader.u32()?, texture = reader.u32()?,
            level = reader.i32()? => framebuffer_texture_2d),
        CmdOp::FramebufferRenderbuffer => decode_call!(ctx, reader,
            target = reader.u32()?, attachment = reader.u32()?,
            renderbuffer_target = reader.u32()?,
            renderbuffer = reader.u32()? => framebuffer_renderbuffer),
        CmdOp::DrawBuffers => {
            // Keep one extra so `gl.rs` sees the over-limit length and sets INVALID_VALUE.
            reader.u32s_into(MAX_MRT_OUTPUTS + 1, u32s)?;
            ctx.draw_buffers(u32s.as_slice());
        }
        CmdOp::ReadBuffer => ctx.read_buffer(reader.u32()?),
        CmdOp::BindRenderbuffer => decode_call!(ctx, reader,
            target = reader.u32()?, id = reader.u32()? => bind_renderbuffer),
        CmdOp::RenderbufferStorage => decode_call!(ctx, reader,
            target = reader.u32()?, internal_format = reader.u32()?,
            width = reader.i32()?, height = reader.i32()? => renderbuffer_storage),
        CmdOp::BlitFramebuffer => decode_call!(ctx, reader,
            src_x0 = reader.i32()?, src_y0 = reader.i32()?,
            src_x1 = reader.i32()?, src_y1 = reader.i32()?,
            dst_x0 = reader.i32()?, dst_y0 = reader.i32()?,
            dst_x1 = reader.i32()?, dst_y1 = reader.i32()?,
            mask = reader.u32()?, filter = reader.u32()? => blit_framebuffer),
        CmdOp::ClearBufferfv => {
            let buffer = reader.u32()?;
            let drawbuffer = reader.u32()?;
            reader.f32s_into(floats)?;
            ctx.clear_bufferfv(buffer, drawbuffer, floats.as_slice());
        }
        CmdOp::FramebufferTextureLayer => decode_call!(ctx, reader,
            target = reader.u32()?, attachment = reader.u32()?,
            texture = reader.u32()?, level = reader.i32()?,
            layer = reader.i32()? => framebuffer_texture_layer),
        CmdOp::RenderbufferStorageMultisample => decode_call!(ctx, reader,
            target = reader.u32()?, samples = reader.i32()?,
            internal_format = reader.u32()?, width = reader.i32()?,
            height = reader.i32()? => renderbuffer_storage_multisample),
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
        CmdOp::DepthRange => decode_call!(ctx, reader,
            near = reader.f32()?, far = reader.f32()? => depth_range),
        CmdOp::ClearColor => decode_call!(ctx, reader,
            red = reader.f32()?, green = reader.f32()?,
            blue = reader.f32()?, alpha = reader.f32()? => clear_color),
        CmdOp::ClearDepth => ctx.clear_depth(reader.f32()?),
        CmdOp::ClearStencil => ctx.clear_stencil(reader.i32()?),
        CmdOp::BlendColor => decode_call!(ctx, reader,
            red = reader.f32()?, green = reader.f32()?,
            blue = reader.f32()?, alpha = reader.f32()? => blend_color),
        CmdOp::StencilFunc => decode_call!(ctx, reader,
            func = reader.u32()?, ref_value = reader.i32()?,
            mask = reader.u32()? => stencil_func),
        CmdOp::StencilFuncSeparate => decode_call!(ctx, reader,
            face = reader.u32()?, func = reader.u32()?,
            ref_value = reader.i32()?,
            mask = reader.u32()? => stencil_func_separate),
        CmdOp::StencilOp => decode_call!(ctx, reader,
            fail = reader.u32()?, zfail = reader.u32()?,
            zpass = reader.u32()? => stencil_op),
        CmdOp::StencilOpSeparate => decode_call!(ctx, reader,
            face = reader.u32()?, fail = reader.u32()?, zfail = reader.u32()?,
            zpass = reader.u32()? => stencil_op_separate),
        CmdOp::StencilMask => ctx.stencil_mask(reader.u32()?),
        CmdOp::StencilMaskSeparate => decode_call!(ctx, reader,
            face = reader.u32()?, mask = reader.u32()? => stencil_mask_separate),
        CmdOp::FrontFace => ctx.front_face(reader.u32()?),
        CmdOp::PolygonOffset => decode_call!(ctx, reader,
            factor = reader.f32()?, units = reader.f32()? => polygon_offset),
        CmdOp::LineWidth => ctx.line_width(reader.f32()?),
        CmdOp::BufferData => decode_call!(ctx, reader,
            target = reader.u32()?, data = reader.blob()? => buffer_data),
        CmdOp::BufferDataZeroed => decode_call!(ctx, reader,
            target = reader.u32()?,
            size = reader.u32()? as usize => buffer_data_zeroed),
        CmdOp::BufferSubData => decode_call!(ctx, reader,
            target = reader.u32()?, offset = reader.u32()? as usize,
            data = reader.blob()? => buffer_sub_data),
        CmdOp::BindBufferBase => decode_call!(ctx, reader,
            target = reader.u32()?, index = reader.u32()?,
            id = reader.u32()? => bind_buffer_base),
        CmdOp::BindBufferRange => decode_call!(ctx, reader,
            target = reader.u32()?, index = reader.u32()?, id = reader.u32()?,
            offset = reader.u32()? as usize,
            size = reader.u32()? as usize => bind_buffer_range),
        CmdOp::EnableVertexAttribArray => ctx.enable_vertex_attrib_array(reader.u32()?),
        CmdOp::DisableVertexAttribArray => ctx.disable_vertex_attrib_array(reader.u32()?),
        CmdOp::VertexAttribPointer => decode_call!(ctx, reader,
            location = reader.u32()?, size = reader.i32()?, ty = reader.u32()?,
            normalized = reader.flag(FlagKind::Normalized)?,
            stride = reader.i32()?, offset = reader.u32()? as usize
            => vertex_attrib_pointer),
        CmdOp::VertexAttribIPointer => decode_call!(ctx, reader,
            location = reader.u32()?, size = reader.i32()?, ty = reader.u32()?,
            stride = reader.i32()?,
            offset = reader.u32()? as usize => vertex_attrib_i_pointer),
        CmdOp::VertexAttribDivisor => decode_call!(ctx, reader,
            location = reader.u32()?,
            divisor = reader.u32()? => vertex_attrib_divisor),
        CmdOp::VertexAttrib4f => decode_call!(ctx, reader,
            location = reader.u32()?, x = reader.f32()?, y = reader.f32()?,
            z = reader.f32()?, w = reader.f32()? => vertex_attrib_4f),
        CmdOp::UniformBlockBinding => decode_call!(ctx, reader,
            program = reader.u32()?, block = reader.u32()?,
            binding = reader.u32()? => uniform_block_binding),
        CmdOp::CopyBufferSubData => decode_call!(ctx, reader,
            read_target = reader.u32()?, write_target = reader.u32()?,
            read_offset = reader.u32()? as usize,
            write_offset = reader.u32()? as usize,
            size = reader.u32()? as usize => copy_buffer_sub_data),
        CmdOp::BindTransformFeedback => decode_call!(ctx, reader,
            target = reader.u32()?, id = reader.u32()? => bind_transform_feedback),
        CmdOp::BeginTransformFeedback => ctx.begin_transform_feedback(reader.u32()?),
        CmdOp::EndTransformFeedback => ctx.end_transform_feedback(),
        CmdOp::PauseTransformFeedback => ctx.pause_transform_feedback(),
        CmdOp::ResumeTransformFeedback => ctx.resume_transform_feedback(),
        CmdOp::SampleCoverage => decode_call!(ctx, reader,
            value = reader.f32()?,
            invert = reader.u32()? != 0 => sample_coverage),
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
