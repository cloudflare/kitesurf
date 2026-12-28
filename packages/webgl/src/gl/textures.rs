// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Texture and sampler objects, uploads, copies, and mipmaps.

use super::prelude::*;

/// Maps framebuffer RGBA8 pixels onto the channel layout of `fmt` for `copyTex*`.
fn mask_copied_rgba8(bytes: &mut [u8], fmt: TexFormat) {
    if fmt == TexFormat::Alpha8 {
        // Alpha-only targets keep the source alpha and drop every color channel.
        for px in bytes.chunks_exact_mut(4) {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        }
        return;
    }
    // Per destination channel: 0 keeps, 1 zeroes, 2 forces one, 3 mirrors red.
    let (g, b, a) = match fmt {
        TexFormat::Luminance8 => (3, 3, 2),
        TexFormat::LuminanceAlpha8 => (3, 3, 0),
        TexFormat::Rgb8 | TexFormat::Srgb8 => (0, 0, 2),
        TexFormat::R8 => (1, 1, 2),
        TexFormat::Rg8 => (0, 1, 2),
        _ => return,
    };
    for px in bytes.chunks_exact_mut(4) {
        let red = px[0];
        for (slot, mode) in px[1..].iter_mut().zip([g, b, a]) {
            *slot = match mode {
                0 => *slot,
                1 => 0,
                2 => 255,
                _ => red,
            };
        }
    }
}

/// Channel count encoded by a GL internal format.
fn gl_internal_format_channels(gl_ifmt: u32, fallback: TexFormat) -> usize {
    match gl_ifmt {
        constants::R8I
        | constants::R8UI
        | constants::R16I
        | constants::R16UI
        | constants::R32I
        | constants::R32UI
        | constants::R16F
        | constants::R32F => 1,
        constants::RG8I
        | constants::RG8UI
        | constants::RG16I
        | constants::RG16UI
        | constants::RG32I
        | constants::RG32UI
        | constants::RG16F
        | constants::RG32F => 2,
        constants::RGB8I
        | constants::RGB8UI
        | constants::RGB16I
        | constants::RGB16UI
        | constants::RGB32I
        | constants::RGB32UI
        | constants::RGB16F
        | constants::RGB32F
        | constants::R11F_G11F_B10F
        | constants::RGB9_E5 => 3,
        constants::RGB10_A2UI
        | constants::RGBA8I
        | constants::RGBA8UI
        | constants::RGBA16I
        | constants::RGBA16UI
        | constants::RGBA32I
        | constants::RGBA32UI
        | constants::RGBA16F
        | constants::RGBA32F => 4,
        _ => fallback.channels().min(4),
    }
}

/// Masks copied f32 channels to the destination's channel layout; integer lanes keep
/// `f32::from_bits(1)` for opaque alpha and zero bits for absent channels.
fn mask_copied_rgba32f(values: &mut [f32], channels: usize, integer: bool) {
    let zero = if integer { f32::from_bits(0) } else { 0.0 };
    let one = if integer { f32::from_bits(1) } else { 1.0 };
    for px in values.chunks_exact_mut(4) {
        match channels {
            1 => {
                px[1] = zero;
                px[2] = zero;
                px[3] = one;
            }
            2 => {
                px[2] = zero;
                px[3] = one;
            }
            3 => {
                px[3] = one;
            }
            _ => {}
        }
    }
}

/// Client bytes one texel occupies for a `format`/`ty` pair, matching the decoder's layout.
fn client_texel_bytes(format: u32, ty: TexDataType) -> usize {
    let comps = match format {
        constants::ALPHA
        | constants::LUMINANCE
        | constants::DEPTH_COMPONENT
        | constants::DEPTH_STENCIL
        | constants::RED
        | constants::RED_INTEGER => 1,
        constants::LUMINANCE_ALPHA | constants::RG | constants::RG_INTEGER => 2,
        constants::RGB | constants::RGB_INTEGER | constants::SRGB_EXT => 3,
        _ => 4,
    };
    let (comp_bytes, packed) = match ty {
        TexDataType::UnsignedByte | TexDataType::Byte => (1usize, false),
        TexDataType::UnsignedShort | TexDataType::Short | TexDataType::HalfFloat => (2, false),
        TexDataType::Float
        | TexDataType::UnsignedInt
        | TexDataType::Int
        | TexDataType::UnsignedInt248 => (4, false),
        TexDataType::UnsignedShort565
        | TexDataType::UnsignedShort4444
        | TexDataType::UnsignedShort5551 => (2, true),
        TexDataType::UnsignedInt2101010Rev
        | TexDataType::UnsignedInt10F11F11FRev
        | TexDataType::UnsignedInt5999Rev => (4, true),
        TexDataType::Float32UnsignedInt248Rev => (8, true),
    };
    if format == constants::DEPTH_STENCIL && ty == TexDataType::UnsignedInt248 {
        return 4;
    }
    if packed {
        comp_bytes
    } else {
        comps * comp_bytes
    }
}

/// True when `format`/`dtype` decode into compact normalized `U8` texels.
fn compact_u8_float_decodes(format: u32, dtype: TexDataType) -> bool {
    dtype == TexDataType::UnsignedByte
        && matches!(
            format,
            constants::RGBA | constants::RGB | constants::SRGB_EXT | constants::SRGB_ALPHA_EXT
        )
}

/// Client bytes needed for a full upload, or `None` when unpack skip or row bounds overflow.
fn required_unpack_bytes(
    width: u32,
    height: u32,
    depth: u32,
    format: u32,
    ty: TexDataType,
    unpack: &UnpackParams,
    is_3d: bool,
) -> Option<usize> {
    let texel_bytes = client_texel_bytes(format, ty);
    let row_texels = if unpack.row_length > 0 {
        unpack.row_length
    } else {
        width as usize
    };
    let row_bytes = row_texels.saturating_mul(texel_bytes);
    let alignment = unpack.alignment.max(1);
    // A page-chosen row length can overflow here, and a wrapped stride would pass the size check.
    let stride = row_bytes.div_ceil(alignment).checked_mul(alignment)?;
    let (image_height, skip_images) = if is_3d {
        (unpack.image_height as usize, unpack.skip_images as usize)
    } else {
        (0, 0)
    };
    if unpack.skip_pixels.saturating_add(width as usize) > row_texels {
        return None;
    }
    let image_rows = if image_height > 0 {
        image_height
    } else {
        height as usize
    };
    if is_3d && unpack.skip_rows.saturating_add(height as usize) > image_rows {
        return None;
    }
    let image_stride = stride.saturating_mul(image_rows);
    let last_image = skip_images.saturating_add(depth as usize).saturating_sub(1);
    let last_row = unpack
        .skip_rows
        .saturating_add((height as usize).saturating_sub(1));
    Some(
        last_image
            .saturating_mul(image_stride)
            .saturating_add(last_row.saturating_mul(stride))
            .saturating_add(unpack.skip_pixels.saturating_mul(texel_bytes))
            .saturating_add((width as usize).saturating_mul(texel_bytes)),
    )
}

/// Clipped source rect of a copy and its destination origin inside the texture level.
struct CopyRect {
    sx: i32,
    sy: i32,
    width: i32,
    height: i32,
    dst_x: u32,
    dst_y: u32,
}

/// Per-texel size the decoder allocates for `fmt` on a copied level.
fn decoder_texel_bytes(fmt: TexFormat) -> usize {
    match fmt {
        TexFormat::R32F => 4,
        TexFormat::Rg32F => 8,
        f if f.stores_f16() => 8,
        f if f.is_u8_integer() => 4,
        f if f.is_float() || f.is_integer() => 16,
        _ => 4,
    }
}

impl GlContext {
    pub(super) fn active_unit_index(&self) -> usize {
        (self.active_texture.saturating_sub(constants::TEXTURE0) as usize)
            .min(MAX_TEXTURE_UNITS - 1)
    }

    /// Texture bound to `target_gl` on the active unit; each GL target keeps its own slot.
    pub(super) fn bound_texture_for(&self, target_gl: u32) -> u32 {
        let unit = self.active_unit_index();
        match target_gl {
            constants::TEXTURE_CUBE_MAP
            | constants::TEXTURE_CUBE_MAP_POSITIVE_X
            | constants::TEXTURE_CUBE_MAP_NEGATIVE_X
            | constants::TEXTURE_CUBE_MAP_POSITIVE_Y
            | constants::TEXTURE_CUBE_MAP_NEGATIVE_Y
            | constants::TEXTURE_CUBE_MAP_POSITIVE_Z
            | constants::TEXTURE_CUBE_MAP_NEGATIVE_Z => self.bound_textures_cube[unit],
            constants::TEXTURE_2D_ARRAY => self.bound_textures_array[unit],
            constants::TEXTURE_3D => self.bound_textures_3d[unit],
            _ => self.bound_textures[unit],
        }
    }

    /// Binding a draw's sampler target selects on `unit`; each target has its own slot.
    pub(super) fn sampler_binding(&self, target: TextureTarget, unit: usize) -> u32 {
        match target {
            TextureTarget::CubeMap => self.bound_textures_cube[unit],
            TextureTarget::Tex2DArray => self.bound_textures_array[unit],
            TextureTarget::Tex3D => self.bound_textures_3d[unit],
            TextureTarget::Tex2D => self.bound_textures[unit],
        }
    }

    /// Texture bound to `target` on the active unit, or `0` when the slot holds another kind.
    pub(super) fn texture_binding(&self, target: TextureTarget) -> u32 {
        let id = self.sampler_binding(target, self.active_unit_index());
        if id != 0 && self.textures.get(&id).is_some_and(|t| t.target == target) {
            id
        } else {
            0
        }
    }

    /// True for the four texture targets WebGL 2 binds with `glBindTexture`.
    pub(super) fn is_texture_target(target_gl: u32) -> bool {
        matches!(
            target_gl,
            constants::TEXTURE_2D
                | constants::TEXTURE_CUBE_MAP
                | constants::TEXTURE_2D_ARRAY
                | constants::TEXTURE_3D
        )
    }

