// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compressed texture uploads for the S3TC, sRGB S3TC, and RGTC extensions.

use super::prelude::*;

/// Inline block bytes or a WebGL 2 `PIXEL_UNPACK_BUFFER` range.
#[derive(Clone, Copy)]
enum CompressedInput<'a> {
    Direct(&'a [u8]),
    Pbo { image_size: i32, offset: i64 },
}

impl GlContext {
    /// Resolves a 2D/cube compressed target and its bound texture, or sets the GL error.
    fn compressed_target_2d(&mut self, target_gl: u32) -> Option<(usize, TextureTarget, u32)> {
        let Some((face, expected)) = self.resolve_face(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return None;
        };
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        match self.textures.get(&id) {
            Some(tex) if tex.target == expected => Some((face, expected, id)),
            _ => {
                self.set_error(constants::INVALID_OPERATION);
                None
            }
        }
    }

    /// Resolves a 3D or 2D-array compressed target and its bound texture.
    fn compressed_target_3d(&mut self, target_gl: u32) -> Option<(TextureTarget, u32)> {
        let expected = match target_gl {
            constants::TEXTURE_2D_ARRAY => TextureTarget::Tex2DArray,
            constants::TEXTURE_3D => TextureTarget::Tex3D,
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return None;
            }
        };
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        match self.textures.get(&id) {
            Some(tex) if tex.target == expected => Some((expected, id)),
            _ => {
                self.set_error(constants::INVALID_OPERATION);
                None
            }
        }
    }

    /// Returns the enabled compressed format, or sets `INVALID_ENUM`.
    fn compressed_format_or_error(&mut self, fmt: u32) -> Option<CompressedFormat> {
        if !format_validation::is_compressed_format_enabled(&self.enabled_extensions, fmt) {
            self.set_error(constants::INVALID_ENUM);
            return None;
        }
        match CompressedFormat::from_gl(fmt) {
            Some(cf) => Some(cf),
            None => {
                self.set_error(constants::INVALID_ENUM);
                None
            }
        }
    }

    /// Validates a compressed PBO upload range and returns its byte range.
    fn compressed_pbo_range(&mut self, image_size: i32, offset: i64) -> Option<(usize, usize)> {
        if self.api != GlApi::WebGl2 || self.bound_pixel_unpack_buffer == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        if self.buffer_is_tf_bound(self.bound_pixel_unpack_buffer) {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        if image_size < 0 {
            self.set_error(constants::INVALID_VALUE);
            return None;
        }
        let Ok(start) = usize::try_from(offset) else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        let Some(end) = start.checked_add(image_size as usize) else {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        };
        let pbo_len = self
            .buffers
            .get(&self.bound_pixel_unpack_buffer)
            .map_or(0, |buf| buf.data.len());
        if end > pbo_len {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        Some((start, end))
    }

    /// Resolves inline or PBO compressed bytes, enforcing the PBO binding rules.
    fn resolve_compressed_input<'a>(
        &mut self,
        input: CompressedInput<'a>,
    ) -> Option<(Option<Vec<u8>>, &'a [u8])> {
        match input {
            CompressedInput::Direct(data) => {
                if self.api == GlApi::WebGl2 && self.bound_pixel_unpack_buffer != 0 {
                    self.set_error(constants::INVALID_OPERATION);
                    return None;
                }
                Some((None, data))
            }
            CompressedInput::Pbo { image_size, offset } => {
                let (start, end) = self.compressed_pbo_range(image_size, offset)?;
                let bytes = self
                    .buffers
                    .get(&self.bound_pixel_unpack_buffer)
                    .map_or_else(Vec::new, |buf| buf.data[start..end].to_vec());
                Some((Some(bytes), &[]))
            }
        }
    }

    /// Enforces the block multiple rules for a compressed level of `(w, h)`.
    fn validate_compressed_block_dims(&self, level: i32, w: u32, h: u32) -> Result<(), u32> {
        if level == 0 {
            if !w.is_multiple_of(4) || !h.is_multiple_of(4) {
                return Err(constants::INVALID_OPERATION);
            }
            return Ok(());
        }
        if w > 0 && h > 0 {
            let shift = level as u32;
            let Some(base_w) = w.checked_shl(shift) else {
                return Err(constants::INVALID_VALUE);
            };
            let Some(base_h) = h.checked_shl(shift) else {
                return Err(constants::INVALID_VALUE);
            };
            if self.api == GlApi::WebGl1 && (!base_w.is_power_of_two() || !base_h.is_power_of_two())
            {
                return Err(constants::INVALID_VALUE);
            }
            if !base_w.is_multiple_of(4) || !base_h.is_multiple_of(4) {
                return Err(constants::INVALID_OPERATION);
            }
        }
        Ok(())
    }

    /// `glCompressedTexImage2D` with inline block bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        border: i32,
        data: &[u8],
    ) {
        self.compressed_tex_image_2d_impl(
            target_gl,
            level,
            internal_fmt,
            width,
            height,
            border,
            CompressedInput::Direct(data),
        );
    }

    /// `glCompressedTexImage2D` reading block bytes from the bound PBO.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_image_2d_pbo(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        border: i32,
        image_size: i32,
        offset: i64,
    ) {
        self.compressed_tex_image_2d_impl(
            target_gl,
            level,
            internal_fmt,
            width,
            height,
            border,
            CompressedInput::Pbo { image_size, offset },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn compressed_tex_image_2d_impl(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        border: i32,
        input: CompressedInput<'_>,
    ) {
        if self.lost() {
            return;
        }
        let Some((face, expected, id)) = self.compressed_target_2d(target_gl) else {
            return;
        };
        if self.texture_is_immutable(id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some(cf) = self.compressed_format_or_error(internal_fmt) else {
            return;
        };
        let Some((pbo_bytes, direct)) = self.resolve_compressed_input(input) else {
            return;
        };
        let data: &[u8] = pbo_bytes.as_deref().unwrap_or(direct);
        if border != 0 || level < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let (w, h) = (width as u32, height as u32);
        if expected == TextureTarget::CubeMap && w != h {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let max_size = if expected == TextureTarget::CubeMap {
            self.max_cube_side()
        } else {
            self.max_allocatable_side()
        };
        if level as usize >= max_mip_levels(max_size) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let level_max = max_size >> (level as u32);
        if w > level_max || h > level_max {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if cf.expected_bytes(w, h, 1) != Some(data.len()) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if let Err(code) = self.validate_compressed_block_dims(level, w, h) {
            self.set_error(code);
            return;
        }
        let level_index = level as usize;
        let (old, old_total) = {
            let Some(tex) = self.textures.get(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            (tex.level_bytes(face, level_index), tex.byte_size())
        };
        let Some(new) = cf.expected_bytes(w, h, 1) else {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        };
        if !self.fits_after_eviction(old, new, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        {
            let Some(tex) = self.textures.get_mut(&id) else {
                return;
            };
            tex.upload_compressed_2d(face, level_index, w, h, cf, data);
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        self.set_texture_level_zero(id, level_index, false);
        self.refresh_framebuffers_using_texture_image(id, face, level_index, usize::MAX);
    }

    /// `glCompressedTexSubImage2D` with inline block bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_sub_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        data: &[u8],
    ) {
        self.compressed_tex_sub_image_2d_impl(
            target_gl,
            level,
            x,
            y,
            width,
            height,
            format,
            CompressedInput::Direct(data),
        );
    }

    /// `glCompressedTexSubImage2D` reading block bytes from the bound PBO.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_sub_image_2d_pbo(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        image_size: i32,
        offset: i64,
    ) {
        self.compressed_tex_sub_image_2d_impl(
            target_gl,
            level,
            x,
            y,
            width,
            height,
            format,
            CompressedInput::Pbo { image_size, offset },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn compressed_tex_sub_image_2d_impl(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        input: CompressedInput<'_>,
    ) {
        if self.lost() {
            return;
        }
        let Some((face, _, id)) = self.compressed_target_2d(target_gl) else {
            return;
        };
        let Some(cf) = self.compressed_format_or_error(format) else {
            return;
        };
        let Some((pbo_bytes, direct)) = self.resolve_compressed_input(input) else {
            return;
        };
        let data: &[u8] = pbo_bytes.as_deref().unwrap_or(direct);
        if level < 0 || x < 0 || y < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let level_index = level as usize;
        let Some((existing_fmt, level_w, level_h)) = self.textures.get(&id).and_then(|tex| {
            let fmt = tex.level_format(face, level_index)?;
            let (w, h) = tex.level_dims(face, level_index)?;
            Some((fmt, w, h))
        }) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let TexFormat::Compressed(existing_cf) = existing_fmt else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        if existing_cf != cf {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let (x_u, y_u, w_u, h_u) = (x as u32, y as u32, width as u32, height as u32);
        let Some(end_x) = x_u.checked_add(w_u) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        let Some(end_y) = y_u.checked_add(h_u) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        if end_x > level_w || end_y > level_h {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if cf.expected_bytes(w_u, h_u, 1) != Some(data.len()) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if !x_u.is_multiple_of(4) || !y_u.is_multiple_of(4) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if (!w_u.is_multiple_of(4) && end_x != level_w)
            || (!h_u.is_multiple_of(4) && end_y != level_h)
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        {
            let Some(tex) = self.textures.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            tex.sub_update_compressed_2d(face, level_index, x_u, y_u, w_u, h_u, data);
        }
        self.set_texture_level_zero(id, level_index, false);
        self.refresh_framebuffers_using_texture_image(id, face, level_index, usize::MAX);
    }

    /// `glCompressedTexImage3D` for a 2D array with inline block bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_image_3d(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        border: i32,
        data: &[u8],
    ) {
        self.compressed_tex_image_3d_impl(
            target_gl,
            level,
            internal_fmt,
            width,
            height,
            depth,
            border,
            CompressedInput::Direct(data),
        );
    }

    /// `glCompressedTexImage3D` reading block bytes from the bound PBO.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_image_3d_pbo(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        border: i32,
        image_size: i32,
        offset: i64,
    ) {
        self.compressed_tex_image_3d_impl(
            target_gl,
            level,
            internal_fmt,
            width,
            height,
            depth,
            border,
            CompressedInput::Pbo { image_size, offset },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn compressed_tex_image_3d_impl(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        border: i32,
        input: CompressedInput<'_>,
    ) {
        if self.lost() {
            return;
        }
        let Some((target, id)) = self.compressed_target_3d(target_gl) else {
            return;
        };
        if self.texture_is_immutable(id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some(cf) = self.compressed_format_or_error(internal_fmt) else {
            return;
        };
        if target == TextureTarget::Tex3D {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some((pbo_bytes, direct)) = self.resolve_compressed_input(input) else {
            return;
        };
        let data: &[u8] = pbo_bytes.as_deref().unwrap_or(direct);
        if border != 0 || level < 0 || width < 0 || height < 0 || depth < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let (w, h, d) = (width as u32, height as u32, depth as u32);
        if d > MAX_ARRAY_TEXTURE_LAYERS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let max_size = self.max_allocatable_side();
        if level as usize >= max_mip_levels(max_size) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let level_max = max_size >> (level as u32);
        if w > level_max || h > level_max {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if cf.expected_bytes(w, h, d) != Some(data.len()) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if let Err(code) = self.validate_compressed_block_dims(level, w, h) {
            self.set_error(code);
            return;
        }
        let level_index = level as usize;
        let (old, old_total) = {
            let Some(tex) = self.textures.get(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            (tex.level_bytes(0, level_index), tex.byte_size())
        };
        let Some(new) = cf.expected_bytes(w, h, d) else {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        };
        if !self.fits_after_eviction(old, new, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        {
            let Some(tex) = self.textures.get_mut(&id) else {
                return;
            };
            tex.upload_compressed_3d(level_index, w, h, d, cf, data);
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        self.set_texture_level_zero(id, level_index, false);
        self.refresh_framebuffers_using_texture_image(id, 0, level_index, usize::MAX);
    }

    /// `glCompressedTexSubImage3D` with inline block bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_sub_image_3d(
        &mut self,
        target_gl: u32,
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
        self.compressed_tex_sub_image_3d_impl(
            target_gl,
            level,
            x,
            y,
            z,
            width,
            height,
            depth,
            format,
            CompressedInput::Direct(data),
        );
    }

    /// `glCompressedTexSubImage3D` reading block bytes from the bound PBO.
    #[allow(clippy::too_many_arguments)]
    pub fn compressed_tex_sub_image_3d_pbo(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        image_size: i32,
        offset: i64,
    ) {
        self.compressed_tex_sub_image_3d_impl(
            target_gl,
            level,
            x,
            y,
            z,
            width,
            height,
            depth,
            format,
            CompressedInput::Pbo { image_size, offset },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn compressed_tex_sub_image_3d_impl(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        input: CompressedInput<'_>,
    ) {
        if self.lost() {
            return;
        }
        let Some((target, id)) = self.compressed_target_3d(target_gl) else {
            return;
        };
        let Some(cf) = self.compressed_format_or_error(format) else {
            return;
        };
        if target == TextureTarget::Tex3D {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some((pbo_bytes, direct)) = self.resolve_compressed_input(input) else {
            return;
        };
        let data: &[u8] = pbo_bytes.as_deref().unwrap_or(direct);
        if level < 0 || x < 0 || y < 0 || z < 0 || width < 0 || height < 0 || depth < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let level_index = level as usize;
        let Some((existing_fmt, level_w, level_h, level_d)) =
            self.textures.get(&id).and_then(|tex| {
                let fmt = tex.level_format(0, level_index)?;
                let (w, h) = tex.level_dims(0, level_index)?;
                Some((fmt, w, h, tex.level_depth(0, level_index)))
            })
        else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let TexFormat::Compressed(existing_cf) = existing_fmt else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        if existing_cf != cf {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let (x_u, y_u, z_u) = (x as u32, y as u32, z as u32);
        let (w_u, h_u, d_u) = (width as u32, height as u32, depth as u32);
        let Some(end_x) = x_u.checked_add(w_u) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        let Some(end_y) = y_u.checked_add(h_u) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        let Some(end_z) = z_u.checked_add(d_u) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        if end_x > level_w || end_y > level_h || end_z > level_d {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if cf.expected_bytes(w_u, h_u, d_u) != Some(data.len()) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if !x_u.is_multiple_of(4) || !y_u.is_multiple_of(4) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if (!w_u.is_multiple_of(4) && end_x != level_w)
            || (!h_u.is_multiple_of(4) && end_y != level_h)
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        {
            let Some(tex) = self.textures.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            tex.sub_update_compressed_3d(level_index, x_u, y_u, z_u, w_u, h_u, d_u, data);
        }
        self.set_texture_level_zero(id, level_index, false);
        self.refresh_framebuffers_using_texture_image(id, 0, level_index, usize::MAX);
    }
}