    /// Validates `level` and texture dimensions against per-level and target limits.
    pub(super) fn validate_tex_dims(
        &self,
        target: TextureTarget,
        level: i32,
        width: i32,
        height: i32,
        depth: i32,
    ) -> bool {
        if level < 0 || width < 0 || height < 0 || depth < 0 {
            return false;
        }
        let max_size = match target {
            TextureTarget::Tex2D | TextureTarget::Tex2DArray => self.max_allocatable_side(),
            TextureTarget::CubeMap => self.max_cube_side(),
            TextureTarget::Tex3D => self.max_allocatable_3d_side(),
        };
        let max_levels = (u32::BITS - max_size.leading_zeros()) as i32;
        if level >= max_levels {
            return false;
        }
        let max_at_level = max_size >> (level as u32);
        if width as u32 > max_at_level || height as u32 > max_at_level {
            return false;
        }
        if target == TextureTarget::CubeMap && width != height {
            return false;
        }
        if target == TextureTarget::Tex3D && depth as u32 > max_at_level {
            return false;
        }
        if target == TextureTarget::Tex2DArray && depth as u32 > MAX_ARRAY_TEXTURE_LAYERS {
            return false;
        }
        // WebGL 1 forbids non-power-of-two dimensions above level 0.
        if self.api == GlApi::WebGl1
            && level > 0
            && (width > 0 || height > 0)
            && (!(width as u32).is_power_of_two() || !(height as u32).is_power_of_two())
        {
            return false;
        }
        true
    }

    /// True when `pname` is read-only or not available in this context's API version.
    pub(super) fn reject_texture_parameter(&mut self, pname: u32) -> bool {
        if (self.api == GlApi::WebGl1 && is_webgl2_only_texture_pname(pname))
            || matches!(
                pname,
                constants::TEXTURE_IMMUTABLE_FORMAT | constants::TEXTURE_IMMUTABLE_LEVELS
            )
            || (pname == constants::TEXTURE_MAX_ANISOTROPY_EXT
                && !self.enabled_extensions.ext_texture_filter_anisotropic)
        {
            self.set_error(constants::INVALID_ENUM);
            return true;
        }
        false
    }

    #[optimize(size)]
    pub fn create_texture(&mut self) -> u32 {
        let bytes = size_of::<Texture>() + TEXTURE_ZERO_ENTRY_BYTES;
        if self.object_limit_reached() || !self.reserve_entry(bytes) {
            return 0;
        }
        let id = self.alloc_id();
        let mut texture = Texture::new(TextureTarget::Tex2D);
        texture.sampler = SamplerState::gl_default();
        self.textures.insert(id, texture);
        self.texture_zero_levels.insert(id, 0u64);
        id
    }

    #[optimize(size)]
    pub fn delete_texture(&mut self, id: u32) {
        // Flush dirty FBO planes into the texture before it disappears.
        let affected: Vec<u32> = self
            .framebuffers
            .keys()
            .copied()
            .filter(|fbo_id| self.fbo_uses_texture(*fbo_id, id))
            .collect();
        for &fbo_id in &affected {
            self.sync_framebuffer(fbo_id);
        }
        let removed = self.textures.remove(&id).map_or(0, |t| texture_bytes(&t));
        let zero_entry = if self.texture_zero_levels.remove(&id).is_some() {
            TEXTURE_ZERO_ENTRY_BYTES
        } else {
            0
        };
        self.adjust_memory(removed.saturating_add(zero_entry), 0);
        for slots in [
            &mut self.bound_textures,
            &mut self.bound_textures_cube,
            &mut self.bound_textures_array,
            &mut self.bound_textures_3d,
        ] {
            for slot in slots.iter_mut() {
                if *slot == id {
                    *slot = 0;
                }
            }
        }
        for fbo in self.framebuffers.values_mut() {
            for att in &mut fbo.colors {
                if matches!(att, Some(Attachment::Texture { id: t, .. }) if *t == id) {
                    *att = None;
                }
            }
            if matches!(fbo.depth, Some(Attachment::Texture { id: t, .. }) if t == id) {
                fbo.depth = None;
            }
            if matches!(fbo.stencil, Some(Attachment::Texture { id: t, .. }) if t == id) {
                fbo.stencil = None;
            }
        }
        for fbo_id in affected {
            self.refresh_after_attachment_change(fbo_id);
        }
    }

    pub fn active_texture(&mut self, unit_gl: u32) {
        if !(constants::TEXTURE0..constants::TEXTURE0 + MAX_TEXTURE_UNITS as u32).contains(&unit_gl)
        {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        self.active_texture = unit_gl;
    }

    pub fn bind_texture(&mut self, target_gl: u32, id: u32) {
        if !Self::is_texture_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let expected = Self::texture_target_of(target_gl);
        if id != 0 {
            let Some(texture) = self.textures.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if texture.ever_bound && texture.target != expected {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            if !texture.ever_bound {
                texture.target = expected;
                texture.ever_bound = true;
            }
        }
        let unit = self.active_unit_index();
        match target_gl {
            constants::TEXTURE_CUBE_MAP => self.bound_textures_cube[unit] = id,
            constants::TEXTURE_2D_ARRAY => self.bound_textures_array[unit] = id,
            constants::TEXTURE_3D => self.bound_textures_3d[unit] = id,
            _ => self.bound_textures[unit] = id,
        }
    }

    /// `TextureTarget` a bind target selects.
    pub(super) fn texture_target_of(target_gl: u32) -> TextureTarget {
        match target_gl {
            constants::TEXTURE_CUBE_MAP => TextureTarget::CubeMap,
            constants::TEXTURE_2D_ARRAY => TextureTarget::Tex2DArray,
            constants::TEXTURE_3D => TextureTarget::Tex3D,
            _ => TextureTarget::Tex2D,
        }
    }

    /// Validates a texture parameter target and pname, returning the bound texture id.
    fn texture_param_target(&mut self, target_gl: u32, pname: u32) -> Option<u32> {
        if !Self::is_texture_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return None;
        }
        if self.reject_texture_parameter(pname) {
            return None;
        }
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        Some(id)
    }

    /// Bound texture `id` when it holds `expected`, or `None` with the GL error set.
    fn require_texture_target(&mut self, id: u32, expected: TextureTarget) -> Option<u32> {
        let matches = self.textures.get(&id).is_some_and(|t| t.target == expected);
        if !matches {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        Some(id)
    }

    /// Bound, target-matching, non-immutable texture for an in-place level write.
    fn bound_mutable_texture(&mut self, target_gl: u32, expected: TextureTarget) -> Option<u32> {
        let id = self.bound_texture_for(target_gl);
        let usable = id != 0
            && !self.texture_is_immutable(id)
            && self.textures.get(&id).is_some_and(|t| t.target == expected);
        if !usable {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        Some(id)
    }

    /// `resolve_face` plus the `INVALID_ENUM` report for an unsupported target.
    fn resolve_face_checked(&mut self, target_gl: u32) -> Option<(usize, TextureTarget)> {
        let resolved = self.resolve_face(target_gl);
        if resolved.is_none() {
            self.set_error(constants::INVALID_ENUM);
        }
        resolved
    }

    /// True when WebGL 2 forbids this upload while a PBO is bound; reports the error.
    fn reject_bound_pbo(&mut self) -> bool {
        if self.api == GlApi::WebGl2 && self.bound_pixel_unpack_buffer != 0 {
            self.set_error(constants::INVALID_OPERATION);
            return true;
        }
        false
    }

    /// True when WebGL 2 forbids a volume upload under flip-Y or premultiply-alpha.
    fn reject_unpack_flags(&mut self) -> bool {
        if self.api == GlApi::WebGl2 && (self.unpack.flip_y || self.unpack.premultiply_alpha) {
            self.set_error(constants::INVALID_OPERATION);
            return true;
        }
        false
    }

    /// Reports `code` and returns false when a format validation failed.
    fn check_format_result(&mut self, result: Result<(), u32>) -> bool {
        match result {
            Ok(()) => true,
            Err(code) => {
                self.set_error(code);
                false
            }
        }
    }

    /// Flushes every framebuffer attached to `tex_id` into the texture.
    fn sync_texture_fbos(&mut self, tex_id: u32) {
        for fbo_id in self.framebuffers_using_texture(tex_id) {
            self.sync_framebuffer(fbo_id);
        }
    }

    /// `(current total, extra)` retained bytes a level write on `tex_id` adds.
    fn level_write_extra(&self, id: u32, face: usize, level: usize) -> Option<(usize, usize)> {
        let tex = self.textures.get(&id)?;
        Some((tex.byte_size(), tex.level_writable_extra_bytes(face, level)))
    }

    /// Extra bytes a write adds when it promotes a compact U8 float level to F32.
    fn compact_u8_promotion_extra(
        &self,
        id: u32,
        face: usize,
        level: usize,
        decodes_compact_u8: bool,
    ) -> usize {
        if decodes_compact_u8 {
            return 0;
        }
        match self.textures.get(&id) {
            Some(tex) if tex.level_is_compact_u8_float(face, level) => {
                tex.level_bytes(face, level).saturating_mul(3)
            }
            _ => 0,
        }
    }

    /// Runs a level upload on `tex_id`, reporting any failure as `INVALID_VALUE`.
    fn store_level_upload<E>(
        &mut self,
        tex_id: u32,
        upload: impl FnOnce(&mut Texture) -> Result<(), E>,
    ) {
        let Some(tex) = self.textures.get_mut(&tex_id) else {
            return;
        };
        if upload(tex).is_err() {
            self.set_error(constants::INVALID_VALUE);
        }
    }

    /// A non-negative pixel-store count, or `None` with `INVALID_VALUE` set.
    fn nonneg_count(&mut self, param: i32) -> Option<usize> {
        if param < 0 {
            self.set_error(constants::INVALID_VALUE);
            return None;
        }
        Some(param as usize)
    }

    pub fn tex_parameteri(&mut self, target_gl: u32, pname: u32, param: i32) {
        let Some(id) = self.texture_param_target(target_gl, pname) else {
            return;
        };
        // GLES 3.0 rejects negative base and max mip levels with `INVALID_VALUE`.
        if matches!(
            pname,
            constants::TEXTURE_BASE_LEVEL | constants::TEXTURE_MAX_LEVEL
        ) && param < 0
        {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let result = {
            let Some(tex) = self.textures.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            apply_sampler_param(&mut tex.sampler, pname, param)
        };
        if let Err(code) = result {
            self.set_error(code);
        }
    }

    /// `glTexParameterf`; float LOD and anisotropy parameters keep their fractional value,
    /// while integer pnames round to the nearest integer per GLES 3.0 §3.8.7.
    pub fn tex_parameterf(&mut self, target_gl: u32, pname: u32, param: f32) {
        if !matches!(
            pname,
            constants::TEXTURE_MIN_LOD
                | constants::TEXTURE_MAX_LOD
                | constants::TEXTURE_MAX_ANISOTROPY_EXT
        ) {
            self.tex_parameteri(target_gl, pname, param.round() as i32);
            return;
        }
        let Some(id) = self.texture_param_target(target_gl, pname) else {
            return;
        };
        let result = {
            let Some(tex) = self.textures.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            match pname {
                constants::TEXTURE_MIN_LOD => {
                    tex.sampler.min_lod = param;
                    Ok(())
                }
                constants::TEXTURE_MAX_LOD => {
                    tex.sampler.max_lod = param;
                    Ok(())
                }
                _ => set_max_anisotropy(&mut tex.sampler, param),
            }
        };
        if let Err(code) = result {
            self.set_error(code);
        }
    }

    pub fn pixel_storei(&mut self, pname: u32, param: i32) {
        // Every `UNPACK_*`/`PACK_*` counter is a non-negative count.
        let is_counter = matches!(
            pname,
            constants::UNPACK_ROW_LENGTH
                | constants::UNPACK_SKIP_PIXELS
                | constants::UNPACK_SKIP_ROWS
                | constants::UNPACK_IMAGE_HEIGHT
                | constants::UNPACK_SKIP_IMAGES
                | constants::PACK_ROW_LENGTH
                | constants::PACK_SKIP_PIXELS
                | constants::PACK_SKIP_ROWS
        );
        if is_counter {
            let Some(value) = self.nonneg_count(param) else {
                return;
            };
            match pname {
                constants::UNPACK_ROW_LENGTH => self.unpack.row_length = value,
                constants::UNPACK_SKIP_PIXELS => self.unpack.skip_pixels = value,
                constants::UNPACK_SKIP_ROWS => self.unpack.skip_rows = value,
                constants::UNPACK_IMAGE_HEIGHT => self.unpack.image_height = value as u32,
                constants::UNPACK_SKIP_IMAGES => self.unpack.skip_images = value as u32,
                constants::PACK_ROW_LENGTH => self.pack_row_length = value,
                constants::PACK_SKIP_PIXELS => self.pack_skip_pixels = value,
                _ => self.pack_skip_rows = value,
            }
            return;
        }
        match pname {
            constants::UNPACK_ALIGNMENT | constants::PACK_ALIGNMENT => {
                if !matches!(param, 1 | 2 | 4 | 8) {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                if pname == constants::UNPACK_ALIGNMENT {
                    self.unpack.alignment = param as usize;
                } else {
                    self.pack_alignment = param as usize;
                }
            }
            constants::UNPACK_FLIP_Y_WEBGL => self.unpack.flip_y = param != 0,
            constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL => {
                self.unpack.premultiply_alpha = param != 0;
            }
            constants::UNPACK_COLORSPACE_CONVERSION_WEBGL => {
                if param != constants::NONE as i32
                    && param != constants::BROWSER_DEFAULT_WEBGL as i32
                {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                self.unpack_colorspace = param as u32;
            }
            _ => self.set_error(constants::INVALID_ENUM),
        }
    }

    pub(super) fn resolve_face(&self, target_gl: u32) -> Option<(usize, TextureTarget)> {
        match target_gl {
            constants::TEXTURE_2D => Some((0, TextureTarget::Tex2D)),
            constants::TEXTURE_CUBE_MAP_POSITIVE_X..=constants::TEXTURE_CUBE_MAP_NEGATIVE_Z => {
                let face = (target_gl - constants::TEXTURE_CUBE_MAP_POSITIVE_X) as usize;
                Some((face, TextureTarget::CubeMap))
            }
            _ => None,
        }
    }

    /// Bytes of the bound `PIXEL_UNPACK_BUFFER` from `offset` to the end, or `None` with the
    /// GL error WebGL 2 assigns to an invalid PBO upload.
    fn pbo_upload_bytes(&mut self, offset: i64) -> Option<Vec<u8>> {
        if self.api != GlApi::WebGl2 || self.bound_pixel_unpack_buffer == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        if self.buffer_is_tf_bound(self.bound_pixel_unpack_buffer) {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        if offset < 0 {
            self.set_error(constants::INVALID_VALUE);
            return None;
        }
        if self.unpack.flip_y || self.unpack.premultiply_alpha {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        let at = usize::try_from(offset).ok();
        let bytes = at.and_then(|at| {
            self.buffers
                .get(&self.bound_pixel_unpack_buffer)
                .filter(|buf| at <= buf.data.len())
                .map(|buf| buf.data[at..].to_vec())
        });
        if bytes.is_none() {
            self.set_error(constants::INVALID_OPERATION);
        }
        bytes
    }

    /// Runs `upload` with the bound `PIXEL_UNPACK_BUFFER` bytes from `offset` and restores the
    /// binding afterwards; an unusable PBO sets the GL error and skips `upload`.
    fn with_pbo_bytes(&mut self, offset: i64, upload: impl FnOnce(&mut Self, &[u8])) {
        if self.lost() {
            return;
        }
        let Some(bytes) = self.pbo_upload_bytes(offset) else {
            return;
        };
        let pbo = self.bound_pixel_unpack_buffer;
        self.bound_pixel_unpack_buffer = 0;
        upload(self, &bytes);
        self.bound_pixel_unpack_buffer = pbo;
    }

    /// `texImage2D` reading pixel bytes from the bound `PIXEL_UNPACK_BUFFER` at `offset`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_2d_pbo(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        offset: i64,
    ) {
        self.with_pbo_bytes(offset, |ctx, bytes| {
            let data = Some(bytes);
            ctx.tex_image_2d(
                target_gl,
                level,
                internal_fmt,
                width,
                height,
                format,
                ty,
                data,
            );
        });
    }

    /// `texSubImage2D` reading pixel bytes from the bound `PIXEL_UNPACK_BUFFER` at `offset`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_2d_pbo(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        offset: i64,
    ) {
        self.with_pbo_bytes(offset, |ctx, bytes| {
            ctx.tex_sub_image_2d(target_gl, level, x, y, width, height, format, ty, bytes);
        });
    }

    /// `texImage3D` reading pixel bytes from the bound `PIXEL_UNPACK_BUFFER` at `offset`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_3d_pbo(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        offset: i64,
    ) {
        self.with_pbo_bytes(offset, |ctx, bytes| {
            let data = Some(bytes);
            ctx.tex_image_3d(
                target_gl,
                level,
                internal_fmt,
                width,
                height,
                depth,
                format,
                ty,
                data,
            );
        });
    }

    /// `texSubImage3D` reading pixel bytes from the bound `PIXEL_UNPACK_BUFFER` at `offset`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_3d_pbo(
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
        ty: u32,
        offset: i64,
    ) {
        self.with_pbo_bytes(offset, |ctx, bytes| {
            ctx.tex_sub_image_3d(
                target_gl, level, x, y, z, width, height, depth, format, ty, bytes,
            );
        });
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn tex_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
    ) {
        self.tex_image_2d_impl(
            target_gl,
            level,
            internal_fmt,
            width,
            height,
            format,
            ty,
            data,
            false,
        );
    }

    /// `texImage2D` from compact normalized byte data for an `RGBA32F`/`RGB32F` target.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tex_image_2d_compact_u8_float(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        format: u32,
        gl_ty: u32,
        bytes: &[u8],
    ) {
        self.tex_image_2d_impl(
            target_gl,
            level,
            internal_fmt,
            width,
            height,
            format,
            gl_ty,
            Some(bytes),
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    #[optimize(size)]
    fn tex_image_2d_impl(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
        compact_u8_float: bool,
    ) {
        if self.lost() || self.reject_bound_pbo() {
            return;
        }
        if level < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some((face, target)) = self.resolve_face_checked(target_gl) else {
            return;
        };
        if self.api == GlApi::WebGl1
            && matches!(
                format,
                constants::DEPTH_COMPONENT | constants::DEPTH_STENCIL
            )
            && (target_gl != constants::TEXTURE_2D || level != 0 || data.is_some())
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if !self.validate_tex_dims(target, level, width, height, 1) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let checked = format_validation::validate_tex_image_format(
            self.api,
            &self.enabled_extensions,
            internal_fmt,
            format,
            ty,
        );
        if !self.check_format_result(checked) {
            return;
        }
        let Some(id) = self.bound_mutable_texture(target_gl, target) else {
            return;
        };
        self.upload_level_image(
            id,
            face,
            target,
            level,
            internal_fmt,
            width as u32,
            height as u32,
            1,
            format,
            ty,
            data,
            compact_u8_float,
            false,
            true,
        );
    }

    /// Sizes, allocates, and installs one validated texture level.
    #[allow(clippy::too_many_arguments)]
    fn upload_level_image(
        &mut self,
        id: u32,
        face: usize,
        target: TextureTarget,
        level: i32,
        internal_fmt: u32,
        width: u32,
        height: u32,
        depth: u32,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
        compact_u8_float: bool,
        is_3d: bool,
        flush_before_size: bool,
    ) {
        let fmt = internal_tex_format(internal_fmt, format);
        let parsed = match TexDataType::from_gl(ty) {
            Some(dtype) => dtype,
            // Depth uploads allocate float storage; their texels arrive via `upload_depth_f32`.
            None if fmt.is_depth()
                && matches!(ty, constants::UNSIGNED_SHORT | constants::UNSIGNED_INT) =>
            {
                TexDataType::Float
            }
            None => {
                self.set_error(constants::INVALID_ENUM);
                return;
            }
        };
        let dtype = if compact_u8_float {
            TexDataType::UnsignedByte
        } else {
            parsed
        };
        let level_index = level as usize;
        if let Some(bytes) = data {
            if width > 0 && height > 0 && depth > 0 {
                let required =
                    required_unpack_bytes(width, height, depth, format, dtype, &self.unpack, is_3d);
                if required.is_none_or(|need| bytes.len() < need) {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
            }
        }
        if flush_before_size {
            self.sync_texture_fbos(id);
        }
        // `balanced` trades a giant upload for a smaller one under pressure instead of
        // failing; the box-downsampled buffer replaces `data` and its dimensions.
        let downscaled = if is_3d {
            None
        } else {
            self.pressure_downscale(width, height, level, format, ty, fmt, dtype, data)
        };
        let (width, height, data) = match &downscaled {
            Some((dw, dh, bytes)) => (*dw, *dh, Some(bytes.as_slice())),
            None => (width, height, data),
        };
        let (old, old_total) = {
            let Some(tex) = self.textures.get(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            (tex.level_bytes(face, level_index), tex.byte_size())
        };
        // Pre-check the exact stored byte delta so an oversized upload never allocates. The
        // decoder packs narrow formats, so the budget charges the real packed size.
        let new = if compact_u8_float || (data.is_none() && fmt == TexFormat::Rgba32F) {
            Self::volume_bytes(width, height, depth, 4)
        } else {
            Texture::estimate_stored_bytes(width, height, depth, fmt, format, dtype)
        };
        // Depth decodes through four floats per texel before it packs.
        let decode_bytes = if fmt.is_depth() && data.is_some() {
            Self::volume_bytes(width, height, depth, 16)
        } else {
            0
        };
        // The decoded floats live beside everything already stored, so they share its budget.
        if (decode_bytes > 0 && !self.fits_after_eviction(0, decode_bytes, None))
            || !self.fits_after_eviction(old, new, None)
        {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        if !flush_before_size {
            self.sync_texture_fbos(id);
        }
        let unpack = self.unpack;
        let uploaded = {
            let Some(tex) = self.textures.get_mut(&id) else {
                return;
            };
            if is_3d {
                tex.upload_3d(
                    level_index,
                    width,
                    height,
                    depth,
                    fmt,
                    format,
                    dtype,
                    data,
                    unpack,
                )
            } else {
                tex.upload_2d_src(
                    face,
                    level_index,
                    width,
                    height,
                    fmt,
                    format,
                    dtype,
                    data,
                    unpack,
                )
            }
        };
        if let Err(code) = uploaded {
            self.set_error(code);
            return;
        }
        if let Some(tex) = self.textures.get_mut(&id) {
            tex.set_level_gl_format(face, level_index, internal_fmt, ty);
            if (data.is_none() || compact_u8_float)
                && !format_validation::gl_internal_format_has_alpha(internal_fmt)
            {
                tex.set_level_opaque_alpha(face, level_index);
            }
        }
        // Repack large opaque diffuse levels after the upload so the retained-byte delta
        // charges the 2 B/texel copy, not the pre-pack estimate.
        if !is_3d && self.quality.rgb565_diffuse {
            if let Some(tex) = self.textures.get_mut(&id) {
                tex.pack_rgb565_diffuse();
            }
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        // A redefined level replaces any attached FBO's shadow, so rebuild from the texture.
        if is_3d || data.is_some() || target == TextureTarget::Tex2D {
            self.set_texture_level_zero(id, level_index, data.is_none());
        }
        self.refresh_framebuffers_using_texture_image(id, face, level_index, usize::MAX);
    }

    /// Box-downsamples a large plain RGBA8 upload while texture memory is over
    /// `quality.pressure_downscale_bytes`, until `max(w, h) <= 512`. Returns the new
    /// dimensions and buffer, or `None` when no downscale is warranted.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn pressure_downscale(
        &self,
        width: u32,
        height: u32,
        level: i32,
        format: u32,
        ty: u32,
        fmt: TexFormat,
        dtype: TexDataType,
        data: Option<&[u8]>,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let limit = self.quality.pressure_downscale_bytes;
        if limit == 0 || level != 0 || (width <= 512 && height <= 512) {
            return None;
        }
        if format != constants::RGBA || ty != constants::UNSIGNED_BYTE {
            return None;
        }
        let unpack = self.unpack;
        if unpack.row_length != 0 || unpack.skip_pixels != 0 || unpack.skip_rows != 0 {
            return None;
        }
        let src = data?;
        let needed = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || src.len() < needed {
            return None;
        }
        let est = Texture::estimate_stored_bytes(width, height, 1, fmt, format, dtype);
        if self.memory_used_bytes().saturating_add(est) <= limit {
            return None;
        }
        Some(box_downsample_rgba(width, height, src))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        data: &[u8],
    ) {
        self.tex_sub_image_2d_impl(
            target_gl, level, x, y, width, height, format, ty, data, false,
        );
    }

    /// `texSubImage2D` from compact normalized byte data for an `RGBA32F`/`RGB32F` level.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tex_sub_image_2d_compact_u8_float(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        gl_ty: u32,
        bytes: &[u8],
    ) {
        self.tex_sub_image_2d_impl(
            target_gl, level, x, y, width, height, format, gl_ty, bytes, true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn tex_sub_image_2d_impl(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        data: &[u8],
        compact_u8_float: bool,
    ) {
        if self.lost() || self.reject_bound_pbo() {
            return;
        }
        if level < 0 || x < 0 || y < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some((face, expected)) = self.resolve_face_checked(target_gl) else {
            return;
        };
        if self.api == GlApi::WebGl1
            && matches!(
                format,
                constants::DEPTH_COMPONENT | constants::DEPTH_STENCIL
            )
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some(id) = self.require_texture_target(id, expected) else {
            return;
        };
        self.apply_sub_image(
            id,
            face,
            level,
            x as u32,
            y as u32,
            0,
            width as u32,
            height as u32,
            1,
            format,
            ty,
            data,
            compact_u8_float,
            false,
        );
    }

    /// Applies one validated sub-image write and charges the retained byte delta.
    #[allow(clippy::too_many_arguments)]
    fn apply_sub_image(
        &mut self,
        id: u32,
        face: usize,
        level: i32,
        x: u32,
        y: u32,
        z: u32,
        width: u32,
        height: u32,
        depth: u32,
        format: u32,
        ty: u32,
        data: &[u8],
        compact_u8_float: bool,
        is_3d: bool,
    ) {
        let Some(parsed_dtype) = TexDataType::from_gl(ty) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        let dtype = if compact_u8_float {
            TexDataType::UnsignedByte
        } else {
            parsed_dtype
        };
        let level_index = level as usize;
        let (internal, lvl_ifmt, lvl_ty) = {
            let Some(tex) = self.textures.get(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            let (lvl_ifmt, lvl_ty) = tex.level_gl_format(face, level_index).unwrap_or((0, 0));
            let internal = tex
                .level_format(face, level_index)
                .unwrap_or(TexFormat::Rgba8);
            (internal, lvl_ifmt, lvl_ty)
        };
        if internal.is_compressed() {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let checked = format_validation::validate_level_upload_format(
            self.api,
            &self.enabled_extensions,
            lvl_ifmt,
            lvl_ty,
            format,
            ty,
            false,
        );
        if !self.check_format_result(checked) {
            return;
        }
        // The decoded sub-image is transient; charge the decoder's real per-texel rate.
        let per_texel = Texture::storage_bytes_per_texel(internal, format, dtype);
        let transient = Self::volume_bytes(width, height, depth, per_texel);
        if transient > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        // Flush dirty shadow planes first so the sub-image is not reverted by a later upload.
        self.sync_texture_fbos(id);
        // A partial write expands a packed level to 4 B/texel RGBA, and a non-byte write
        // promotes a compact U8 float level to F32; refuse both before either allocates.
        let decodes_compact_u8 = compact_u8_float_decodes(format, dtype);
        let Some((old_total, extra)) = self.level_write_extra(id, face, level_index) else {
            return;
        };
        let extra = extra.saturating_add(self.compact_u8_promotion_extra(
            id,
            face,
            level_index,
            decodes_compact_u8,
        ));
        if !self.fits_after_eviction(0, extra, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let unpack = self.unpack;
        let written = if is_3d {
            let Some(tex) = self.textures.get_mut(&id) else {
                return;
            };
            tex.sub_image_3d(
                level_index,
                x,
                y,
                z,
                width,
                height,
                depth,
                format,
                dtype,
                data,
                unpack,
            )
        } else {
            self.write_sub_image_2d(
                id,
                face,
                level_index,
                x,
                y,
                width,
                height,
                format,
                dtype,
                data,
                unpack,
            )
        };
        if let Err(code) = written {
            self.set_error(code);
            return;
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        self.set_texture_level_zero(id, level_index, false);
        // Re-hydrate attached FBO shadows from the patched texture so a partial draw keeps it.
        self.refresh_framebuffers_using_texture_image(id, face, level_index, usize::MAX);
    }

    /// Writes a 2D sub-image, taking the full-level RGBA8 fast paths when they apply.
    #[allow(clippy::too_many_arguments)]
    fn write_sub_image_2d(
        &mut self,
        id: u32,
        face: usize,
        level: usize,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        format: u32,
        dtype: TexDataType,
        data: &[u8],
        unpack: UnpackParams,
    ) -> Result<(), u32> {
        let row_bytes = (width as usize).saturating_mul(4);
        let needed = row_bytes.saturating_mul(height as usize);
        let plain_rgba8 = x == 0
            && y == 0
            && format == constants::RGBA
            && dtype == TexDataType::UnsignedByte
            && !unpack.premultiply_alpha
            && unpack.row_length == 0
            && unpack.skip_pixels == 0
            && unpack.skip_rows == 0
            && row_bytes.is_multiple_of(unpack.alignment.max(1))
            && data.len() >= needed;
        let level_replaceable = plain_rgba8
            && self.textures.get(&id).is_some_and(|tex| {
                tex.level_dims(face, level) == Some((width, height))
                    && tex.level_format(face, level) == Some(TexFormat::Rgba8)
                    && !tex.is_float
                    && tex.level_bytes(face, level)
                        == (width as usize)
                            .saturating_mul(height as usize)
                            .saturating_mul(4)
            });
        let replace_storage = level_replaceable
            && !unpack.flip_y
            && !self.texture_is_immutable(id)
            && self.textures.get(&id).is_some_and(|tex| {
                tex.target == TextureTarget::Tex2D
                    && face == 0
                    && level == 0
                    && tex.mip_count() == 1
            });
        let Some(tex) = self.textures.get_mut(&id) else {
            return Ok(());
        };
        if replace_storage {
            tex.upload_2d_rgba8_reuse(width, height, TexFormat::Rgba8, &data[..needed]);
            Ok(())
        } else if level_replaceable && unpack.flip_y {
            tex.upload_2d_flipped(face, level, width, height, &data[..needed]);
            Ok(())
        } else {
            // `sub_image_2d_src` fails only before its first write, so a rejected update
            // leaves the texture untouched and the old copy-then-swap rollback is unneeded.
            tex.sub_image_2d_src(
                face, level, x, y, width, height, format, dtype, data, unpack,
            )
        }
    }

    #[optimize(size)]
    pub fn tex_storage_2d(
        &mut self,
        target_gl: u32,
        levels: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
    ) {
        self.tex_storage_impl(target_gl, levels, internal_fmt, width, height, 1, false);
    }

    /// `glTexStorage3D` for `TEXTURE_3D` and `TEXTURE_2D_ARRAY`.
    pub fn tex_storage_3d(
        &mut self,
        target_gl: u32,
        levels: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
    ) {
        self.tex_storage_impl(target_gl, levels, internal_fmt, width, height, depth, true);
    }

    /// `glTexStorage2D`/`glTexStorage3D` for the immutable-storage texture targets.
    #[allow(clippy::too_many_arguments)]
    fn tex_storage_impl(
        &mut self,
        target_gl: u32,
        levels: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        is_3d: bool,
    ) {
        if self.lost() {
            return;
        }
        if levels <= 0 || width <= 0 || height <= 0 || (is_3d && depth <= 0) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let (w, h, d) = (width as u32, height as u32, depth.max(1) as u32);
        let (target, faces, max_size) = if is_3d {
            let target = match target_gl {
                constants::TEXTURE_3D => TextureTarget::Tex3D,
                constants::TEXTURE_2D_ARRAY => TextureTarget::Tex2DArray,
                _ => {
                    self.set_error(constants::INVALID_ENUM);
                    return;
                }
            };
            let max_size = if target == TextureTarget::Tex2DArray {
                self.max_allocatable_side()
            } else {
                self.max_allocatable_3d_side()
            };
            (target, 1usize, max_size)
        } else {
            match target_gl {
                constants::TEXTURE_2D => {
                    (TextureTarget::Tex2D, 1usize, self.max_allocatable_side())
                }
                constants::TEXTURE_CUBE_MAP => {
                    if width != height {
                        self.set_error(constants::INVALID_VALUE);
                        return;
                    }
                    (TextureTarget::CubeMap, 6usize, self.max_cube_side())
                }
                _ => {
                    self.set_error(constants::INVALID_ENUM);
                    return;
                }
            }
        };
        if !format_validation::is_valid_tex_storage_internal_format_for(
            &self.enabled_extensions,
            internal_fmt,
        ) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let is_array = target == TextureTarget::Tex2DArray;
        if CompressedFormat::from_gl(internal_fmt).is_some()
            && (target == TextureTarget::Tex3D || !w.is_multiple_of(4) || !h.is_multiple_of(4))
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // A 2D array's layer count is not a mip dimension and is capped at 256 layers.
        if w > max_size
            || h > max_size
            || (target == TextureTarget::Tex3D && d > max_size)
            || (is_array && d > MAX_ARRAY_TEXTURE_LAYERS)
        {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let max_levels = if target == TextureTarget::Tex3D {
            max_mip_levels(w.max(h).max(d))
        } else {
            max_mip_levels(w.max(h))
        };
        let Some(id) = self.bound_mutable_texture(target_gl, target) else {
            return;
        };
        // Validate the level count before any loop over it, so a huge value cannot spin.
        if levels as usize > max_levels {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let fmt = internal_tex_format(internal_fmt, constants::RGBA);
        let new =
            Self::storage_level_bytes(levels, w, h, d, fmt, faces, target == TextureTarget::Tex3D);
        // Flush pending draws into this texture before its storage is reallocated.
        if !is_3d {
            self.sync_texture_fbos(id);
        }
        let old = self.textures.get(&id).map_or(0, Texture::byte_size);
        let fits = if is_3d {
            self.memory_used_bytes()
                .saturating_sub(old)
                .saturating_add(new)
                <= self.max_memory_bytes
        } else {
            self.fits_after_eviction(old, new, None)
        };
        if !fits {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        if is_3d {
            self.sync_texture_fbos(id);
        }
        let allocated = {
            let Some(tex) = self.textures.get_mut(&id) else {
                return;
            };
            if is_3d {
                tex.storage_3d(levels as u32, fmt, w, h, d)
            } else {
                tex.allocate_storage_fmt(levels as u32, w, h, fmt)
            }
        };
        if let Err(code) = allocated {
            self.set_error(code);
            return;
        }
        let opaque = !format_validation::gl_internal_format_has_alpha(internal_fmt);
        if let Some(tex) = self.textures.get_mut(&id) {
            for face in 0..faces {
                for level in 0..levels as usize {
                    tex.set_level_gl_format(face, level, internal_fmt, 0);
                    if opaque {
                        tex.set_level_opaque_alpha(face, level);
                    }
                }
            }
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old, new_total);
        self.set_texture_zero_levels(id, levels as usize, true);
        self.mark_texture_immutable(id);
        // Rebuild any FBO attached to the reallocated texture from its new levels.
        self.refresh_framebuffers_using_texture(id);
    }

    /// Sum of the packed per-level allocation for every mip and face of a storage request.
    #[allow(clippy::too_many_arguments)]
    fn storage_level_bytes(
        levels: i32,
        w: u32,
        h: u32,
        d: u32,
        fmt: TexFormat,
        faces: usize,
        halve_depth: bool,
    ) -> usize {
        let mut new = 0usize;
        let (mut lw, mut lh, mut ld) = (w, h, d);
        for _ in 0..levels {
            new = new.saturating_add(Texture::estimate_storage_level_bytes(lw, lh, ld, fmt));
            lw = (lw / 2).max(1);
            lh = (lh / 2).max(1);
            // Only a 3D texture halves depth; an array keeps every layer at every level.
            if halve_depth {
                ld = (ld / 2).max(1);
            }
        }
        new.saturating_mul(faces)
    }

    /// Bytes one volume of `width x height x depth` texels needs at `bytes_per_texel`.
    pub(super) fn volume_bytes(
        width: u32,
        height: u32,
        depth: u32,
        bytes_per_texel: usize,
    ) -> usize {
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(depth as usize)
            .saturating_mul(bytes_per_texel)
    }

    /// Resolves a 3D/2D-array upload target and its bound texture, or sets the GL error.
    pub(super) fn volume_target(&mut self, target_gl: u32) -> Option<u32> {
        let expected = match target_gl {
            constants::TEXTURE_3D => TextureTarget::Tex3D,
            constants::TEXTURE_2D_ARRAY => TextureTarget::Tex2DArray,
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
            Some(tex) if tex.target == expected => Some(id),
            _ => {
                self.set_error(constants::INVALID_OPERATION);
                None
            }
        }
    }

    /// `glTexImage3D` for `TEXTURE_3D` and `TEXTURE_2D_ARRAY`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_3d(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
    ) {
        self.tex_image_3d_impl(
            target_gl,
            level,
            internal_fmt,
            width,
            height,
            depth,
            format,
            ty,
            data,
            false,
        );
    }

    /// `texImage3D` from compact normalized byte data for an `RGBA32F`/`RGB32F` target.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tex_image_3d_compact_u8_float(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        gl_ty: u32,
        bytes: &[u8],
    ) {
        self.tex_image_3d_impl(
            target_gl,
            level,
            internal_fmt,
            width,
            height,
            depth,
            format,
            gl_ty,
            Some(bytes),
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    #[optimize(size)]
    fn tex_image_3d_impl(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        data: Option<&[u8]>,
        compact_u8_float: bool,
    ) {
        if self.lost() || self.reject_bound_pbo() {
            return;
        }
        if data.is_some() && self.reject_unpack_flags() {
            return;
        }
        if level < 0 || width < 0 || height < 0 || depth < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(id) = self.volume_target(target_gl) else {
            return;
        };
        if self.texture_is_immutable(id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let target = Self::texture_target_of(target_gl);
        if !self.validate_tex_dims(target, level, width, height, depth) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let checked = format_validation::validate_tex_image_format(
            self.api,
            &self.enabled_extensions,
            internal_fmt,
            format,
            ty,
        );
        if !self.check_format_result(checked) {
            return;
        }
        self.upload_level_image(
            id,
            0,
            target,
            level,
            internal_fmt,
            width as u32,
            height as u32,
            depth as u32,
            format,
            ty,
            data,
            compact_u8_float,
            true,
            false,
        );
    }

    /// `glTexSubImage3D` for `TEXTURE_3D` and `TEXTURE_2D_ARRAY`.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_3d(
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
        ty: u32,
        data: &[u8],
    ) {
        self.tex_sub_image_3d_impl(
            target_gl, level, x, y, z, width, height, depth, format, ty, data, false,
        );
    }

    /// `texSubImage3D` from compact normalized byte data for an `RGBA32F`/`RGB32F` level.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tex_sub_image_3d_compact_u8_float(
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
        gl_ty: u32,
        bytes: &[u8],
    ) {
        self.tex_sub_image_3d_impl(
            target_gl, level, x, y, z, width, height, depth, format, gl_ty, bytes, true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    #[optimize(size)]
    fn tex_sub_image_3d_impl(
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
        ty: u32,
        data: &[u8],
        compact_u8_float: bool,
    ) {
        if self.lost() || self.reject_bound_pbo() || self.reject_unpack_flags() {
            return;
        }
        if level < 0 || x < 0 || y < 0 || z < 0 || width < 0 || height < 0 || depth < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(id) = self.volume_target(target_gl) else {
            return;
        };
        self.apply_sub_image(
            id,
            0,
            level,
            x as u32,
            y as u32,
            z as u32,
            width as u32,
            height as u32,
            depth as u32,
            format,
            ty,
            data,
            compact_u8_float,
            true,
        );
    }

    /// `glCopyTexSubImage3D`: copies a read-framebuffer rectangle into one layer.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_sub_image_3d(
        &mut self,
        target_gl: u32,
        level: i32,
        xoffset: i32,
        yoffset: i32,
        zoffset: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        self.copy_tex_sub_image_impl(
            target_gl, level, xoffset, yoffset, zoffset, x, y, width, height, true,
        );
    }

    /// `glCopyTexSubImage2D`/`glCopyTexSubImage3D`: copies a read-framebuffer rectangle into
    /// a sub-rectangle of one level, addressing a layer for the volume targets.
    #[allow(clippy::too_many_arguments)]
    fn copy_tex_sub_image_impl(
        &mut self,
        target_gl: u32,
        level: i32,
        xoffset: i32,
        yoffset: i32,
        zoffset: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        layered: bool,
    ) {
        if self.lost() {
            return;
        }
        if level < 0
            || xoffset < 0
            || yoffset < 0
            || width < 0
            || height < 0
            || (layered && zoffset < 0)
        {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let (face, id) = if layered {
            let Some(id) = self.volume_target(target_gl) else {
                return;
            };
            (0, id)
        } else {
            let Some((face, expected)) = self.resolve_face_checked(target_gl) else {
                return;
            };
            let id = self.bound_texture_for(target_gl);
            if id == 0 {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            let Some(id) = self.require_texture_target(id, expected) else {
                return;
            };
            (face, id)
        };
        let level_index = level as usize;
        if self
            .textures
            .get(&id)
            .and_then(|tex| tex.level_format(face, level_index))
            .is_some_and(TexFormat::is_compressed)
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // Flush pending draws into this texture before patching its level.
        self.sync_texture_fbos(id);
        let Some((read_id, read_plane)) = self.begin_read_copy() else {
            return;
        };
        if let Some(dst_gl_ifmt) = self.destination_level_gl_internal_format(id, face, level_index)
        {
            // WebGL 1 has no depth-component copy destination.
            if !layered
                && self.api == GlApi::WebGl1
                && matches!(
                    dst_gl_ifmt,
                    constants::DEPTH_COMPONENT | constants::DEPTH_STENCIL
                )
            {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            if !self.check_copy_source_format(read_id, read_plane, dst_gl_ifmt) {
                return;
            }
        }
        let layer = if layered { zoffset as usize } else { face };
        if self.read_fbo_has_texture_attachment(id, level_index, layer, layered) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let (dst_w, dst_h, dst_d) = {
            let Some(tex) = self.textures.get(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if !tex.has_level(face, level_index) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            let (w, h) = tex.level_dims(face, level_index).unwrap_or((0, 0));
            let depth = if layered {
                tex.level_depth(face, level_index)
            } else {
                u32::MAX
            };
            (w, h, depth)
        };
        if (xoffset as u64) + (width as u64) > dst_w as u64
            || (yoffset as u64) + (height as u64) > dst_h as u64
            || zoffset as u64 >= dst_d as u64
        {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        // The decoder allocates 4 B/texel for R32F and 8-bit integers, 8 B/texel for Rg32F/F16
        // and 16 B/texel for remaining float/integer levels.
        let per_texel = self.level_decoder_texel_bytes(id, face, level_index);
        if Self::volume_bytes(width as u32, height as u32, 1, per_texel) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        // A partial write expands a packed level to 4 B/texel RGBA, so refuse the promotion
        // before it allocates and charge the retained delta after it lands.
        let Some((old_total, extra)) = self.level_write_extra(id, face, level_index) else {
            return;
        };
        if self.memory_bytes.saturating_add(extra) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let Some(rect) = self.clip_copy_rect(read_id, x, y, width, height, xoffset, yoffset) else {
            return;
        };
        let z = if layered { zoffset as u32 } else { 0 };
        self.apply_copied_sub_image(
            id,
            face,
            level_index,
            z,
            layered,
            &rect,
            read_id,
            read_plane,
            old_total,
        );
    }

    /// Read framebuffer `(id, color plane)` for a copy, or sets the GL error.
    fn begin_read_copy(&mut self) -> Option<(u32, usize)> {
        if self.framebuffer_status_bound(self.bound_read_fbo) != constants::FRAMEBUFFER_COMPLETE {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return None;
        }
        let read_id = self.bound_read_fbo;
        let plane = self.require_read_plane(read_id)?;
        Some((read_id, plane))
    }

    /// Validates the read framebuffer's color format against a destination internal format.
    fn check_copy_source_format(&mut self, read_id: u32, read_plane: usize, dst_ifmt: u32) -> bool {
        let Some(src_ifmt) = self.read_fbo_color_gl_internal_format(read_id, read_plane) else {
            return true;
        };
        let checked =
            format_validation::validate_copy_tex_image_format(self.api, src_ifmt, dst_ifmt);
        self.check_format_result(checked)
    }

    /// Decoder bytes per texel for a level, defaulting to 4 when it has no storage.
    fn level_decoder_texel_bytes(&self, id: u32, face: usize, level: usize) -> usize {
        self.textures
            .get(&id)
            .and_then(|t| t.level_format(face, level))
            .map_or(4, decoder_texel_bytes)
    }

    /// Clips a copy source rect to the read framebuffer, hydrating and flushing it first.
    #[allow(clippy::too_many_arguments)]
    fn clip_copy_rect(
        &mut self,
        read_id: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        xoffset: i32,
        yoffset: i32,
    ) -> Option<CopyRect> {
        // `read_attachment_*` needs the evicted read target back before it reads pixels.
        self.ensure_fbo_hydrated(read_id);
        self.sync_framebuffer(read_id);
        let (fb_w, fb_h) = self.read_framebuffer_dims(read_id);
        let sx0 = (x as i64).max(0).min(fb_w as i64);
        let sy0 = (y as i64).max(0).min(fb_h as i64);
        let sx1 = (x as i64 + width as i64).max(0).min(fb_w as i64);
        let sy1 = (y as i64 + height as i64).max(0).min(fb_h as i64);
        if sx1 <= sx0 || sy1 <= sy0 {
            return None;
        }
        Some(CopyRect {
            sx: sx0 as i32,
            sy: sy0 as i32,
            width: (sx1 - sx0) as i32,
            height: (sy1 - sy0) as i32,
            dst_x: (xoffset as i64 + (sx0 - x as i64)) as u32,
            dst_y: (yoffset as i64 + (sy0 - y as i64)) as u32,
        })
    }

    /// Charges a completed copy's retained delta and clears the level's zero flag.
    fn finish_copy_write(
        &mut self,
        id: u32,
        level: usize,
        old_total: usize,
        written: Result<(), u32>,
    ) -> bool {
        match written {
            Ok(()) => {
                let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
                self.adjust_memory(old_total, new_total);
                self.set_texture_level_zero(id, level, false);
                true
            }
            Err(code) => {
                self.set_error(code);
                false
            }
        }
    }

    /// Writes the clipped read-framebuffer rect into a level and charges the retained delta.
    #[allow(clippy::too_many_arguments)]
    fn apply_copied_sub_image(
        &mut self,
        id: u32,
        face: usize,
        level: usize,
        z: u32,
        layered: bool,
        rect: &CopyRect,
        read_id: u32,
        read_plane: usize,
        old_total: usize,
    ) {
        let (dst_fmt, dst_gl_ifmt) = {
            let tex = self.textures.get(&id);
            (
                tex.and_then(|t| t.level_format(face, level)),
                tex.and_then(|t| t.level_gl_format(face, level))
                    .map_or(0, |(gl_fmt, _)| gl_fmt),
            )
        };
        let (clip_w, clip_h) = (rect.width as u32, rect.height as u32);
        let written = if dst_fmt.is_some_and(TexFormat::is_integer) {
            let mut floats = self.read_attachment_rgba32f(
                read_id,
                read_plane,
                rect.sx,
                rect.sy,
                rect.width,
                rect.height,
            );
            let channels =
                gl_internal_format_channels(dst_gl_ifmt, dst_fmt.unwrap_or(TexFormat::Rgba8));
            mask_copied_rgba32f(&mut floats, channels, true);
            let Some(tex) = self.textures.get_mut(&id) else {
                return;
            };
            if layered {
                tex.sub_image_integer_3d(level, rect.dst_x, rect.dst_y, z, clip_w, clip_h, &floats)
            } else {
                tex.sub_image_integer_2d(
                    face, level, rect.dst_x, rect.dst_y, clip_w, clip_h, &floats,
                )
            }
        } else if !layered && dst_fmt.is_some_and(TexFormat::is_float) {
            let mut floats = self.read_attachment_rgba32f(
                read_id,
                read_plane,
                rect.sx,
                rect.sy,
                rect.width,
                rect.height,
            );
            let channels =
                gl_internal_format_channels(dst_gl_ifmt, dst_fmt.unwrap_or(TexFormat::Rgba8));
            mask_copied_rgba32f(&mut floats, channels, false);
            let Some(tex) = self.textures.get_mut(&id) else {
                return;
            };
            tex.sub_image_integer_2d(face, level, rect.dst_x, rect.dst_y, clip_w, clip_h, &floats)
        } else {
            let mut bytes = self.read_attachment_rgba8(
                read_id,
                read_plane,
                rect.sx,
                rect.sy,
                rect.width,
                rect.height,
            );
            if let Some(dst_fmt) = dst_fmt {
                mask_copied_rgba8(&mut bytes, dst_fmt);
            }
            if layered {
                let Some(tex) = self.textures.get_mut(&id) else {
                    return;
                };
                tex.sub_image_3d(
                    level,
                    rect.dst_x,
                    rect.dst_y,
                    z,
                    clip_w,
                    clip_h,
                    1,
                    constants::RGBA,
                    TexDataType::UnsignedByte,
                    &bytes,
                    UnpackParams::default(),
                )
            } else {
                self.write_copied_rgba8(id, face, level, rect, clip_w, clip_h, bytes)
            }
        };
        let ok = self.finish_copy_write(id, level, old_total, written);
        if layered {
            if ok {
                self.refresh_framebuffers_using_texture_image(id, face, level, z as usize);
            }
        } else {
            // Keep attached FBO shadows in sync with the patched level.
            self.refresh_framebuffers_using_texture_image(id, face, level, usize::MAX);
        }
    }

    /// Writes copied RGBA8 bytes into a 2D level, reusing storage for a full-level copy.
    #[allow(clippy::too_many_arguments)]
    fn write_copied_rgba8(
        &mut self,
        id: u32,
        face: usize,
        level: usize,
        rect: &CopyRect,
        clip_w: u32,
        clip_h: u32,
        bytes: Vec<u8>,
    ) -> Result<(), u32> {
        let needed = (clip_w as usize)
            .saturating_mul(clip_h as usize)
            .saturating_mul(4);
        let replace_storage = rect.dst_x == 0
            && rect.dst_y == 0
            && rect.width > 0
            && rect.height > 0
            && bytes.len() == needed
            && !self.texture_is_immutable(id)
            && self.textures.get(&id).is_some_and(|tex| {
                tex.target == TextureTarget::Tex2D
                    && face == 0
                    && level == 0
                    && tex.mip_count() == 1
                    && !tex.is_float
                    && tex.level_dims(face, level) == Some((clip_w, clip_h))
                    && tex.level_format(face, level) == Some(TexFormat::Rgba8)
                    && tex.level_bytes(face, level) == needed
            });
        let Some(tex) = self.textures.get_mut(&id) else {
            return Ok(());
        };
        if replace_storage {
            tex.set_from_rgba8(clip_w, clip_h, bytes);
            Ok(())
        } else {
            tex.sub_image_2d_src(
                face,
                level,
                rect.dst_x,
                rect.dst_y,
                clip_w,
                clip_h,
                constants::RGBA,
                TexDataType::UnsignedByte,
                &bytes,
                UnpackParams::default(),
            )
        }
    }

    pub fn generate_mipmap(&mut self, target_gl: u32) {
        if self.lost() {
            return;
        }
        if !Self::is_texture_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // Flush pending draws into the bound base level before deriving the chain.
        self.sync_texture_attachments(id);
        let Some(tex) = self.textures.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let base = tex.effective_base_level();
        let last = tex.effective_max_level();
        if base > last {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let Some((base_width, base_height)) = tex.level_dims(0, base) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let Some(base_format) = tex.level_format(0, base) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let base_gl_ifmt = tex
            .level_gl_format(0, base)
            .map_or(0, |(gl_ifmt, _)| gl_ifmt);
        let invalid_format = base_format.is_integer()
            || base_format.is_depth()
            || base_format.is_compressed()
            || (self.api == GlApi::WebGl1 && base_format.is_srgb())
            || (self.api == GlApi::WebGl2 && base_format == TexFormat::Srgb8)
            || matches!(
                base_gl_ifmt,
                constants::RGB16F
                    | constants::RGB32F
                    | constants::RGB9_E5
                    | constants::SRGB8
                    | constants::R8_SNORM
                    | constants::RG8_SNORM
                    | constants::RGB8_SNORM
                    | constants::RGBA8_SNORM
            );
        if invalid_format {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let float_format_allowed = match base_format {
            TexFormat::Rgba32F | TexFormat::R32F | TexFormat::Rg32F => {
                self.enabled_extensions.oes_texture_float_linear
                    && ((self.api == GlApi::WebGl1 && self.enabled_extensions.oes_texture_float)
                        || self.enabled_extensions.ext_color_buffer_float)
            }
            TexFormat::Rgba16F => {
                self.enabled_extensions.ext_color_buffer_float
                    || self.enabled_extensions.ext_color_buffer_half_float
            }
            _ => true,
        };
        if !float_format_allowed {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let is_2d_or_cube = matches!(tex.target, TextureTarget::Tex2D | TextureTarget::CubeMap);
        // WebGL 1 rejects mip generation for a non-power-of-two base level.
        if self.api == GlApi::WebGl1
            && is_2d_or_cube
            && !(base_width.is_power_of_two() && base_height.is_power_of_two())
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if tex.target == TextureTarget::CubeMap {
            let expected_dims = Some((base_width, base_height));
            let expected_fmt = Some(base_format);
            let cube_complete = base_width == base_height
                && (0..6).all(|face| {
                    tex.level_dims(face, base) == expected_dims
                        && tex.level_format(face, base) == expected_fmt
                });
            if !cube_complete {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        let old_total = tex.byte_size();
        let old_overwritten = tex.existing_generated_mipmap_bytes();
        let delta = tex.estimate_mipmap_delta_bytes();
        if !self.fits_after_eviction(old_overwritten, delta, None) {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        let Some(tex) = self.textures.get_mut(&id) else {
            return;
        };
        tex.generate_mipmaps();
        if self.quality.rgb565_diffuse {
            tex.pack_rgb565_diffuse();
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        let zero_base = self.texture_level_is_zero(id, base);
        if let Some(stop) = self
            .textures
            .get(&id)
            .and_then(Texture::generated_mipmap_stop_level)
        {
            for level in (base + 1)..=stop {
                self.set_texture_level_zero(id, level, zero_base);
            }
        }
    }

    /// Reads the bound read framebuffer's read buffer as tightly packed RGBA8.
    /// Backing rect covering a logical read rect, rounded outward so no sample is lost.
    pub(super) fn backing_read(&self, x: i32, y: i32, width: i32, height: i32) -> BackingRead {
        let logical = [x, y, width, height];
        if !self.display_capped() {
            return BackingRead {
                logical,
                backing: logical,
            };
        }
        let (lw, lh) = (self.logical_width, self.logical_height);
        let (bw, bh) = (self.default_target.width, self.default_target.height);
        let x0 = Self::to_backing(x, lw, bw);
        let y0 = Self::to_backing(y, lh, bh);
        let x1 = Self::to_backing_ceil(x.saturating_add(width), lw, bw);
        let y1 = Self::to_backing_ceil(y.saturating_add(height), lh, bh);
        BackingRead {
            logical,
            backing: [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)],
        }
    }

    /// Maps one logical coordinate onto its backing pixel, rounded up.
    pub(super) fn to_backing_ceil(value: i32, logical: u32, backing: u32) -> i32 {
        if logical == 0 {
            return 0;
        }
        let scaled = i64::from(value) * i64::from(backing);
        (-((-scaled).div_euclid(i64::from(logical)))) as i32
    }

    /// Nearest-samples a covering backing read into the requested logical texels.
    pub(super) fn resample_backing_texels<T: Copy + Default>(
        &self,
        src: &[T],
        read: BackingRead,
        texel: usize,
    ) -> Vec<T> {
        let BackingRead { logical, backing } = read;
        let (x, y, width, height) = (logical[0], logical[1], logical[2], logical[3]);
        let (cols, rows) = (backing[2].max(0) as usize, backing[3].max(0) as usize);
        let (out_cols, out_rows) = (width.max(0) as usize, height.max(0) as usize);
        let mut out = vec![T::default(); out_cols * out_rows * texel];
        if cols == 0 || rows == 0 || texel == 0 {
            return out;
        }
        let (lw, lh) = (self.logical_width, self.logical_height);
        let (bw, bh) = (self.default_target.width, self.default_target.height);
        for row in 0..out_rows {
            let sy = Self::to_backing(y.saturating_add(row as i32), lh, bh) - backing[1];
            if !(0..rows as i32).contains(&sy) {
                continue;
            }
            for col in 0..out_cols {
                let sx = Self::to_backing(x.saturating_add(col as i32), lw, bw) - backing[0];
                if !(0..cols as i32).contains(&sx) {
                    continue;
                }
                let from = (sy as usize * cols + sx as usize) * texel;
                let to = (row * out_cols + col) * texel;
                if let (Some(sample), Some(slot)) =
                    (src.get(from..from + texel), out.get_mut(to..to + texel))
                {
                    slot.copy_from_slice(sample);
                }
            }
        }
        out
    }

    /// Read framebuffer `(width, height)` in the coordinate space readbacks use.
    pub(super) fn read_framebuffer_dims(&self, fbo_id: u32) -> (u32, u32) {
        if fbo_id == 0 {
            if self.display_capped() {
                (self.logical_width, self.logical_height)
            } else {
                (self.default_target.width, self.default_target.height)
            }
        } else {
            self.framebuffers
                .get(&fbo_id)
                .map_or((0, 0), |fbo| (fbo.target.width, fbo.target.height))
        }
    }

    /// Reads a read-framebuffer rect through `read`, resampling a capped backing target.
    #[allow(clippy::too_many_arguments)]
    fn read_attachment<T: Copy + Default>(
        &self,
        fbo_id: u32,
        plane: usize,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        read: impl Fn(&RenderTarget, usize, i32, i32, i32, i32) -> Vec<T>,
    ) -> Vec<T> {
        if fbo_id == 0 {
            if !self.display_capped() {
                return read(&self.default_target, plane, x, y, width, height);
            }
            let read_rect = self.backing_read(x, y, width, height);
            let [bx, by, bw, bh] = read_rect.backing;
            let src = read(&self.default_target, plane, bx, by, bw, bh);
            return self.resample_backing_texels(&src, read_rect, 4);
        }
        self.framebuffers.get(&fbo_id).map_or_else(Vec::new, |fbo| {
            read(&fbo.target, plane, x, y, width, height)
        })
    }

    pub(super) fn read_attachment_rgba8(
        &self,
        fbo_id: u32,
        plane: usize,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Vec<u8> {
        self.read_attachment(
            fbo_id,
            plane,
            x,
            y,
            width,
            height,
            |t, plane, x, y, w, h| t.read_pixels_rgba8_aligned(plane, x, y, w, h, 4),
        )
    }

    /// Reads the bound read framebuffer's read buffer as raw RGBA f32.
    #[optimize(size)]
    pub(super) fn read_attachment_rgba32f(
        &self,
        fbo_id: u32,
        plane: usize,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Vec<f32> {
        self.read_attachment(
            fbo_id,
            plane,
            x,
            y,
            width,
            height,
            |t, plane, x, y, w, h| t.read_pixels_rgba32f(plane, x, y, w, h, 4),
        )
    }

    /// Default framebuffer color internal format for `copyTex*` format validation.
    fn default_color_read_internal_format(&self) -> u32 {
        match (self.api, self.alpha) {
            (GlApi::WebGl1, true) => constants::RGBA,
            (GlApi::WebGl1, false) => constants::RGB,
            (_, true) => constants::RGBA8,
            (_, false) => constants::RGB8,
        }
    }

    /// GL internal format of a destination texture level, falling back to its stored format.
    fn destination_level_gl_internal_format(
        &self,
        id: u32,
        face: usize,
        level_index: usize,
    ) -> Option<u32> {
        let tex = self.textures.get(&id)?;
        if let Some((gl_fmt, _)) = tex.level_gl_format(face, level_index) {
            if gl_fmt != 0 {
                return Some(gl_fmt);
            }
        }
        tex.level_format(face, level_index)
            .map(format_validation::gl_internal_format_for_tex_format)
    }

    /// GL internal format of the read framebuffer's selected color attachment.
    #[optimize(size)]
    pub(super) fn read_fbo_color_gl_internal_format(
        &self,
        read_id: u32,
        read_plane: usize,
    ) -> Option<u32> {
        if read_id == 0 {
            return Some(self.default_color_read_internal_format());
        }
        let fbo = self.framebuffers.get(&read_id)?;
        match fbo.colors.get(read_plane).copied().flatten() {
            Some(Attachment::Texture {
                id, face, level, ..
            }) => {
                let tex = self.textures.get(&id)?;
                let level = level.max(0) as usize;
                let gl_ifmt = tex.level_gl_format(face, level).map_or(0, |(fmt, _)| fmt);
                if gl_ifmt != 0 {
                    return Some(gl_ifmt);
                }
                Some(
                    tex.level_format(face, level)
                        .map(format_validation::gl_internal_format_for_tex_format)
                        .unwrap_or_else(|| self.default_color_read_internal_format()),
                )
            }
            Some(Attachment::Renderbuffer { id }) => {
                self.renderbuffers.get(&id).map(|r| r.internal_fmt)
            }
            None => Some(self.default_color_read_internal_format()),
        }
    }

    /// True when `tex_id`/`level` is attached to the active read framebuffer color plane.
    pub(super) fn read_fbo_has_texture_attachment(
        &self,
        tex_id: u32,
        level: usize,
        face_or_layer: usize,
        layered: bool,
    ) -> bool {
        if self.bound_read_fbo == 0 {
            return false;
        }
        let Some(plane) = self.read_plane(self.bound_read_fbo) else {
            return false;
        };
        let Some(Attachment::Texture {
            id,
            level: att_level,
            face,
            layer,
        }) = self
            .framebuffers
            .get(&self.bound_read_fbo)
            .and_then(|fbo| fbo.colors.get(plane).copied().flatten())
        else {
            return false;
        };
        if id != tex_id || att_level.max(0) as usize != level {
            return false;
        }
        let target = self.textures.get(&tex_id).map(|t| t.target);
        match target {
            Some(TextureTarget::CubeMap) => face == face_or_layer,
            Some(TextureTarget::Tex3D | TextureTarget::Tex2DArray) => layer == face_or_layer,
            Some(TextureTarget::Tex2D) if layered => layer == face_or_layer,
            _ => true,
        }
    }

    /// `glCopyTexImage2D`: reads the read framebuffer into a texture level.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some((face, target)) = self.resolve_face_checked(target_gl) else {
            return;
        };
        if !self.validate_tex_dims(target, level, width, height, 1) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(id) = self.bound_mutable_texture(target_gl, target) else {
            return;
        };
        let Some((read_id, read_plane)) = self.begin_read_copy() else {
            return;
        };
        if !self.check_copy_source_format(read_id, read_plane, internal_fmt) {
            return;
        }
        let level_index = level as usize;
        if self.read_fbo_has_texture_attachment(id, level_index, face, false) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // Flush pending draws into this texture before its level is replaced.
        self.sync_texture_fbos(id);
        let Some(tex) = self.textures.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let fmt = internal_tex_format(internal_fmt, constants::RGBA);
        let is_float = fmt.is_float();
        let old = tex.level_bytes(face, level_index);
        let old_total = tex.byte_size();
        let texels = (width as usize).saturating_mul(height as usize);
        let new = match fmt {
            TexFormat::R32F => texels.saturating_mul(4),
            TexFormat::Rg32F => texels.saturating_mul(8),
            f if f.is_u8_integer() => texels.saturating_mul(4),
            f if f.is_integer() => texels.saturating_mul(if f.stores_f16() { 8 } else { 16 }),
            f if f.stores_f16() => texels.saturating_mul(8),
            _ => Texture::estimate_upload_bytes(width as u32, height as u32, is_float),
        };
        let used = self.memory_used_bytes();
        if used.saturating_sub(old).saturating_add(new) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        // `read_attachment_*` returns GL bottom-up rows and texture row 0 is the GL bottom row,
        // so the unflipped upload preserves orientation.
        self.ensure_fbo_hydrated(read_id);
        self.sync_framebuffer(read_id);
        let (w, h) = (width as u32, height as u32);
        if fmt.is_integer() {
            let mut floats = self.read_attachment_rgba32f(read_id, read_plane, x, y, width, height);
            let channels = gl_internal_format_channels(internal_fmt, fmt);
            mask_copied_rgba32f(&mut floats, channels, true);
            if let Some(tex) = self.textures.get_mut(&id) {
                tex.upload_integer_2d(face, level_index, w, h, fmt, &floats);
            }
        } else if fmt == TexFormat::Rgba16F {
            let mut floats = self.read_attachment_rgba32f(read_id, read_plane, x, y, width, height);
            mask_copied_rgba32f(
                &mut floats,
                gl_internal_format_channels(internal_fmt, fmt),
                false,
            );
            let mut halves = vec![0u8; floats.len().saturating_mul(2)];
            f32_to_f16_slice(&floats, &mut halves);
            self.store_level_upload(id, |tex| {
                let data = Some(halves.as_slice());
                let unpack = UnpackParams::default();
                tex.upload_2d(
                    face,
                    level_index,
                    w,
                    h,
                    TexFormat::Rgba16F,
                    TexDataType::HalfFloat,
                    data,
                    unpack,
                )
            });
        } else if matches!(fmt, TexFormat::R32F | TexFormat::Rg32F) {
            let floats = self.read_attachment_rgba32f(read_id, read_plane, x, y, width, height);
            let channels = if fmt == TexFormat::R32F { 1 } else { 2 };
            let mut bytes = Vec::with_capacity(floats.len() / 4 * channels * 4);
            for px in floats.chunks_exact(4) {
                for v in &px[..channels] {
                    bytes.extend_from_slice(&v.to_le_bytes());
                }
            }
            self.store_level_upload(id, |tex| {
                let data = Some(bytes.as_slice());
                let unpack = UnpackParams::default();
                tex.upload_2d(
                    face,
                    level_index,
                    w,
                    h,
                    fmt,
                    TexDataType::Float,
                    data,
                    unpack,
                )
            });
        } else if is_float {
            let mut floats = self.read_attachment_rgba32f(read_id, read_plane, x, y, width, height);
            mask_copied_rgba32f(
                &mut floats,
                gl_internal_format_channels(internal_fmt, fmt),
                false,
            );
            self.store_level_upload(id, |tex| {
                tex.upload_rgba32f(face, level_index, w, h, &floats)
            });
        } else {
            let mut bytes = self.read_attachment_rgba8(read_id, read_plane, x, y, width, height);
            mask_copied_rgba8(&mut bytes, fmt);
            self.store_level_upload(id, |tex| {
                let data = Some(bytes.as_slice());
                let unpack = UnpackParams::default();
                tex.upload_2d_src(
                    face,
                    level_index,
                    w,
                    h,
                    fmt,
                    constants::RGBA,
                    TexDataType::UnsignedByte,
                    data,
                    unpack,
                )
            });
        }
        if let Some(tex) = self.textures.get_mut(&id) {
            tex.set_level_gl_format(face, level_index, internal_fmt, constants::UNSIGNED_BYTE);
        }
        let new_total = self.textures.get(&id).map_or(0, Texture::byte_size);
        self.adjust_memory(old_total, new_total);
        self.set_texture_level_zero(id, level_index, false);
        self.refresh_framebuffers_using_texture_image(id, face, level_index, usize::MAX);
    }

    /// `glCopyTexSubImage2D`: reads the read framebuffer into a sub-rectangle of a level.
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_sub_image_2d(
        &mut self,
        target_gl: u32,
        level: i32,
        xoffset: i32,
        yoffset: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        self.copy_tex_sub_image_impl(
            target_gl, level, xoffset, yoffset, 0, x, y, width, height, false,
        );
    }

    pub fn create_sampler(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<SamplerState>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.samplers.insert(id, SamplerState::gl_default());
        id
    }

    pub fn delete_sampler(&mut self, id: u32) {
        if self.samplers.remove(&id).is_some() {
            self.adjust_memory(size_of::<SamplerState>(), 0);
        }
        for slot in &mut self.bound_samplers {
            if *slot == id {
                *slot = 0;
            }
        }
    }

    pub fn bind_sampler(&mut self, unit: u32, id: u32) {
        if unit as usize >= MAX_TEXTURE_UNITS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if id != 0 && !self.samplers.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        self.bound_samplers[unit as usize] = id;
    }

    pub fn sampler_parameteri(&mut self, id: u32, pname: u32, param: i32) {
        if pname == constants::TEXTURE_MAX_ANISOTROPY_EXT
            && !self.enabled_extensions.ext_texture_filter_anisotropic
        {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let result = {
            let Some(state) = self.samplers.get_mut(&id) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            apply_sampler_param(state, pname, param)
        };
        if let Err(code) = result {
            self.set_error(code);
        }
    }
}
