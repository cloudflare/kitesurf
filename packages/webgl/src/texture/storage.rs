// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use std::rc::Rc;

/// True when a 2D `texImage2D(..., null)` level defers its zero fill: it holds dimensions in
/// GL orientation with no payload yet. A detached shared level stays `y_flipped` and is not
/// deferred, so it keeps accounting for zero bytes.
fn is_deferred_level(l: &MipLevel) -> bool {
    l.width > 0 && l.height > 0 && !l.y_flipped() && l.data.byte_size() == 0
}

/// Texels held by one level across all of its images.
fn level_texels(l: &MipLevel) -> usize {
    (l.width as usize)
        .saturating_mul(l.height as usize)
        .saturating_mul(l.depth.max(1) as usize)
}

/// Bytes `zeroed_for_format` allocates for one level of `format`, which is what a deferred
/// level will allocate when it is materialized.
fn zeroed_payload_bytes(format: TexFormat, texels: usize) -> usize {
    if format.is_depth() || format == TexFormat::R32F {
        return texels.saturating_mul(4);
    }
    if format == TexFormat::Rg32F || format.stores_f16() {
        return texels.saturating_mul(8);
    }
    if format == TexFormat::Rgba32F || format.is_u8_integer() {
        return texels.saturating_mul(4);
    }
    if format.is_float() || format.is_integer() {
        return texels.saturating_mul(16);
    }
    if texels >= PACK_MIN_TEXELS {
        match format {
            TexFormat::R8 | TexFormat::Alpha8 | TexFormat::Luminance8 => return texels,
            TexFormat::Rg8 | TexFormat::LuminanceAlpha8 => return texels.saturating_mul(2),
            TexFormat::Rgb8 | TexFormat::Srgb8 => {
                return texels.saturating_mul(3).saturating_add(1);
            }
            _ => {}
        }
    }
    texels.saturating_mul(4)
}

/// Bytes a deferred level charges against the memory budget, or `0` when not deferred.
fn deferred_level_bytes(l: &MipLevel) -> usize {
    if !is_deferred_level(l) {
        return 0;
    }
    zeroed_payload_bytes(l.format, level_texels(l))
}

/// Bytes one level accounts for: a deferred level reports the zero payload it will allocate,
/// so budgets and byte totals match the eager `texImage2D(..., null)` path.
fn level_accounted_bytes(l: &MipLevel) -> usize {
    let deferred = deferred_level_bytes(l);
    if deferred > 0 {
        return deferred;
    }
    l.data.byte_size()
}

/// Empty payload in the storage variant `zeroed_for_format` allocates, so a deferred level
/// samples and reports like its zero-filled counterpart until it is materialized.
fn deferred_payload(format: TexFormat, texels: usize) -> TexelData {
    if format.is_depth() {
        return TexelData::Depth(Rc::new(Vec::new()));
    }
    if format == TexFormat::R32F {
        return TexelData::R32F(Vec::new());
    }
    if format == TexFormat::Rg32F {
        return TexelData::Rg32F(Vec::new());
    }
    if format.stores_f16() {
        return TexelData::F16(Rc::new(Vec::new()));
    }
    if format == TexFormat::Rgba32F || format.is_u8_integer() {
        return TexelData::U8(Rc::new(Vec::new()));
    }
    if format.is_float() || format.is_integer() {
        return TexelData::F32(Rc::new(Vec::new()));
    }
    if texels >= PACK_MIN_TEXELS {
        match format {
            TexFormat::R8 | TexFormat::Alpha8 | TexFormat::Luminance8 => {
                return TexelData::R8(Vec::new());
            }
            TexFormat::Rg8 | TexFormat::LuminanceAlpha8 => return TexelData::Rg8(Vec::new()),
            TexFormat::Rgb8 | TexFormat::Srgb8 => return TexelData::Rgb8(Vec::new()),
            _ => {}
        }
    }
    TexelData::U8(Rc::new(Vec::new()))
}

/// True when the level's recorded GL internal format carries an alpha channel, so a
/// materialized level must not force alpha to one.
fn level_has_alpha(l: &MipLevel) -> bool {
    match l.format {
        TexFormat::Rgba8
        | TexFormat::Srgb8Alpha8
        | TexFormat::Alpha8
        | TexFormat::LuminanceAlpha8
        | TexFormat::Rgba8I
        | TexFormat::Rgba8Ui
        | TexFormat::Rgba16I
        | TexFormat::Rgba16Ui
        | TexFormat::Rgba32I
        | TexFormat::Rgba32Ui => true,
        // `Rgb16F`, `Rgb10A2` and `Rgba8Snorm` share `Rgba16F` storage with their alpha
        // siblings, and `Rgb32F` shares `Rgba32F`, so the GL internal format decides.
        TexFormat::Rgba16F => matches!(l.gl_internal_format, 0x881A | 0x8059 | 0x8F97),
        TexFormat::Rgba32F => l.gl_internal_format == 0x8814,
        _ => false,
    }
}

/// Allocates the zero texels of a deferred level exactly as the eager `texImage2D(..., null)`
/// path stores them: `zeroed_for_format`, packed, with alpha forced opaque when the recorded
/// GL internal format has no alpha channel. Returns true when it allocated.
fn materialize_deferred(l: &mut MipLevel) -> bool {
    if !is_deferred_level(l) {
        return false;
    }
    let format = l.format;
    let (w, h, d) = (l.width, l.height, l.depth);
    let mut data = pack_decoded(zeroed_for_format(w, h, d, format), format, w, h, d);
    if !level_has_alpha(l) {
        set_opaque_alpha(&mut data, format.is_integer());
    }
    l.data = data;
    true
}

impl Texture {
    /// Creates an empty texture with `1` face (`Tex2D`) or `6` faces (`CubeMap`).
    pub fn new(target: TextureTarget) -> Self {
        let faces = match target {
            TextureTarget::CubeMap => 6,
            TextureTarget::Tex2D | TextureTarget::Tex2DArray | TextureTarget::Tex3D => 1,
        };
        Self {
            target,
            sampler: SamplerState::default(),
            is_float: false,
            ever_bound: false,
            faces: vec![Vec::new(); faces],
            immutable_levels: None,
        }
    }

    /// Total texel bytes of all faces and levels; a deferred level charges the zero payload
    /// it will allocate, so budgets match the eager path.
    pub fn byte_size(&self) -> usize {
        self.faces.iter().flatten().map(level_accounted_bytes).sum()
    }

    /// Borrows one stored mip level without copying its texels.
    pub(crate) fn level_ref(&self, face: usize, level: usize) -> Option<&MipLevel> {
        self.faces.get(face)?.get(level)
    }

    /// Records the exact GL internal format and client type a level was created with.
    pub fn set_level_gl_format(
        &mut self,
        face: usize,
        level: usize,
        gl_internal_format: u32,
        gl_type: u32,
    ) {
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            l.gl_internal_format = gl_internal_format;
            l.gl_type = gl_type;
        }
    }

    /// Exact GL `(internal_format, type)` recorded for a level, or `None` when absent.
    pub fn level_gl_format(&self, face: usize, level: usize) -> Option<(u32, u32)> {
        let l = self.faces.get(face)?.get(level)?;
        Some((l.gl_internal_format, l.gl_type))
    }

    /// Forces alpha to opaque on one level, for formats without an alpha channel.
    pub fn set_level_opaque_alpha(&mut self, face: usize, level: usize) {
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            let is_integer = l.format.is_integer();
            set_opaque_alpha(&mut l.data, is_integer);
        }
    }

    /// Installs an integer level from raw f32 channel values without 0..255 clamping.
    pub fn upload_integer_2d(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        format: TexFormat,
        values: &[f32],
    ) {
        if face >= self.expected_faces() || level >= MAX_MIP_LEVELS {
            return;
        }
        self.is_float = true;
        self.ensure_faces();
        let texels = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        let mut out = vec![0.0f32; texels];
        let count = out.len().min(values.len());
        out[..count].copy_from_slice(&values[..count]);
        let data = if format.is_u8_integer() {
            TexelData::U8(Rc::new(pack_lanes_to_u8(&out, format.is_signed_integer())))
        } else {
            TexelData::F32(Rc::new(out))
        };
        let Some(levels) = self.faces.get_mut(face) else {
            return;
        };
        ensure_levels(levels, level);
        let uploaded = MipLevel::new(width, height, 1, format, data);
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
    }

    /// Installs a top-down integer plane, storing rows bottom-up without 0..255 clamping.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_integer_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        format: TexFormat,
        values: &[f32],
    ) {
        if width > MAX_TEXTURE_DIM
            || height > MAX_TEXTURE_DIM
            || level >= MAX_MIP_LEVELS
            || face >= self.expected_faces()
        {
            return;
        }
        let w = width as usize;
        let h = height as usize;
        let count = w.saturating_mul(h).saturating_mul(4);
        if values.len() < count {
            return;
        }
        let data = if format.is_u8_integer() {
            let signed = format.is_signed_integer();
            let mut bytes = Vec::with_capacity(count);
            for row in 0..h {
                let src = (h - 1 - row) * w * 4;
                bytes.extend(pack_lanes_to_u8(&values[src..src + w * 4], signed));
            }
            TexelData::U8(Rc::new(bytes))
        } else {
            let mut flipped = Vec::with_capacity(count);
            for row in 0..h {
                let src = (h - 1 - row) * w * 4;
                flipped.extend_from_slice(&values[src..src + w * 4]);
            }
            TexelData::F32(Rc::new(flipped))
        };
        self.is_float = true;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let Some(levels) = self.faces.get_mut(face) else {
            return;
        };
        ensure_levels(levels, level);
        let mut uploaded = MipLevel::new(width, height, 1, format, data);
        uploaded.gl_internal_format = prev_gl.0;
        uploaded.gl_type = prev_gl.1;
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
    }

    /// Writes one top-down integer layer bottom-up, preserving the level's integer format
    /// and every other layer.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_layer_integer_flipped(
        &mut self,
        level: usize,
        layer: usize,
        width: u32,
        height: u32,
        format: TexFormat,
        values: &[f32],
    ) {
        let w = width as usize;
        let h = height as usize;
        let count = w.saturating_mul(h).saturating_mul(4);
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || level >= MAX_MIP_LEVELS {
            return;
        }
        if values.len() < count {
            return;
        }
        let plane = if format.is_u8_integer() {
            let signed = format.is_signed_integer();
            let mut bytes = Vec::with_capacity(count);
            for row in 0..h {
                let src = (h - 1 - row) * w * 4;
                bytes.extend(pack_lanes_to_u8(&values[src..src + w * 4], signed));
            }
            TexelData::U8(Rc::new(bytes))
        } else {
            let mut flipped = Vec::with_capacity(count);
            for row in 0..h {
                let src = (h - 1 - row) * w * 4;
                flipped.extend_from_slice(&values[src..src + w * 4]);
            }
            TexelData::F32(Rc::new(flipped))
        };
        self.is_float = true;
        self.store_layer(level, layer, width, height, format, plane);
    }

    /// Replaces a sub-rectangle of an integer level from raw f32 channel values.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_image_integer_2d(
        &mut self,
        face: usize,
        level: usize,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        values: &[f32],
    ) -> Result<(), u32> {
        let (dst_w, dst_h) = match self.faces.get(face).and_then(|l| l.get(level)) {
            Some(l) if l.width > 0 && l.height > 0 => (l.width, l.height),
            _ => return Err(GL_INVALID_OPERATION),
        };
        if x.checked_add(width).is_none_or(|end| end > dst_w)
            || y.checked_add(height).is_none_or(|end| end > dst_h)
        {
            return Err(GL_INVALID_VALUE);
        }
        let needed = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if values.len() < needed {
            return Err(GL_INVALID_VALUE);
        }
        let Some(dest) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) else {
            return Err(GL_INVALID_OPERATION);
        };
        materialize_deferred(dest);
        dest.ensure_gl_orientation();
        dest.promote_u8_to_f32();
        dest.ensure_writable();
        let format = dest.format;
        for row in 0..height as usize {
            for col in 0..width as usize {
                let src = (row * width as usize + col) * 4;
                let index = (y as usize + row) * dst_w as usize + x as usize + col;
                write_texel_fmt(
                    &mut dest.data,
                    format,
                    index,
                    [
                        values[src],
                        values[src + 1],
                        values[src + 2],
                        values[src + 3],
                    ],
                );
            }
        }
        Ok(())
    }

    /// Replaces a sub-box of one layer of an integer level from raw f32 channel values.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_image_integer_3d(
        &mut self,
        level: usize,
        x: u32,
        y: u32,
        z: u32,
        width: u32,
        height: u32,
        values: &[f32],
    ) -> Result<(), u32> {
        let (dst_w, dst_h, dst_d) = match self.faces.first().and_then(|l| l.get(level)) {
            Some(l) if l.width > 0 && l.height > 0 => (l.width, l.height, l.depth.max(1)),
            _ => return Err(GL_INVALID_OPERATION),
        };
        if x.checked_add(width).is_none_or(|end| end > dst_w)
            || y.checked_add(height).is_none_or(|end| end > dst_h)
            || z >= dst_d
        {
            return Err(GL_INVALID_VALUE);
        }
        let needed = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if values.len() < needed {
            return Err(GL_INVALID_VALUE);
        }
        let Some(dest) = self.faces.first_mut().and_then(|l| l.get_mut(level)) else {
            return Err(GL_INVALID_OPERATION);
        };
        dest.ensure_gl_orientation();
        dest.promote_u8_to_f32();
        dest.ensure_writable();
        let format = dest.format;
        for row in 0..height as usize {
            for col in 0..width as usize {
                let src = (row * width as usize + col) * 4;
                let index = ((z as usize) * dst_h as usize + y as usize + row) * dst_w as usize
                    + x as usize
                    + col;
                write_texel_fmt(
                    &mut dest.data,
                    format,
                    index,
                    [
                        values[src],
                        values[src + 1],
                        values[src + 2],
                        values[src + 3],
                    ],
                );
            }
        }
        Ok(())
    }

    /// Repacks every large opaque diffuse level as RGB565 (2 B/texel). Skips sRGB levels,
    /// normal maps and translucent levels, whose lossless storage sampling depends on.
    pub fn pack_rgb565_diffuse(&mut self) {
        for level in self.faces.iter_mut().flatten() {
            if level.is_srgb() || level.format.is_u8_integer() || is_deferred_level(level) {
                continue;
            }
            let texels = (level.width as usize)
                .saturating_mul(level.height as usize)
                .saturating_mul(level.depth.max(1) as usize);
            if texels < PACK_MIN_TEXELS {
                continue;
            }
            if let Some(packed) = pack_rgb565_level(level) {
                level.data = TexelData::Rgb565(packed);
            }
        }
    }

    /// Dimensions of face 0, level 0, or `(0, 0)` when nothing is allocated.
    pub fn base_dims(&self) -> (u32, u32) {
        match self.faces.first().and_then(|f| f.first()) {
            Some(l) => (l.width, l.height),
            None => (0, 0),
        }
    }

    /// Number of allocated mip levels.
    pub fn mip_count(&self) -> usize {
        self.faces.iter().map(|f| f.len()).max().unwrap_or(0)
    }

    /// Fixed `texStorage` level count, or `None` for mutable texture storage.
    pub fn immutable_levels(&self) -> Option<usize> {
        self.immutable_levels
    }

    /// `TEXTURE_BASE_LEVEL` clamped to the immutable level count.
    pub fn effective_base_level(&self) -> usize {
        let base = self.sampler.base_level;
        match self.immutable_levels {
            Some(n) if n > 0 => base.min(n - 1),
            _ => base,
        }
    }

    /// `TEXTURE_MAX_LEVEL` clamped to the internal cap and immutable level count.
    pub fn effective_max_level(&self) -> usize {
        let max_l = self.sampler.max_level.min(MAX_MIP_LEVELS - 1);
        match self.immutable_levels {
            Some(n) if n > 0 => max_l.min(n - 1),
            _ => max_l,
        }
    }

    /// Last level `generate_mipmaps` produces, or `None` when the range is empty.
    pub fn generated_mipmap_stop_level(&self) -> Option<usize> {
        let base = self.effective_base_level();
        let last = self.effective_max_level();
        if base > last {
            return None;
        }
        let base_level = self.faces.first()?.get(base)?;
        if base_level.width == 0 || base_level.height == 0 {
            return None;
        }
        let is_3d = self.target == TextureTarget::Tex3D;
        let (mut w, mut h, mut d) = (base_level.width, base_level.height, base_level.depth.max(1));
        let mut level = base;
        while level < last && !(w <= 1 && h <= 1 && (!is_3d || d <= 1)) {
            w = (w / 2).max(1);
            h = (h / 2).max(1);
            if is_3d {
                d = (d / 2).max(1);
            }
            level += 1;
        }
        Some(level)
    }

    pub(super) fn expected_faces(&self) -> usize {
        match self.target {
            TextureTarget::CubeMap => 6,
            TextureTarget::Tex2D | TextureTarget::Tex2DArray | TextureTarget::Tex3D => 1,
        }
    }

    pub(super) fn ensure_faces(&mut self) {
        let expected = self.expected_faces();
        if self.faces.len() < expected {
            self.faces.resize_with(expected, Vec::new);
        }
    }

    /// Allocates a full zeroed mip chain tagged with `internal`, mirroring `texStorage2D`.
    pub fn allocate_storage_fmt(
        &mut self,
        levels: u32,
        width: u32,
        height: u32,
        internal: TexFormat,
    ) -> Result<(), u32> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err(GL_INVALID_VALUE);
        }
        let count = levels.max(1);
        if count as usize > MAX_MIP_LEVELS {
            return Err(GL_INVALID_VALUE);
        }
        let is_float = internal.is_float() || internal.is_integer();
        self.is_float = is_float;
        self.ensure_faces();
        self.immutable_levels = Some(count as usize);
        for face in &mut self.faces {
            face.clear();
            for level in 0..count {
                let w = mip_dim(width, level);
                let h = mip_dim(height, level);
                let mut allocated =
                    MipLevel::new(w, h, 1, internal, zeroed_for_format(w, h, 1, internal));
                if let TexFormat::Compressed(cf) = internal {
                    allocated.gl_internal_format = cf.gl_enum();
                    allocated.gl_type = 0;
                }
                face.push(allocated);
            }
        }
        Ok(())
    }

    /// Allocates a full zeroed mip chain, mirroring `texStorage2D`.
    pub fn allocate_storage(
        &mut self,
        levels: u32,
        width: u32,
        height: u32,
        is_float: bool,
    ) -> Result<(), &'static str> {
        let internal = if is_float {
            TexFormat::Rgba32F
        } else {
            TexFormat::Rgba8
        };
        self.allocate_storage_fmt(levels, width, height, internal)
            .map_err(|_| "invalid texture storage")
    }

    /// Installs one compressed 2D/cube level from raw block bytes.
    pub fn upload_compressed_2d(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        cf: CompressedFormat,
        data: &[u8],
    ) {
        if face >= self.expected_faces() || level >= MAX_MIP_LEVELS {
            return;
        }
        self.is_float = false;
        self.ensure_faces();
        let Some(levels) = self.faces.get_mut(face) else {
            return;
        };
        ensure_levels(levels, level);
        let mut uploaded = MipLevel::new(
            width,
            height,
            1,
            TexFormat::Compressed(cf),
            TexelData::Compressed(CompressedBlocks::new(cf, width, height, 1, data.to_vec())),
        );
        uploaded.gl_internal_format = cf.gl_enum();
        uploaded.gl_type = 0;
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
    }

    /// Patches one block-aligned rectangle of an existing compressed 2D/cube level.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_update_compressed_2d(
        &mut self,
        face: usize,
        level: usize,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        data: &[u8],
    ) {
        let Some(level_ref) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) else {
            return;
        };
        if let TexelData::Compressed(blocks) = &mut level_ref.data {
            blocks.sub_update(x, y, 0, width, height, 1, data);
        }
    }

    /// Installs one compressed 2D-array level from raw per-layer block bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_compressed_3d(
        &mut self,
        level: usize,
        width: u32,
        height: u32,
        depth: u32,
        cf: CompressedFormat,
        data: &[u8],
    ) {
        if level >= MAX_MIP_LEVELS {
            return;
        }
        let depth = depth.max(1);
        self.is_float = false;
        self.ensure_faces();
        let Some(levels) = self.faces.first_mut() else {
            return;
        };
        ensure_levels(levels, level);
        let mut uploaded = MipLevel::new(
            width,
            height,
            depth,
            TexFormat::Compressed(cf),
            TexelData::Compressed(CompressedBlocks::new(
                cf,
                width,
                height,
                depth,
                data.to_vec(),
            )),
        );
        uploaded.gl_internal_format = cf.gl_enum();
        uploaded.gl_type = 0;
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
    }

    /// Patches one block-aligned sub-box of an existing compressed 2D-array level.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_update_compressed_3d(
        &mut self,
        level: usize,
        x: u32,
        y: u32,
        z: u32,
        width: u32,
        height: u32,
        depth: u32,
        data: &[u8],
    ) {
        let Some(level_ref) = self.faces.first_mut().and_then(|l| l.get_mut(level)) else {
            return;
        };
        if let TexelData::Compressed(blocks) = &mut level_ref.data {
            blocks.sub_update(x, y, z, width, height, depth, data);
        }
    }

    /// Uploads one level of one face, mirroring `texImage2D` / `texSubImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_2d(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        format: TexFormat,
        ty: TexDataType,
        bytes: Option<&[u8]>,
        unpack: UnpackParams,
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        if level >= MAX_MIP_LEVELS {
            return Err("mip level out of range");
        }
        let is_float = format.is_float()
            || format.is_integer()
            || matches!(
                ty,
                TexDataType::Float
                    | TexDataType::HalfFloat
                    | TexDataType::UnsignedInt10F11F11FRev
                    | TexDataType::UnsignedInt5999Rev
                    | TexDataType::Float32UnsignedInt248Rev
            );
        let data = pack_decoded(
            decode_texels(width, height, format, ty, bytes, unpack),
            format,
            width,
            height,
            1,
        );
        self.is_float = is_float;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let Some(levels) = self.faces.get_mut(face) else {
            return Err("face index out of range");
        };
        ensure_levels(levels, level);
        let mut uploaded = MipLevel::new(width, height, 1, format, data);
        uploaded.gl_internal_format = prev_gl.0;
        uploaded.gl_type = prev_gl.1;
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Replaces a sub-rectangle of an allocated level, mirroring `texSubImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_image_2d(
        &mut self,
        face: usize,
        level: usize,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        format: TexFormat,
        ty: TexDataType,
        bytes: &[u8],
        unpack: UnpackParams,
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        let (dst_w, dst_h) = match self.faces.get(face).and_then(|l| l.get(level)) {
            Some(l) => (l.width, l.height),
            None => return Err("mip level not allocated"),
        };
        // GL clips to the level, but a mismatch here is a caller bug worth surfacing.
        if x.checked_add(width).is_none_or(|end| end > dst_w)
            || y.checked_add(height).is_none_or(|end| end > dst_h)
        {
            return Err("sub_image_2d out of bounds");
        }
        let src = decode_texels(width, height, format, ty, Some(bytes), unpack);
        let dest = match self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            Some(l) => l,
            None => return Err("mip level not allocated"),
        };
        materialize_deferred(dest);
        dest.ensure_gl_orientation();
        if dest.format == TexFormat::Rgba32F
            && matches!(dest.data, TexelData::U8(_))
            && !matches!(src, TexelData::U8(_))
        {
            dest.promote_u8_to_f32();
        }
        dest.ensure_writable();
        let dst_format = dest.format;
        blit(
            &mut dest.data,
            dst_w,
            &src,
            width,
            (dst_format, format),
            (x, y),
            (width, height),
        );
        Ok(())
    }

    /// Regenerates the mip chain of every face from `TEXTURE_BASE_LEVEL` to
    /// `TEXTURE_MAX_LEVEL`, preserving levels outside the generated range.
    pub fn generate_mipmaps(&mut self) {
        let is_3d = self.target == TextureTarget::Tex3D;
        let base = self.effective_base_level();
        let last = self.effective_max_level();
        if base > last {
            return;
        }
        for face in self.faces.iter_mut() {
            let (mut w, mut h, mut d, format, gl_fmt, gl_ty) = match face.get_mut(base) {
                Some(base_level) => {
                    base_level.ensure_gl_orientation();
                    if base_level.width == 0 || base_level.height == 0 {
                        continue;
                    }
                    (
                        base_level.width,
                        base_level.height,
                        base_level.depth.max(1),
                        base_level.format,
                        base_level.gl_internal_format,
                        base_level.gl_type,
                    )
                }
                None => continue,
            };
            let mut level = base + 1;
            while level <= last {
                if w <= 1 && h <= 1 && (!is_3d || d <= 1) {
                    break;
                }
                let nw = (w / 2).max(1);
                let nh = (h / 2).max(1);
                let nd = if is_3d { (d / 2).max(1) } else { d };
                let data = match face.get(level - 1) {
                    Some(prev) if is_3d => downsample_3d(prev, nw, nh, nd, format),
                    Some(prev) if d > 1 => downsample_layers(prev, nw, nh, format),
                    Some(prev) => downsample(prev, nw, nh, format),
                    None => break,
                };
                let mut generated = MipLevel::new(nw, nh, nd, format, data);
                generated.gl_internal_format = gl_fmt;
                generated.gl_type = gl_ty;
                if level < face.len() {
                    face[level] = generated;
                } else {
                    face.push(generated);
                }
                w = nw;
                h = nh;
                d = nd;
                level += 1;
            }
        }
    }

    /// Installs a single RGBA8 level 0, used by FBO color-attachment readback.
    pub fn set_from_rgba8(&mut self, width: u32, height: u32, rgba: Vec<u8>) {
        let count = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        let mut data = rgba;
        data.resize(count, 0);
        data.truncate(count);
        self.is_float = false;
        self.ensure_faces();
        self.immutable_levels = None;
        let prev_gl = self.level_gl_format(0, 0).unwrap_or((0, 0));
        if let Some(face) = self.faces.first_mut() {
            let mut level = MipLevel::new(
                width,
                height,
                1,
                TexFormat::Rgba8,
                TexelData::U8(Rc::new(data)),
            );
            level.gl_internal_format = prev_gl.0;
            level.gl_type = prev_gl.1;
            *face = vec![level];
        }
    }

    /// Returns `(width, height, rgba8)` of one level, converting float storage to bytes.
    pub fn copy_rgba8(&self, face: usize, level: usize) -> Option<(u32, u32, Vec<u8>)> {
        let l = self.faces.get(face)?.get(level)?;
        let texels = (l.width as usize) * (l.height as usize);
        let mut out = vec![0u8; texels * 4];
        for (i, chunk) in out.chunks_exact_mut(4).enumerate() {
            let rgba = read_level_texel(l, l.gl_index(i));
            for (slot, v) in chunk.iter_mut().zip(rgba) {
                *slot = to_u8(v);
            }
        }
        Some((l.width, l.height, out))
    }

    /// Installs one RGBA32F level, mirroring a float `texImage2D` upload.
    pub fn upload_rgba32f(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[f32],
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        let count = (width as usize) * (height as usize) * 4;
        if rgba.len() < count {
            return Err("upload_rgba32f source too short");
        }
        self.store_float_level(face, level, width, height, rgba[..count].to_vec())
    }

    /// Installs one RGBA16F level, encoding each `f32` channel through `f32_to_f16`.
    pub fn upload_rgba16f(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[f32],
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        let count = (width as usize) * (height as usize) * 4;
        if rgba.len() < count {
            return Err("upload_rgba16f source too short");
        }
        let half: Vec<u16> = rgba[..count].iter().map(|v| f32_to_f16(*v)).collect();
        self.store_f16_level(face, level, width, height, half)
    }

    /// Installs one depth level as `[d, d, d, 1]`, so `.r` and `.rgb` both read depth.
    pub fn upload_depth_f32(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: &[f32],
    ) -> Result<(), &'static str> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
            return Err("texture dimensions exceed MAX_TEXTURE_DIM");
        }
        let texels = (width as usize) * (height as usize);
        if depth.len() < texels {
            return Err("upload_depth_f32 source too short");
        }
        self.store_depth_level(face, level, width, height, depth[..texels].to_vec())
    }

    /// Validates and installs one compact depth level, sharing `upload_2d`'s slot rules.
    pub(super) fn store_depth_level(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: Vec<f32>,
    ) -> Result<(), &'static str> {
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        if level >= MAX_MIP_LEVELS {
            return Err("mip level out of range");
        }
        self.is_float = true;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let prev_format = self
            .level_format(face, level)
            .filter(|format| format.is_depth())
            .unwrap_or(TexFormat::Depth32F);
        let Some(levels) = self.faces.get_mut(face) else {
            return Err("face index out of range");
        };
        ensure_levels(levels, level);
        let mut uploaded = MipLevel::new(
            width,
            height,
            1,
            prev_format,
            TexelData::Depth(Rc::new(depth)),
        );
        uploaded.gl_internal_format = prev_gl.0;
        uploaded.gl_type = prev_gl.1;
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Installs a prebuilt compact `f32` level, sharing `store_float_level`'s slot rules.
    fn install_f32_level(&mut self, face: usize, level: usize, mut uploaded: MipLevel) {
        if face >= self.expected_faces() || level >= MAX_MIP_LEVELS {
            return;
        }
        self.is_float = true;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        uploaded.gl_internal_format = prev_gl.0;
        uploaded.gl_type = prev_gl.1;
        let Some(levels) = self.faces.get_mut(face) else {
            return;
        };
        ensure_levels(levels, level);
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
    }

    /// Validates and installs one F32 level, sharing `upload_2d`'s slot rules.
    pub(super) fn store_float_level(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: Vec<f32>,
    ) -> Result<(), &'static str> {
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        if level >= MAX_MIP_LEVELS {
            return Err("mip level out of range");
        }
        self.is_float = true;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let Some(levels) = self.faces.get_mut(face) else {
            return Err("face index out of range");
        };
        ensure_levels(levels, level);
        let mut uploaded = MipLevel::new(
            width,
            height,
            1,
            TexFormat::Rgba32F,
            TexelData::F32(Rc::new(rgba)),
        );
        uploaded.gl_internal_format = prev_gl.0;
        uploaded.gl_type = prev_gl.1;
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Validates and installs one F16 level, sharing `upload_2d`'s slot rules.
    pub(super) fn store_f16_level(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        half: Vec<u16>,
    ) -> Result<(), &'static str> {
        if face >= self.expected_faces() {
            return Err("face index out of range");
        }
        if level >= MAX_MIP_LEVELS {
            return Err("mip level out of range");
        }
        self.is_float = true;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let Some(levels) = self.faces.get_mut(face) else {
            return Err("face index out of range");
        };
        ensure_levels(levels, level);
        let mut uploaded = MipLevel::new(
            width,
            height,
            1,
            TexFormat::Rgba16F,
            TexelData::F16(Rc::new(half)),
        );
        uploaded.gl_internal_format = prev_gl.0;
        uploaded.gl_type = prev_gl.1;
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Copies one level as RGBA8 into `out`; false when the level or room is missing.
    pub fn copy_level_rgba8(&self, face: usize, level: usize, out: &mut [u8]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let count = (l.width as usize) * (l.height as usize) * 4;
        if out.len() < count {
            return false;
        }
        for (i, chunk) in out[..count].chunks_exact_mut(4).enumerate() {
            let rgba = read_level_texel(l, l.gl_index(i));
            for (slot, v) in chunk.iter_mut().zip(rgba) {
                *slot = to_u8(v);
            }
        }
        true
    }

    /// Copies one level as raw RGBA f32 into `out`; false when the level or room is missing.
    pub fn copy_level_rgba32f(&self, face: usize, level: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let count = (l.width as usize) * (l.height as usize) * 4;
        if out.len() < count {
            return false;
        }
        for (i, chunk) in out[..count].chunks_exact_mut(4).enumerate() {
            chunk.copy_from_slice(&read_level_texel(l, l.gl_index(i)));
        }
        true
    }

    /// Copies the red channel of one level as f32 depth; false when the level or room is missing.
    pub fn copy_level_depth_f32(&self, face: usize, level: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let count = (l.width as usize) * (l.height as usize);
        if out.len() < count {
            return false;
        }
        for (i, slot) in out[..count].iter_mut().enumerate() {
            *slot = read_level_texel(l, l.gl_index(i))[0];
        }
        true
    }

    /// Copies one level as RGBA8 in top-down FBO plane order; row `r` is level row `h - 1 - r`.
    pub fn copy_level_rgba8_flipped(&self, face: usize, level: usize, out: &mut [u8]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        let count = w * h * 4;
        if out.len() < count {
            return false;
        }
        if count == 0 {
            return true;
        }
        let flipped = l.y_flipped();
        if let TexelData::U8(bytes) = &l.data {
            if !l.format.is_u8_integer() && bytes.len() >= count {
                let dst = &mut out[..count];
                if flipped {
                    dst.copy_from_slice(&bytes[..count]);
                } else {
                    for (dst_row, src_row) in dst
                        .chunks_exact_mut(w * 4)
                        .zip(bytes[..count].chunks_exact(w * 4).rev())
                    {
                        dst_row.copy_from_slice(src_row);
                    }
                }
                return true;
            }
        }
        for row in 0..h {
            let src = if flipped { row } else { h - 1 - row } * w;
            let dst = row * w * 4;
            for col in 0..w {
                let rgba = read_level_texel(l, src + col);
                let at = dst + col * 4;
                for (slot, v) in out[at..at + 4].iter_mut().zip(rgba) {
                    *slot = to_u8(v);
                }
            }
        }
        true
    }

    /// Copies one level as raw RGBA f32 in top-down plane order; row `r` is level row `h - 1 - r`.
    pub fn copy_level_rgba32f_flipped(&self, face: usize, level: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        let count = w * h * 4;
        if out.len() < count {
            return false;
        }
        if count == 0 {
            return true;
        }
        let flipped = l.y_flipped();
        if let TexelData::F32(data) = &l.data {
            if data.len() >= count {
                let dst = &mut out[..count];
                if flipped {
                    dst.copy_from_slice(&data[..count]);
                } else {
                    for (dst_row, src_row) in dst
                        .chunks_exact_mut(w * 4)
                        .zip(data[..count].chunks_exact(w * 4).rev())
                    {
                        dst_row.copy_from_slice(src_row);
                    }
                }
                return true;
            }
        }
        if let TexelData::F16(data) = &l.data {
            let pixels = data.as_chunks::<4>().0;
            let texels = w * h;
            if pixels.len() >= texels {
                let src = &pixels[..texels];
                let dst = &mut out[..count];
                if flipped {
                    for (dst_row, src_row) in dst.chunks_exact_mut(w * 4).zip(src.chunks_exact(w)) {
                        for (dst_px, src_px) in dst_row.chunks_exact_mut(4).zip(src_row) {
                            let decoded = f16_to_f32_x4(*src_px).to_f32s();
                            dst_px.copy_from_slice(&decoded);
                        }
                    }
                } else {
                    for (dst_row, src_row) in
                        dst.chunks_exact_mut(w * 4).zip(src.chunks_exact(w).rev())
                    {
                        for (dst_px, src_px) in dst_row.chunks_exact_mut(4).zip(src_row) {
                            let decoded = f16_to_f32_x4(*src_px).to_f32s();
                            dst_px.copy_from_slice(&decoded);
                        }
                    }
                }
                return true;
            }
        }
        if l.format.is_u8_integer() {
            if let TexelData::U8(data) = &l.data {
                let pixels = data.as_chunks::<4>().0;
                let texels = w * h;
                if pixels.len() >= texels {
                    let signed = l.format.is_signed_integer();
                    let decode = |px: [u8; 4]| {
                        [
                            u8_int_to_lane(px[0], signed),
                            u8_int_to_lane(px[1], signed),
                            u8_int_to_lane(px[2], signed),
                            u8_int_to_lane(px[3], signed),
                        ]
                    };
                    let src = &pixels[..texels];
                    let dst = &mut out[..count];
                    if flipped {
                        for (dst_row, src_row) in
                            dst.chunks_exact_mut(w * 4).zip(src.chunks_exact(w))
                        {
                            for (dst_px, src_px) in dst_row.chunks_exact_mut(4).zip(src_row) {
                                dst_px.copy_from_slice(&decode(*src_px));
                            }
                        }
                    } else {
                        for (dst_row, src_row) in
                            dst.chunks_exact_mut(w * 4).zip(src.chunks_exact(w).rev())
                        {
                            for (dst_px, src_px) in dst_row.chunks_exact_mut(4).zip(src_row) {
                                dst_px.copy_from_slice(&decode(*src_px));
                            }
                        }
                    }
                    return true;
                }
            }
        }
        for row in 0..h {
            let src = if flipped { row } else { h - 1 - row } * w;
            let dst = row * w * 4;
            for col in 0..w {
                let at = dst + col * 4;
                out[at..at + 4].copy_from_slice(&read_level_texel(l, src + col));
            }
        }
        true
    }

    /// Copies the red channel of one level as f32 depth in top-down plane order.
    pub fn copy_level_depth_f32_flipped(&self, face: usize, level: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        let count = w * h;
        if out.len() < count {
            return false;
        }
        if count == 0 {
            return true;
        }
        let flipped = l.y_flipped();
        if let TexelData::Depth(data) = &l.data {
            if data.len() >= count {
                let dst = &mut out[..count];
                if flipped {
                    dst.copy_from_slice(&data[..count]);
                } else {
                    for (dst_row, src_row) in dst
                        .chunks_exact_mut(w)
                        .zip(data[..count].chunks_exact(w).rev())
                    {
                        dst_row.copy_from_slice(src_row);
                    }
                }
                return true;
            }
        }
        for row in 0..h {
            let src = if flipped { row } else { h - 1 - row } * w;
            let dst = row * w;
            for col in 0..w {
                out[dst + col] = read_level_texel(l, src + col)[0];
            }
        }
        true
    }

    /// Uploads a top-down RGBA8 plane, storing plane row `r` as level row `h - 1 - r`.
    pub fn upload_2d_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) {
        if width <= MAX_TEXTURE_DIM && height <= MAX_TEXTURE_DIM && level < MAX_MIP_LEVELS {
            let (w, h) = (width as usize, height as usize);
            let row_bytes = w * 4;
            let count = row_bytes * h;
            if rgba.len() >= count {
                let mut reused = false;
                if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
                    let format_ok = l.format == TexFormat::Rgba8 || l.format.is_srgb();
                    if l.width == width && l.height == height && l.depth.max(1) == 1 && format_ok {
                        if let TexelData::U8(dst) = &mut l.data {
                            if dst.len() == count {
                                if row_bytes != 0 {
                                    let src = &rgba[..count];
                                    for (dst_row, src_row) in Rc::make_mut(dst)
                                        .chunks_exact_mut(row_bytes)
                                        .zip(src.chunks_exact(row_bytes).rev())
                                    {
                                        dst_row.copy_from_slice(src_row);
                                    }
                                }
                                reused = true;
                            }
                        }
                    }
                    if reused {
                        l.set_y_flipped(false);
                    }
                }
                if reused {
                    self.is_float = false;
                    return;
                }
            }
        }
        // An FBO writeback into an sRGB level keeps its tag, or sampling skips the decode.
        let tag = self.srgb_level_tag(face, level);
        let unpack = UnpackParams {
            flip_y: true,
            ..UnpackParams::default()
        };
        let _ = self.upload_2d(
            face,
            level,
            width,
            height,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(rgba),
            unpack,
        );
        self.restore_srgb_tag(face, level, tag);
        // An FBO color attachment must hold expanded RGBA8, never a packed payload.
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            l.ensure_writable();
        }
    }

    /// Uploads a top-down RGBA32F plane, storing plane row `r` as level row `h - 1 - r`.
    pub fn upload_rgba32f_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[f32],
    ) {
        let (w, h) = (width as usize, height as usize);
        let count = w * h * 4;
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let mut reused = false;
        let mut preserved_format = None;
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            if l.width == width && l.height == height && l.depth.max(1) == 1 {
                match l.format {
                    TexFormat::Rgba32F => {
                        if let TexelData::F32(dst) = &mut l.data {
                            if dst.len() == count {
                                let dst = Rc::make_mut(dst);
                                for row in 0..h {
                                    let src = (h - 1 - row) * w * 4;
                                    let dst_row = row * w * 4;
                                    dst[dst_row..dst_row + w * 4]
                                        .copy_from_slice(&rgba[src..src + w * 4]);
                                }
                                reused = true;
                            }
                        }
                    }
                    TexFormat::R32F => {
                        preserved_format = Some(TexFormat::R32F);
                        if let TexelData::R32F(dst) = &mut l.data {
                            if dst.len() == w * h {
                                for row in 0..h {
                                    let src = (h - 1 - row) * w * 4;
                                    let dst_row = row * w;
                                    for col in 0..w {
                                        dst[dst_row + col] = rgba[src + col * 4];
                                    }
                                }
                                reused = true;
                            }
                        }
                    }
                    TexFormat::Rg32F => {
                        preserved_format = Some(TexFormat::Rg32F);
                        if let TexelData::Rg32F(dst) = &mut l.data {
                            if dst.len() == w * h * 2 {
                                for row in 0..h {
                                    let src = (h - 1 - row) * w * 4;
                                    let dst_row = row * w * 2;
                                    for col in 0..w {
                                        dst[dst_row + col * 2] = rgba[src + col * 4];
                                        dst[dst_row + col * 2 + 1] = rgba[src + col * 4 + 1];
                                    }
                                }
                                reused = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if reused {
                l.set_y_flipped(false);
            }
        }
        if reused {
            self.is_float = true;
            return;
        }
        match preserved_format {
            Some(TexFormat::R32F) => {
                let mut flipped = Vec::with_capacity(w * h);
                for row in 0..h {
                    let src = (h - 1 - row) * w * 4;
                    for col in 0..w {
                        flipped.push(rgba[src + col * 4]);
                    }
                }
                let uploaded =
                    MipLevel::new(width, height, 1, TexFormat::R32F, TexelData::R32F(flipped));
                self.install_f32_level(face, level, uploaded);
            }
            Some(TexFormat::Rg32F) => {
                let mut flipped = Vec::with_capacity(w * h * 2);
                for row in 0..h {
                    let src = (h - 1 - row) * w * 4;
                    for col in 0..w {
                        flipped.push(rgba[src + col * 4]);
                        flipped.push(rgba[src + col * 4 + 1]);
                    }
                }
                let uploaded = MipLevel::new(
                    width,
                    height,
                    1,
                    TexFormat::Rg32F,
                    TexelData::Rg32F(flipped),
                );
                self.install_f32_level(face, level, uploaded);
            }
            _ => {
                let mut flipped = Vec::with_capacity(count);
                for row in 0..h {
                    let src = (h - 1 - row) * w * 4;
                    flipped.extend_from_slice(&rgba[src..src + w * 4]);
                }
                let _ = self.store_float_level(face, level, width, height, flipped);
            }
        }
    }

    /// Uploads a top-down RGBA16F plane, storing plane row `r` as level row `h - 1 - r`.
    pub fn upload_rgba16f_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[f32],
    ) {
        let (w, h) = (width as usize, height as usize);
        let count = w * h * 4;
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let can_reuse = self
            .faces
            .get(face)
            .and_then(|l| l.get(level))
            .is_some_and(|l| {
                l.width == width
                    && l.height == height
                    && l.depth.max(1) == 1
                    && l.format == TexFormat::Rgba16F
                    && matches!(&l.data, TexelData::F16(dst) if dst.len() == count)
            });
        type UploadF16Fn = fn(&mut Texture, usize, usize, u32, u32, usize, usize, &[f32]);
        static UPLOAD_F16: [UploadF16Fn; 2] = [
            Texture::upload_rgba16f_flipped_alloc,
            Texture::upload_rgba16f_flipped_reuse,
        ];
        UPLOAD_F16[usize::from(can_reuse)](self, face, level, width, height, w, h, rgba);
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn upload_rgba16f_flipped_reuse(
        &mut self,
        face: usize,
        level: usize,
        _width: u32,
        _height: u32,
        w: usize,
        h: usize,
        rgba: &[f32],
    ) {
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            if let TexelData::F16(dst) = &mut l.data {
                if dst.len() == w * h * 4 {
                    encode_f16_flipped(Rc::make_mut(dst).as_mut_slice(), rgba, w, h);
                    l.set_y_flipped(false);
                    self.is_float = true;
                }
            }
        }
    }

    /// Cold first-upload path for [`upload_rgba16f_flipped`], kept out of the reuse path.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload_rgba16f_flipped_alloc(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        w: usize,
        h: usize,
        rgba: &[f32],
    ) {
        let count = w * h * 4;
        let mut half = vec![0u16; count];
        encode_f16_flipped(&mut half, rgba, w, h);
        let _ = self.store_f16_level(face, level, width, height, half);
    }

    /// Uploads a top-down RGBA16F plane under one gl channel mask, storing plane row
    /// `r` as level row `h - 1 - r`.
    pub fn upload_rgba16f_flipped_masked(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        rgba: &[f32],
        channels: u8,
    ) {
        let (w, h) = (width as usize, height as usize);
        let count = w * h * 4;
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let can_reuse = self
            .faces
            .get(face)
            .and_then(|l| l.get(level))
            .is_some_and(|l| {
                l.width == width
                    && l.height == height
                    && l.depth.max(1) == 1
                    && l.format == TexFormat::Rgba16F
                    && matches!(&l.data, TexelData::F16(dst) if dst.len() == count)
            });
        type UploadF16MaskedFn = fn(&mut Texture, usize, usize, u32, u32, usize, usize, &[f32], u8);
        static UPLOAD_F16_MASKED: [UploadF16MaskedFn; 2] = [
            Texture::upload_rgba16f_flipped_masked_alloc,
            Texture::upload_rgba16f_flipped_masked_reuse,
        ];
        UPLOAD_F16_MASKED[usize::from(can_reuse)](
            self, face, level, width, height, w, h, rgba, channels,
        );
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn upload_rgba16f_flipped_masked_reuse(
        &mut self,
        face: usize,
        level: usize,
        _width: u32,
        _height: u32,
        w: usize,
        h: usize,
        rgba: &[f32],
        channels: u8,
    ) {
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            if let TexelData::F16(dst) = &mut l.data {
                if dst.len() == w * h * 4 {
                    encode_f16_flipped_masked(
                        Rc::make_mut(dst).as_mut_slice(),
                        rgba,
                        w,
                        h,
                        channels,
                    );
                    l.set_y_flipped(false);
                    self.is_float = true;
                }
            }
        }
    }

    /// Cold first-upload path for [`upload_rgba16f_flipped_masked`], kept out of the reuse path.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload_rgba16f_flipped_masked_alloc(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        w: usize,
        h: usize,
        rgba: &[f32],
        channels: u8,
    ) {
        let count = w * h * 4;
        let mut half = vec![0u16; count];
        encode_f16_flipped_masked(&mut half, rgba, w, h, channels);
        let _ = self.store_f16_level(face, level, width, height, half);
    }

    /// Uploads a top-down depth plane, storing plane row `r` as level row `h - 1 - r`.
    pub fn upload_depth_f32_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: &[f32],
    ) {
        let (w, h) = (width as usize, height as usize);
        let texels = w * h;
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || depth.len() < texels {
            return;
        }
        let mut reused = false;
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            if l.width == width && l.height == height && l.depth.max(1) == 1 && l.format.is_depth()
            {
                if let TexelData::Depth(dst) = &mut l.data {
                    let dst = Rc::make_mut(dst);
                    if dst.len() == texels {
                        for row in 0..h {
                            let src = (h - 1 - row) * w;
                            let dst_row = row * w;
                            dst[dst_row..dst_row + w].copy_from_slice(&depth[src..src + w]);
                        }
                        reused = true;
                    }
                }
            }
            if reused {
                l.set_y_flipped(false);
            }
        }
        if reused {
            self.is_float = true;
            return;
        }
        let mut flipped = Vec::with_capacity(texels);
        for row in 0..h {
            let src = (h - 1 - row) * w;
            flipped.extend_from_slice(&depth[src..src + w]);
        }
        let _ = self.store_depth_level(face, level, width, height, flipped);
    }

    /// Uploads a top-down RGBA32F plane as `F32` storage under `format` (`Rgba16F` or
    /// `Rgba32F`) and marks the level `y_flipped`, so `balanced` FBO sync skips the F16 encode
    /// and reuses the existing `Vec<f32>` with one flat copy.
    pub(crate) fn upload_rgba32f_topdown(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        format: TexFormat,
        rgba: &[f32],
    ) {
        let count = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width > MAX_TEXTURE_DIM
            || height > MAX_TEXTURE_DIM
            || level >= MAX_MIP_LEVELS
            || face >= self.expected_faces()
            || rgba.len() < count
        {
            return;
        }
        self.is_float = true;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let Some(levels) = self.faces.get_mut(face) else {
            return;
        };
        ensure_levels(levels, level);
        let mut reused = false;
        if let Some(l) = levels.get_mut(level) {
            if l.width == width && l.height == height && l.depth.max(1) == 1 && l.format == format {
                if let TexelData::F32(dst) = &mut l.data {
                    if dst.len() == count {
                        Rc::make_mut(dst).copy_from_slice(&rgba[..count]);
                        reused = true;
                    }
                }
            }
            if reused {
                l.set_y_flipped(true);
            }
        }
        if reused {
            return;
        }
        let mut stored = MipLevel::new(
            width,
            height,
            1,
            format,
            TexelData::F32(Rc::new(rgba[..count].to_vec())),
        );
        stored.gl_internal_format = prev_gl.0;
        stored.gl_type = prev_gl.1;
        stored.set_y_flipped(true);
        if level < levels.len() {
            levels[level] = stored;
        } else {
            levels.push(stored);
        }
    }

    /// Installs a top-down RGBA32F plane as `F32` storage under `format` (`Rgba16F` or
    /// `Rgba32F`), sharing `buf` with the FBO plane in O(1) with no copy or allocation.
    #[inline(never)]
    pub(crate) fn install_rgba32f_topdown_shared(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        format: TexFormat,
        buf: Rc<Vec<f32>>,
    ) {
        let count = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width > MAX_TEXTURE_DIM
            || height > MAX_TEXTURE_DIM
            || level >= MAX_MIP_LEVELS
            || face >= self.expected_faces()
            || buf.len() != count
        {
            return;
        }
        self.is_float = true;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let Some(levels) = self.faces.get_mut(face) else {
            return;
        };
        if let Some(l) = levels.get_mut(level) {
            if l.width == width && l.height == height && l.depth.max(1) == 1 && l.format == format {
                l.data = TexelData::F32(buf);
                l.set_y_flipped(true);
                return;
            }
        }
        ensure_levels(levels, level);
        let mut stored = MipLevel::new(width, height, 1, format, TexelData::F32(buf));
        stored.gl_internal_format = prev_gl.0;
        stored.gl_type = prev_gl.1;
        stored.set_y_flipped(true);
        if level < levels.len() {
            levels[level] = stored;
        } else {
            levels.push(stored);
        }
    }

    /// Installs a top-down depth plane as `Depth` storage, sharing `depth` with the FBO
    /// plane in O(1) with no copy or allocation. Returns false when the level cannot hold it.
    #[inline(never)]
    pub(crate) fn install_depth_f32_topdown_shared(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: Rc<Vec<f32>>,
    ) -> bool {
        let texels = (width as usize).saturating_mul(height as usize);
        if width > MAX_TEXTURE_DIM
            || height > MAX_TEXTURE_DIM
            || level >= MAX_MIP_LEVELS
            || face >= self.expected_faces()
            || depth.len() != texels
        {
            return false;
        }
        self.is_float = true;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let prev_format = self
            .level_format(face, level)
            .filter(|format| format.is_depth())
            .unwrap_or(TexFormat::Depth32F);
        let Some(levels) = self.faces.get_mut(face) else {
            return false;
        };
        if let Some(l) = levels.get_mut(level) {
            if l.width == width && l.height == height && l.depth.max(1) == 1 && l.format.is_depth()
            {
                l.data = TexelData::Depth(depth);
                l.set_y_flipped(true);
                return true;
            }
        }
        ensure_levels(levels, level);
        let mut stored = MipLevel::new(width, height, 1, prev_format, TexelData::Depth(depth));
        stored.gl_internal_format = prev_gl.0;
        stored.gl_type = prev_gl.1;
        stored.set_y_flipped(true);
        if level < levels.len() {
            levels[level] = stored;
        } else {
            levels.push(stored);
        }
        true
    }

    /// Installs a top-down RGBA8 plane as `U8` storage, sharing `buf` with the FBO plane in
    /// O(1) with no copy or allocation. Returns false when the level cannot hold it.
    #[inline(never)]
    pub(crate) fn install_rgba8_topdown_shared(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        buf: Rc<Vec<u8>>,
    ) -> bool {
        let count = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width > MAX_TEXTURE_DIM
            || height > MAX_TEXTURE_DIM
            || level >= MAX_MIP_LEVELS
            || face >= self.expected_faces()
            || buf.len() != count
        {
            return false;
        }
        self.is_float = false;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let prev_format = self
            .level_format(face, level)
            .filter(|format| *format == TexFormat::Rgba8 || format.is_srgb())
            .unwrap_or(TexFormat::Rgba8);
        let Some(levels) = self.faces.get_mut(face) else {
            return false;
        };
        if let Some(l) = levels.get_mut(level) {
            if l.width == width
                && l.height == height
                && l.depth.max(1) == 1
                && (l.format == TexFormat::Rgba8 || l.format.is_srgb())
            {
                l.data = TexelData::U8(buf);
                l.set_y_flipped(true);
                return true;
            }
        }
        ensure_levels(levels, level);
        let mut stored = MipLevel::new(width, height, 1, prev_format, TexelData::U8(buf));
        stored.gl_internal_format = prev_gl.0;
        stored.gl_type = prev_gl.1;
        stored.set_y_flipped(true);
        if level < levels.len() {
            levels[level] = stored;
        } else {
            levels.push(stored);
        }
        true
    }

    /// Shared top-down `F32` payload of a level whose dimensions and format match an FBO plane.
    pub(crate) fn shared_topdown_f32(
        &self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
    ) -> Option<&Rc<Vec<f32>>> {
        let count = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        let l = self.faces.get(face)?.get(level)?;
        if l.width != width
            || l.height != height
            || l.depth.max(1) != 1
            || !l.y_flipped()
            || !matches!(l.format, TexFormat::Rgba16F | TexFormat::Rgba32F)
        {
            return None;
        }
        let TexelData::F32(rc) = &l.data else {
            return None;
        };
        (rc.len() == count).then_some(rc)
    }

    /// Drops a level's shared `F32` payload when it is the same allocation as `plane`.
    /// The caller marks the owning FBO dirty so the next texture read re-syncs it.
    pub(crate) fn detach_shared_f32_level(
        &mut self,
        face: usize,
        level: usize,
        plane: &Rc<Vec<f32>>,
    ) -> bool {
        let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) else {
            return false;
        };
        let TexelData::F32(tex_rc) = &mut l.data else {
            return false;
        };
        if !Rc::ptr_eq(tex_rc, plane) {
            return false;
        }
        *tex_rc = Rc::new(Vec::new());
        true
    }

    /// Drops a level's shared `Depth` payload when it is the same allocation as `plane`.
    pub(crate) fn detach_shared_depth_level(
        &mut self,
        face: usize,
        level: usize,
        plane: &Rc<Vec<f32>>,
    ) -> bool {
        let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) else {
            return false;
        };
        let TexelData::Depth(tex_rc) = &mut l.data else {
            return false;
        };
        if !Rc::ptr_eq(tex_rc, plane) {
            return false;
        }
        *tex_rc = Rc::new(Vec::new());
        true
    }

    /// Drops a level's shared `U8` payload when it is the same allocation as `plane`.
    /// The caller marks the owning FBO dirty so the next texture read re-syncs it.
    pub(crate) fn detach_shared_u8_level(
        &mut self,
        face: usize,
        level: usize,
        plane: &Rc<Vec<u8>>,
    ) -> bool {
        let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) else {
            return false;
        };
        let TexelData::U8(tex_rc) = &mut l.data else {
            return false;
        };
        if !Rc::ptr_eq(tex_rc, plane) {
            return false;
        }
        *tex_rc = Rc::new(Vec::new());
        true
    }

    /// Installs a top-down RGBA16F plane as `F16` storage under `format`, sharing `buf` with
    /// the FBO plane in O(1) with no copy or allocation. Returns false when it cannot hold it.
    #[inline(never)]
    pub(crate) fn install_rgba16f_topdown_shared(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        format: TexFormat,
        buf: Rc<Vec<u16>>,
    ) -> bool {
        let count = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width > MAX_TEXTURE_DIM
            || height > MAX_TEXTURE_DIM
            || level >= MAX_MIP_LEVELS
            || face >= self.expected_faces()
            || buf.len() != count
        {
            return false;
        }
        self.is_float = true;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let Some(levels) = self.faces.get_mut(face) else {
            return false;
        };
        if let Some(l) = levels.get_mut(level) {
            if l.width == width && l.height == height && l.depth.max(1) == 1 && l.format == format {
                l.data = TexelData::F16(buf);
                l.set_y_flipped(true);
                return true;
            }
        }
        ensure_levels(levels, level);
        let mut stored = MipLevel::new(width, height, 1, format, TexelData::F16(buf));
        stored.gl_internal_format = prev_gl.0;
        stored.gl_type = prev_gl.1;
        stored.set_y_flipped(true);
        if level < levels.len() {
            levels[level] = stored;
        } else {
            levels.push(stored);
        }
        true
    }

    /// Shared top-down `F16` payload of a level whose dimensions and format match an FBO plane.
    pub(crate) fn shared_topdown_f16(
        &self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
    ) -> Option<&Rc<Vec<u16>>> {
        let count = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        let l = self.faces.get(face)?.get(level)?;
        if l.width != width
            || l.height != height
            || l.depth.max(1) != 1
            || !l.y_flipped()
            || !l.format.stores_f16()
        {
            return None;
        }
        let TexelData::F16(rc) = &l.data else {
            return None;
        };
        (rc.len() == count).then_some(rc)
    }

    /// Drops a level's shared `F16` payload when it is the same allocation as `plane`.
    /// The caller marks the owning FBO dirty so the next texture read re-syncs it.
    pub(crate) fn detach_shared_f16_level(
        &mut self,
        face: usize,
        level: usize,
        plane: &Rc<Vec<u16>>,
    ) -> bool {
        let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) else {
            return false;
        };
        let TexelData::F16(tex_rc) = &mut l.data else {
            return false;
        };
        if !Rc::ptr_eq(tex_rc, plane) {
            return false;
        }
        *tex_rc = Rc::new(Vec::new());
        true
    }

    /// Copies one level as raw RGBA16F halves in top-down FBO plane order; row `r` is level
    /// row `h - 1 - r`. False when the level is missing, too short or not `F16` storage.
    pub(crate) fn copy_level_rgba16f_flipped(
        &self,
        face: usize,
        level: usize,
        out: &mut [u16],
    ) -> bool {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        let count = w * h * 4;
        let TexelData::F16(data) = &l.data else {
            return false;
        };
        if out.len() < count || data.len() < count {
            return false;
        }
        if count == 0 {
            return true;
        }
        let dst = &mut out[..count];
        if l.y_flipped() {
            dst.copy_from_slice(&data[..count]);
            return true;
        }
        for (dst_row, src_row) in dst
            .chunks_exact_mut(w * 4)
            .zip(data[..count].chunks_exact(w * 4).rev())
        {
            dst_row.copy_from_slice(src_row);
        }
        true
    }

    /// Uploads a top-down RGBA16F plane of raw halves under `format`, storing plane row `r`
    /// as level row `h - 1 - r`.
    pub(crate) fn upload_rgba16f_raw_flipped(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        format: TexFormat,
        topdown: &[u16],
    ) {
        let (w, h) = (width as usize, height as usize);
        let count = w.saturating_mul(h).saturating_mul(4);
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || topdown.len() < count {
            return;
        }
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            if l.width == width && l.height == height && l.depth.max(1) == 1 && l.format == format {
                if let TexelData::F16(dst) = &mut l.data {
                    if dst.len() == count {
                        let dst = Rc::make_mut(dst);
                        for row in 0..h {
                            let src = (h - 1 - row) * w * 4;
                            dst[row * w * 4..(row + 1) * w * 4]
                                .copy_from_slice(&topdown[src..src + w * 4]);
                        }
                        l.set_y_flipped(false);
                        return;
                    }
                }
            }
        }
        let mut flipped = Vec::with_capacity(count);
        for row in (0..h).rev() {
            flipped.extend_from_slice(&topdown[row * w * 4..(row + 1) * w * 4]);
        }
        let _ = self.store_f16_level(face, level, width, height, flipped);
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            l.format = format;
        }
    }

    /// Replaces a full RGBA8 level 0, reusing the existing `Vec<u8>` when the only level already
    /// matches `(width, height, internal)`, so repeated full uploads allocate no storage.
    pub(crate) fn upload_2d_rgba8_reuse(
        &mut self,
        width: u32,
        height: u32,
        internal: TexFormat,
        src: &[u8],
    ) {
        let count = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        self.is_float = false;
        self.immutable_levels = None;
        self.ensure_faces();
        let prev_gl = self.level_gl_format(0, 0).unwrap_or((0, 0));
        let target_2d = self.target == TextureTarget::Tex2D;
        if let Some(face) = self.faces.first_mut() {
            let mut reused = false;
            if target_2d && face.len() == 1 && src.len() >= count {
                let l = &mut face[0];
                if l.width == width
                    && l.height == height
                    && l.depth.max(1) == 1
                    && l.format == internal
                {
                    if let TexelData::U8(dst) = &mut l.data {
                        let dst = Rc::make_mut(dst);
                        if dst.len() == count {
                            dst.copy_from_slice(&src[..count]);
                            reused = true;
                        }
                    }
                }
                if reused {
                    l.set_y_flipped(false);
                }
            }
            if !reused {
                let mut data = Vec::with_capacity(count);
                data.extend_from_slice(&src[..src.len().min(count)]);
                data.resize(count, 0);
                face.clear();
                let mut level =
                    MipLevel::new(width, height, 1, internal, TexelData::U8(Rc::new(data)));
                level.gl_internal_format = prev_gl.0;
                level.gl_type = prev_gl.1;
                face.push(level);
            }
        }
    }

    /// Uploads one level of one face from a client pixel array, mirroring `texImage2D`.
    /// `src_format` is the client `format` enum, so a `RED`/`RG` source expands to RGBA per
    /// GLES 3.0 §3.8.3 instead of being read as four channels. The buffer must be long enough.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_2d_src(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        internal: TexFormat,
        src_format: u32,
        ty: TexDataType,
        data: Option<&[u8]>,
        unpack: UnpackParams,
    ) -> Result<(), u32> {
        let src = SrcFormat::from_gl(src_format).ok_or(GL_INVALID_ENUM)?;
        self.upload_src(
            face, level, width, height, 1, internal, src, ty, data, unpack, false,
        )
    }

    /// Replaces a sub-rectangle from a client pixel array, mirroring `texSubImage2D`.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_image_2d_src(
        &mut self,
        face: usize,
        level: usize,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        src_format: u32,
        ty: TexDataType,
        data: &[u8],
        unpack: UnpackParams,
    ) -> Result<(), u32> {
        let src = SrcFormat::from_gl(src_format).ok_or(GL_INVALID_ENUM)?;
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM {
            return Err(GL_INVALID_VALUE);
        }
        let (dst_w, dst_h, internal) = match self.faces.get(face).and_then(|l| l.get(level)) {
            Some(l) if l.width > 0 && l.height > 0 => (l.width, l.height, l.format),
            Some(_) => {
                return if x == 0 && y == 0 && w == 0 && h == 0 {
                    Ok(())
                } else {
                    Err(GL_INVALID_VALUE)
                };
            }
            None => return Err(GL_INVALID_OPERATION),
        };
        if x.checked_add(w).is_none_or(|end| end > dst_w)
            || y.checked_add(h).is_none_or(|end| end > dst_h)
        {
            return Err(GL_INVALID_VALUE);
        }
        if src == SrcFormat::Rgba
            && ty == TexDataType::UnsignedByte
            && !unpack.premultiply_alpha
            && matches!(
                internal,
                TexFormat::Rgba8 | TexFormat::Srgb8Alpha8 | TexFormat::Rgba32F
            )
            && self
                .faces
                .get(face)
                .and_then(|l| l.get(level))
                .is_some_and(|l| matches!(l.data, TexelData::U8(_)))
        {
            let row_texels = if unpack.row_length > 0 {
                unpack.row_length
            } else {
                w as usize
            };
            let stride = aligned_stride(row_texels.saturating_mul(4), unpack.alignment);
            let image_stride = stride.saturating_mul(h as usize);
            super::texel::validate_unpack_bounds(
                w,
                h,
                1,
                4,
                stride,
                image_stride,
                0,
                false,
                unpack,
                data.len(),
            )?;
            let dest = match self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
                Some(l) => l,
                None => return Err(GL_INVALID_VALUE),
            };
            materialize_deferred(dest);
            dest.ensure_gl_orientation();
            dest.ensure_writable();
            if let TexelData::U8(dst_bytes) = &mut dest.data {
                let dst_bytes = Rc::make_mut(dst_bytes);
                let row_bytes = (w as usize).saturating_mul(4);
                let dst_stride = (dst_w as usize).saturating_mul(4);
                let skip_x = unpack.skip_pixels.saturating_mul(4);
                if !unpack.flip_y
                    && x == 0
                    && w == dst_w
                    && stride == row_bytes
                    && skip_x == 0
                    && unpack.skip_rows == 0
                {
                    let dst_off = (y as usize).saturating_mul(dst_stride);
                    let total = row_bytes.saturating_mul(h as usize);
                    if let Some(dst_slice) = dst_bytes.get_mut(dst_off..dst_off + total) {
                        dst_slice.copy_from_slice(&data[..total]);
                    }
                } else {
                    let x_bytes = (x as usize).saturating_mul(4);
                    for row in 0..h as usize {
                        let src_row = if unpack.flip_y {
                            h as usize - 1 - row
                        } else {
                            row
                        };
                        let src_off = unpack
                            .skip_rows
                            .saturating_add(src_row)
                            .saturating_mul(stride)
                            .saturating_add(skip_x);
                        let dst_off = (y as usize + row)
                            .saturating_mul(dst_stride)
                            .saturating_add(x_bytes);
                        if let (Some(dst_slice), Some(src_slice)) = (
                            dst_bytes.get_mut(dst_off..dst_off + row_bytes),
                            data.get(src_off..src_off + row_bytes),
                        ) {
                            dst_slice.copy_from_slice(src_slice);
                        }
                    }
                }
            }
            return Ok(());
        }
        let decoded =
            decode_src_texels(w, h, 1, src, ty, internal, Some(data), unpack, true, false)?;
        let dest = match self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            Some(l) => l,
            None => return Err(GL_INVALID_VALUE),
        };
        materialize_deferred(dest);
        dest.ensure_gl_orientation();
        if dest.format == TexFormat::Rgba32F
            && matches!(dest.data, TexelData::U8(_))
            && !matches!(decoded, TexelData::U8(_))
        {
            dest.promote_u8_to_f32();
        }
        dest.ensure_writable();
        blit(
            &mut dest.data,
            dst_w,
            &decoded,
            w,
            (internal, internal),
            (x, y),
            (w, h),
        );
        Ok(())
    }

    /// Uploads one 3D level, honoring `UNPACK_IMAGE_HEIGHT` and `UNPACK_SKIP_IMAGES`.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_3d(
        &mut self,
        level: usize,
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
        src_format: u32,
        ty: TexDataType,
        data: Option<&[u8]>,
        unpack: UnpackParams,
    ) -> Result<(), u32> {
        let src = SrcFormat::from_gl(src_format).ok_or(GL_INVALID_ENUM)?;
        self.upload_src(
            0,
            level,
            width,
            height,
            depth.max(1),
            internal,
            src,
            ty,
            data,
            unpack,
            true,
        )
    }

    /// Replaces a sub-box of a 3D level, mirroring `texSubImage3D`.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_image_3d(
        &mut self,
        level: usize,
        x: u32,
        y: u32,
        z: u32,
        w: u32,
        h: u32,
        d: u32,
        src_format: u32,
        ty: TexDataType,
        data: &[u8],
        unpack: UnpackParams,
    ) -> Result<(), u32> {
        let src = SrcFormat::from_gl(src_format).ok_or(GL_INVALID_ENUM)?;
        let (dst_w, dst_h, dst_d, internal) = match self.faces.first().and_then(|l| l.get(level)) {
            Some(l) if l.width > 0 && l.height > 0 => (l.width, l.height, l.depth.max(1), l.format),
            Some(_) => {
                return if x == 0 && y == 0 && z == 0 && w == 0 && h == 0 && d == 0 {
                    Ok(())
                } else {
                    Err(GL_INVALID_VALUE)
                };
            }
            None => return Err(GL_INVALID_OPERATION),
        };
        if x.checked_add(w).is_none_or(|end| end > dst_w)
            || y.checked_add(h).is_none_or(|end| end > dst_h)
            || z.checked_add(d).is_none_or(|end| end > dst_d)
        {
            return Err(GL_INVALID_VALUE);
        }
        let decoded =
            decode_src_texels(w, h, d, src, ty, internal, Some(data), unpack, true, true)?;
        let Some(l) = self.faces.first_mut().and_then(|l| l.get_mut(level)) else {
            return Err(GL_INVALID_VALUE);
        };
        materialize_deferred(l);
        l.ensure_gl_orientation();
        if l.format == TexFormat::Rgba32F
            && matches!(l.data, TexelData::U8(_))
            && !matches!(decoded, TexelData::U8(_))
        {
            l.promote_u8_to_f32();
        }
        l.ensure_writable();
        let stride = dst_w as usize;
        for image in 0..d as usize {
            for row in 0..h as usize {
                for col in 0..w as usize {
                    let rgba = read_texel_fmt(
                        &decoded,
                        internal,
                        (image * h as usize + row) * w as usize + col,
                    );
                    let index = ((z as usize + image) * dst_h as usize + y as usize + row) * stride
                        + x as usize
                        + col;
                    write_texel_fmt(&mut l.data, internal, index, rgba);
                }
            }
        }
        Ok(())
    }

    /// Allocates a zeroed 3D mip chain, mirroring `texStorage3D`.
    pub fn storage_3d(
        &mut self,
        levels: u32,
        internal: TexFormat,
        width: u32,
        height: u32,
        depth: u32,
    ) -> Result<(), u32> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || depth > MAX_TEXTURE_DIM {
            return Err(GL_INVALID_VALUE);
        }
        let count = levels.max(1);
        // An array's layer count is not mipmapped, so only its image size bounds the levels.
        let max_dim = if self.target == TextureTarget::Tex2DArray {
            width.max(height)
        } else {
            width.max(height).max(depth)
        };
        if count as usize > MAX_MIP_LEVELS || count as usize > max_mip_levels(max_dim) {
            return Err(GL_INVALID_VALUE);
        }
        let is_float = internal.is_float() || internal.is_integer();
        let is_3d = self.target == TextureTarget::Tex3D;
        self.is_float = is_float;
        self.ensure_faces();
        self.immutable_levels = Some(count as usize);
        let Some(face) = self.faces.first_mut() else {
            return Err(GL_INVALID_VALUE);
        };
        face.clear();
        for level in 0..count {
            let w = mip_dim(width, level);
            let h = mip_dim(height, level);
            // Only a 3D texture halves z; a 2D array keeps every layer at every level.
            let d = if is_3d { mip_dim(depth, level) } else { depth };
            let mut allocated =
                MipLevel::new(w, h, d, internal, zeroed_for_format(w, h, d, internal));
            if let TexFormat::Compressed(cf) = internal {
                allocated.gl_internal_format = cf.gl_enum();
                allocated.gl_type = 0;
            }
            face.push(allocated);
        }
        Ok(())
    }

    /// Shared storage step for `upload_2d_src` and `upload_3d`. `is_3d` decides whether
    /// `UNPACK_SKIP_IMAGES`/`UNPACK_IMAGE_HEIGHT` apply, since ES 3.0 ignores them for 2D.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload_src(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
        src: SrcFormat,
        ty: TexDataType,
        data: Option<&[u8]>,
        unpack: UnpackParams,
        is_3d: bool,
    ) -> Result<(), u32> {
        if width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM || depth > MAX_TEXTURE_DIM {
            return Err(GL_INVALID_VALUE);
        }
        if face >= self.expected_faces() || level >= MAX_MIP_LEVELS {
            return Err(GL_INVALID_VALUE);
        }
        // `texImage2D(..., null)` on a 2D texture defers its zero fill: the level starts with an
        // empty payload that reads as zero texels and is materialized on the first write.
        if data.is_none()
            && !is_3d
            && depth == 1
            && self.target == TextureTarget::Tex2D
            && !internal.is_compressed()
        {
            let texels = (width as usize).saturating_mul(height as usize);
            return self.store_level(
                face,
                level,
                width,
                height,
                depth,
                internal,
                ty,
                deferred_payload(internal, texels),
            );
        }
        // A plain top-down RGBA upload needs no decode at all: one contiguous copy.
        if depth == 1 {
            if let Some(decoded) =
                direct_upload(width, height, internal, src, ty, data, unpack, is_3d)
            {
                return self.store_level(face, level, width, height, depth, internal, ty, decoded);
            }
        }
        let decoded = decode_src_texels(
            width, height, depth, src, ty, internal, data, unpack, true, is_3d,
        )?;
        self.store_level(face, level, width, height, depth, internal, ty, decoded)
    }

    /// Installs one decoded level and the storage flags every upload entry point sets.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn store_level(
        &mut self,
        face: usize,
        level: usize,
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
        ty: TexDataType,
        decoded: TexelData,
    ) -> Result<(), u32> {
        self.is_float = internal.is_float()
            || internal.is_integer()
            || matches!(
                ty,
                TexDataType::Float
                    | TexDataType::HalfFloat
                    | TexDataType::UnsignedInt10F11F11FRev
                    | TexDataType::UnsignedInt5999Rev
                    | TexDataType::Float32UnsignedInt248Rev
            );
        self.ensure_faces();
        let prev_gl = self.level_gl_format(face, level).unwrap_or((0, 0));
        let Some(levels) = self.faces.get_mut(face) else {
            return Err(GL_INVALID_VALUE);
        };
        ensure_levels(levels, level);
        // A deferred null upload carries an empty payload on purpose; packing it would turn
        // the zero-length payload into a one-texel allocation.
        let data = if decoded.byte_size() == 0 {
            decoded
        } else {
            pack_decoded(decoded, internal, width, height, depth)
        };
        let mut uploaded = MipLevel::new(width, height, depth.max(1), internal, data);
        uploaded.gl_internal_format = prev_gl.0;
        uploaded.gl_type = prev_gl.1;
        if level < levels.len() {
            levels[level] = uploaded;
        } else {
            levels.push(uploaded);
        }
        Ok(())
    }

    /// Copies one array layer as RGBA8 in top-down plane order.
    pub fn copy_layer_rgba8_flipped(&self, level: usize, layer: usize, out: &mut [u8]) -> bool {
        let Some(l) = self.faces.first().and_then(|f| f.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        if w == 0 || h == 0 || layer >= l.depth.max(1) as usize || out.len() < w * h * 4 {
            return false;
        }
        let base = layer * w * h;
        let flipped = l.y_flipped();
        for row in 0..h {
            let src = if flipped { row } else { h - 1 - row } * w;
            let dst = row * w * 4;
            for col in 0..w {
                let rgba = read_level_texel(l, base + src + col);
                let at = dst + col * 4;
                for (slot, v) in out[at..at + 4].iter_mut().zip(rgba) {
                    *slot = to_u8(v);
                }
            }
        }
        true
    }

    /// Uploads a top-down RGBA8 plane into one array layer.
    pub fn upload_layer_rgba8_flipped(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) {
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM || rgba.len() < (w * h * 4) as usize {
            return;
        }
        let count = (w * h) as usize;
        let mut flipped = Vec::with_capacity(count * 4);
        for row in 0..h as usize {
            let src = (h as usize - 1 - row) * w as usize * 4;
            flipped.extend_from_slice(&rgba[src..src + w as usize * 4]);
        }
        // An FBO writeback into an sRGB level keeps its tag, or sampling skips the decode.
        let format = self.srgb_level_tag(0, level).unwrap_or(TexFormat::Rgba8);
        self.store_layer(level, layer, w, h, format, TexelData::U8(Rc::new(flipped)));
    }

    /// The sRGB format an existing level carries, which an RGBA8 writeback must preserve.
    pub(super) fn srgb_level_tag(&self, face: usize, level: usize) -> Option<TexFormat> {
        self.level_format(face, level).filter(|f| f.is_srgb())
    }

    /// Restores the sRGB tag on a level just rewritten with sRGB-encoded RGBA8 bytes.
    pub(super) fn restore_srgb_tag(&mut self, face: usize, level: usize, tag: Option<TexFormat>) {
        let Some(tag) = tag else { return };
        if let Some(l) = self.faces.get_mut(face).and_then(|l| l.get_mut(level)) {
            l.format = tag;
        }
    }

    /// Copies one array layer as raw RGBA f32 in top-down plane order.
    pub fn copy_layer_rgba32f_flipped(&self, level: usize, layer: usize, out: &mut [f32]) -> bool {
        let Some(l) = self.faces.first().and_then(|f| f.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        if w == 0 || h == 0 || layer >= l.depth.max(1) as usize || out.len() < w * h * 4 {
            return false;
        }
        let base = layer * w * h;
        let flipped = l.y_flipped();
        for row in 0..h {
            let src = if flipped { row } else { h - 1 - row } * w;
            let dst = row * w * 4;
            for col in 0..w {
                let at = dst + col * 4;
                out[at..at + 4].copy_from_slice(&read_level_texel(l, base + src + col));
            }
        }
        true
    }

    /// Uploads a top-down RGBA32F plane into one array layer.
    pub fn upload_layer_rgba32f_flipped(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        rgba: &[f32],
    ) {
        let count = (w as usize) * (h as usize) * 4;
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let existing = self.level_format(0, level);
        if existing == Some(TexFormat::R32F) {
            let mut flipped = Vec::with_capacity((w as usize) * (h as usize));
            for row in 0..h as usize {
                let src = (h as usize - 1 - row) * w as usize * 4;
                for col in 0..w as usize {
                    flipped.push(rgba[src + col * 4]);
                }
            }
            self.store_layer(
                level,
                layer,
                w,
                h,
                TexFormat::R32F,
                TexelData::R32F(flipped),
            );
            return;
        }
        if existing == Some(TexFormat::Rg32F) {
            let mut flipped = Vec::with_capacity((w as usize) * (h as usize) * 2);
            for row in 0..h as usize {
                let src = (h as usize - 1 - row) * w as usize * 4;
                for col in 0..w as usize {
                    flipped.push(rgba[src + col * 4]);
                    flipped.push(rgba[src + col * 4 + 1]);
                }
            }
            self.store_layer(
                level,
                layer,
                w,
                h,
                TexFormat::Rg32F,
                TexelData::Rg32F(flipped),
            );
            return;
        }
        let mut flipped = Vec::with_capacity(count);
        for row in 0..h as usize {
            let src = (h as usize - 1 - row) * w as usize * 4;
            flipped.extend_from_slice(&rgba[src..src + w as usize * 4]);
        }
        self.store_layer(
            level,
            layer,
            w,
            h,
            TexFormat::Rgba32F,
            TexelData::F32(Rc::new(flipped)),
        );
    }

    /// Uploads a top-down RGBA16F plane into one array layer.
    pub fn upload_layer_rgba16f_flipped(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        rgba: &[f32],
    ) {
        let count = (w as usize) * (h as usize) * 4;
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let mut half = Vec::with_capacity(count);
        for row in 0..h as usize {
            let src = (h as usize - 1 - row) * w as usize * 4;
            half.extend(
                rgba[src..src + w as usize * 4]
                    .iter()
                    .map(|v| f32_to_f16(*v)),
            );
        }
        self.store_layer(
            level,
            layer,
            w,
            h,
            TexFormat::Rgba16F,
            TexelData::F16(Rc::new(half)),
        );
    }

    /// Uploads a top-down RGBA16F plane into one array layer under one gl channel mask.
    pub fn upload_layer_rgba16f_flipped_masked(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        rgba: &[f32],
        channels: u8,
    ) {
        let count = (w as usize) * (h as usize) * 4;
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM || rgba.len() < count {
            return;
        }
        let mut half = vec![0u16; count];
        encode_f16_flipped_masked(&mut half, rgba, w as usize, h as usize, channels);
        self.store_layer(
            level,
            layer,
            w,
            h,
            TexFormat::Rgba16F,
            TexelData::F16(Rc::new(half)),
        );
    }

    /// Copies one array layer's red channel as f32 depth in top-down plane order.
    pub fn copy_layer_depth_f32_flipped(
        &self,
        level: usize,
        layer: usize,
        out: &mut [f32],
    ) -> bool {
        let Some(l) = self.faces.first().and_then(|f| f.get(level)) else {
            return false;
        };
        let (w, h) = (l.width as usize, l.height as usize);
        if w == 0 || h == 0 || layer >= l.depth.max(1) as usize || out.len() < w * h {
            return false;
        }
        let base = layer * w * h;
        let flipped = l.y_flipped();
        for row in 0..h {
            let src = if flipped { row } else { h - 1 - row } * w;
            let dst = row * w;
            for col in 0..w {
                out[dst + col] = read_level_texel(l, base + src + col)[0];
            }
        }
        true
    }

    /// Uploads a top-down depth plane into one array layer as `[d, d, d, 1]`.
    pub fn upload_layer_depth_f32_flipped(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        depth: &[f32],
    ) {
        let texels = (w as usize) * (h as usize);
        if w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM || depth.len() < texels {
            return;
        }
        let mut flipped = Vec::with_capacity(texels);
        for row in 0..h as usize {
            let src = (h as usize - 1 - row) * w as usize;
            flipped.extend_from_slice(&depth[src..src + w as usize]);
        }
        self.store_layer(
            level,
            layer,
            w,
            h,
            TexFormat::Depth32F,
            TexelData::Depth(Rc::new(flipped)),
        );
    }

    /// Writes one flipped plane into a layer, growing the level to hold `layer + 1` images.
    pub(super) fn store_layer(
        &mut self,
        level: usize,
        layer: usize,
        w: u32,
        h: u32,
        format: TexFormat,
        plane: TexelData,
    ) {
        if level >= MAX_MIP_LEVELS {
            return;
        }
        self.ensure_faces();
        let Some(levels) = self.faces.first_mut() else {
            return;
        };
        ensure_levels(levels, level);
        if levels.len() <= level {
            levels.push(MipLevel::empty());
        }
        let depth = (layer + 1) as u32;
        let prev_gl = levels
            .get(level)
            .map_or((0, 0), |l| (l.gl_internal_format, l.gl_type));
        let Some(slot) = levels.get_mut(level) else {
            return;
        };
        if slot.width != w || slot.height != h || slot.depth.max(1) < depth {
            let old = core::mem::replace(slot, MipLevel::empty());
            let same_image = old.width == w && old.height == h && old.depth.max(1) > 0;
            let old_layers = if same_image {
                (old.width as usize)
                    .saturating_mul(old.height as usize)
                    .saturating_mul(old.depth.max(1) as usize)
            } else {
                0
            };
            let mut new_slot =
                MipLevel::new(w, h, depth, format, zeroed_for_format(w, h, depth, format));
            new_slot.gl_internal_format = prev_gl.0;
            new_slot.gl_type = prev_gl.1;
            if old_layers != 0 {
                // Existing array layers keep their bytes when a new layer grows the level.
                if new_slot.format == TexFormat::Rgba32F
                    && matches!(new_slot.data, TexelData::U8(_))
                    && !matches!(old.data, TexelData::U8(_))
                {
                    new_slot.promote_u8_to_f32();
                }
                new_slot.ensure_writable();
                for index in 0..old_layers {
                    let texel = read_texel_fmt(&old.data, old.format, index);
                    write_texel_fmt(&mut new_slot.data, format, index, texel);
                }
            }
            *slot = new_slot;
        }
        if slot.format == TexFormat::Rgba32F
            && matches!(slot.data, TexelData::U8(_))
            && !matches!(plane, TexelData::U8(_))
        {
            slot.promote_u8_to_f32();
        }
        slot.ensure_writable();
        let dst_format = slot.format;
        let base = layer * (w as usize) * (h as usize);
        for i in 0..(w as usize) * (h as usize) {
            let texel = read_texel_fmt(&plane, format, i);
            write_texel_fmt(&mut slot.data, dst_format, base + i, texel);
        }
        let data = core::mem::replace(&mut slot.data, TexelData::U8(Rc::new(Vec::new())));
        slot.data = pack_decoded(data, format, w, h, depth);
    }

    /// Bytes an RGBA upload of `width x height` needs: four channels of 1 or 4 bytes.
    pub fn estimate_upload_bytes(width: u32, height: u32, is_float: bool) -> usize {
        let texels = (width as usize).saturating_mul(height as usize);
        texels
            .saturating_mul(4)
            .saturating_mul(if is_float { 4 } else { 1 })
    }

    /// Bytes one stored texel occupies, exactly as `decode_src_texels` allocates it.
    pub fn storage_bytes_per_texel(internal: TexFormat, src_format: u32, ty: TexDataType) -> usize {
        if internal == TexFormat::R32F {
            return 4;
        }
        if internal == TexFormat::Rg32F {
            return 8;
        }
        if internal.stores_f16() {
            return 8;
        }
        if compact_rgba32f_source(internal, src_format, ty) {
            return 4;
        }
        let integer_src = is_integer_client_format(src_format);
        if decode_stores_f32(internal, integer_src, ty) {
            16
        } else {
            4
        }
    }

    /// Stored bytes one uploaded level of `internal` holds after the decoder packs it.
    pub fn estimate_stored_bytes(
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
        src_format: u32,
        ty: TexDataType,
    ) -> usize {
        let texels = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(depth.max(1) as usize);
        if internal.is_depth() {
            return texels.saturating_mul(4);
        }
        if internal == TexFormat::R32F {
            return texels.saturating_mul(4);
        }
        if internal == TexFormat::Rg32F {
            return texels.saturating_mul(8);
        }
        if internal.stores_f16() {
            return texels.saturating_mul(8);
        }
        if compact_rgba32f_source(internal, src_format, ty) {
            return texels.saturating_mul(4);
        }
        if decode_stores_f32(internal, is_integer_client_format(src_format), ty) {
            return texels.saturating_mul(16);
        }
        stored_level_bytes(internal, texels)
    }

    /// Stored bytes a zeroed level of `internal` holds, matching `allocate_storage_fmt`.
    pub fn estimate_storage_level_bytes(
        width: u32,
        height: u32,
        depth: u32,
        internal: TexFormat,
    ) -> usize {
        if let TexFormat::Compressed(cf) = internal {
            return cf
                .expected_bytes(width, height, depth.max(1))
                .unwrap_or(usize::MAX);
        }
        let texels = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(depth.max(1) as usize);
        if internal == TexFormat::Rgba32F {
            return texels.saturating_mul(4);
        }
        stored_level_bytes(internal, texels)
    }

    /// Visits every `(face, level, w, h, d, format)` `generate_mipmaps` regenerates.
    fn generated_mip_levels(&self, mut visit: impl FnMut(usize, usize, u32, u32, u32, TexFormat)) {
        let base = self.effective_base_level();
        let last = self.effective_max_level();
        if base > last {
            return;
        }
        let is_3d = self.target == TextureTarget::Tex3D;
        for (face_index, face) in self.faces.iter().enumerate() {
            let Some(base_level) = face.get(base) else {
                continue;
            };
            if base_level.width == 0 || base_level.height == 0 {
                continue;
            }
            let format = base_level.format;
            let (mut w, mut h, mut d) =
                (base_level.width, base_level.height, base_level.depth.max(1));
            let mut level = base + 1;
            while level <= last {
                if w <= 1 && h <= 1 && (!is_3d || d <= 1) {
                    break;
                }
                w = (w / 2).max(1);
                h = (h / 2).max(1);
                if is_3d {
                    d = (d / 2).max(1);
                }
                visit(face_index, level, w, h, d, format);
                level += 1;
            }
        }
    }

    /// Bytes the generated `base + 1..=stop` levels add, replacing any existing levels.
    pub fn estimate_mipmap_delta_bytes(&self) -> usize {
        let mut total = 0usize;
        self.generated_mip_levels(|_, _, w, h, d, format| {
            let texels = (w as usize)
                .saturating_mul(h as usize)
                .saturating_mul(d as usize);
            total = total.saturating_add(stored_level_bytes(format, texels));
        });
        total
    }

    /// Bytes held by existing levels that `generate_mipmaps` overwrites.
    pub fn existing_generated_mipmap_bytes(&self) -> usize {
        let mut total = 0usize;
        self.generated_mip_levels(|face_index, level, _, _, _, _| {
            if let Some(existing) = self.faces.get(face_index).and_then(|f| f.get(level)) {
                total = total.saturating_add(existing.data.byte_size());
            }
        });
        total
    }

    /// Bytes held by one level, or `0` when it is not allocated. A deferred level reports
    /// the zero payload it will allocate.
    pub fn level_bytes(&self, face: usize, level: usize) -> usize {
        match self.faces.get(face).and_then(|l| l.get(level)) {
            Some(l) => level_accounted_bytes(l),
            None => 0,
        }
    }

    /// Extra bytes a partial write would retain by expanding one level to RGBA storage.
    pub fn level_writable_extra_bytes(&self, face: usize, level: usize) -> usize {
        let Some(l) = self.faces.get(face).and_then(|l| l.get(level)) else {
            return 0;
        };
        // A deferred level already charges its zero payload, so only the expansion above
        // that payload is extra.
        l.writable_extra_bytes()
            .saturating_sub(deferred_level_bytes(l))
    }

    /// Float storage flag of one level, or `None` when it is not allocated.
    pub fn level_is_float(&self, face: usize, level: usize) -> Option<bool> {
        self.faces
            .get(face)
            .and_then(|l| l.get(level))
            .map(|l| l.data.stores_float())
    }

    /// True when one `Rgba32F` level stores normalized bytes until a float write promotes it.
    pub fn level_is_compact_u8_float(&self, face: usize, level: usize) -> bool {
        self.faces
            .get(face)
            .and_then(|l| l.get(level))
            .is_some_and(|l| l.format == TexFormat::Rgba32F && matches!(l.data, TexelData::U8(_)))
    }

    /// Internal format of one allocated, non-empty level, or `None` when it has no texels.
    pub fn level_format(&self, face: usize, level: usize) -> Option<TexFormat> {
        self.faces
            .get(face)?
            .get(level)
            .filter(|l| l.width > 0 && l.height > 0)
            .map(|l| l.format)
    }

    /// True when one level stores `f32` texels (16 B each) rather than `u8` texels (4 B).
    pub fn is_float_or_int_level(&self, face: usize, level: usize) -> bool {
        self.faces
            .get(face)
            .and_then(|l| l.get(level))
            .is_some_and(|l| l.data.stores_float())
    }

    /// True when `face` holds an allocated level at `level`.
    pub fn has_level(&self, face: usize, level: usize) -> bool {
        self.faces.get(face).is_some_and(|l| level < l.len())
    }

    /// Test-only view of one level, for inspecting storage layout and orientation.
    #[cfg(test)]
    pub(crate) fn test_level(&self, face: usize, level: usize) -> Option<&MipLevel> {
        self.faces.get(face)?.get(level)
    }

    /// Stored dimensions of `face` at `level`, or `None` when the slot is missing or empty.
    pub fn level_dims(&self, face: usize, level: usize) -> Option<(u32, u32)> {
        let lv = self.faces.get(face)?.get(level)?;
        (lv.width > 0 && lv.height > 0).then_some((lv.width, lv.height))
    }

    /// Images stored by `face` at `level`: layers for a 2D array, depth for 3D, else `0`.
    pub fn level_depth(&self, face: usize, level: usize) -> u32 {
        match self.faces.get(face).and_then(|l| l.get(level)) {
            Some(l) if l.width > 0 && l.height > 0 => l.depth.max(1),
            _ => 0,
        }
    }

    /// True when face 0 holds a level 0 with texels; an empty or `0x0` slot is incomplete.
    pub(super) fn has_base_texels(&self) -> bool {
        self.faces
            .first()
            .and_then(|f| f.first())
            .is_some_and(|l| l.width > 0 && l.height > 0)
    }

    /// True when the texture is complete for sampling, mirroring GL texture completeness.
    pub fn is_complete(&self, webgl2: bool) -> bool {
        self.is_complete_with_sampler(&self.sampler, webgl2)
    }

    /// True when linear filtering of `sampler`'s base level is allowed by the API and the
    /// enabled float-linear extensions for that level's format.
    pub fn linear_filter_complete(
        &self,
        sampler: &SamplerState,
        api: GlApi,
        oes_texture_float_linear: bool,
        oes_texture_half_float_linear: bool,
    ) -> bool {
        let Some(first) = self.faces.first().and_then(|f| f.get(sampler.base_level)) else {
            return false;
        };
        if first.width == 0 || first.height == 0 {
            return false;
        }
        // Depth textures have their own filtering rules (WebGL 2 depth textures are linear
        // filterable) and never require OES_texture_float_linear.
        if first.format.is_depth() {
            return true;
        }
        let (gl_ifmt, gl_ty) = (first.gl_internal_format, first.gl_type);
        let is_float32 = matches!(
            first.format,
            TexFormat::Rgba32F | TexFormat::R32F | TexFormat::Rg32F
        ) || matches!(
            gl_ifmt,
            crate::gl_enums::RGBA32F
                | crate::gl_enums::RGB32F
                | crate::gl_enums::RG32F
                | crate::gl_enums::R32F
        ) || (api == GlApi::WebGl1 && gl_ty == crate::gl_enums::FLOAT);
        if is_float32 {
            return oes_texture_float_linear;
        }
        let is_half = first.format == TexFormat::Rgba16F
            || matches!(
                gl_ty,
                crate::gl_enums::HALF_FLOAT | crate::gl_enums::HALF_FLOAT_OES
            );
        if is_half && api == GlApi::WebGl1 {
            return oes_texture_half_float_linear;
        }
        true
    }

    /// `is_complete` judged with `sampler`, which is the bound sampler object when one is set.
    pub fn is_complete_with_sampler(&self, sampler: &SamplerState, webgl2: bool) -> bool {
        let faces = self.expected_faces();
        if self.faces.len() < faces {
            return false;
        }
        let base = sampler.base_level;
        let Some(first) = self.faces.first().and_then(|f| f.get(base)) else {
            return false;
        };
        let (w, h) = (first.width, first.height);
        if w == 0 || h == 0 {
            return false;
        }
        // Every face must carry the same base size; a cube map also needs it square.
        for face in 1..faces {
            match self.faces.get(face).and_then(|f| f.get(base)) {
                Some(l) if l.width == w && l.height == h => {}
                _ => return false,
            }
        }
        if self.target == TextureTarget::CubeMap && w != h {
            return false;
        }
        if sampler.mip_filter != MipFilterMode::None
            && !self.mip_chain_complete(faces, base, w, h, sampler)
        {
            return false;
        }
        if !webgl2 && !(w.is_power_of_two() && h.is_power_of_two()) {
            let clamped =
                sampler.wrap_s == WrapMode::ClampToEdge && sampler.wrap_t == WrapMode::ClampToEdge;
            if sampler.mip_filter != MipFilterMode::None || !clamped {
                return false;
            }
        }
        true
    }

    /// True when every face carries a matching square level 0, mirroring cube completeness.
    pub fn is_cube_complete(&self) -> bool {
        if self.target != TextureTarget::CubeMap || self.faces.len() < 6 {
            return false;
        }
        let Some(first) = self.faces.first().and_then(|f| f.first()) else {
            return false;
        };
        let (w, h) = (first.width, first.height);
        if w == 0 || h == 0 || w != h {
            return false;
        }
        // Formats collapse to the float tag: compact U8 and F32 RGBA32F faces both match.
        let float = first.format.is_float();
        self.faces.iter().take(6).all(|face| match face.first() {
            Some(l) => l.width == w && l.height == h && l.format.is_float() == float,
            None => false,
        })
    }

    /// Last level completeness requires, `q = min(p, max_level)` per ES 3.0 §3.8.13.
    pub(super) fn last_required_level(
        &self,
        base: usize,
        width: u32,
        height: u32,
        sampler: &SamplerState,
    ) -> usize {
        let p = match self.immutable_levels {
            // Immutable storage fixes `p` at `levels - 1`, which also caps `max_level`.
            Some(levels) => levels.saturating_sub(1),
            None => base + width.max(height).max(1).ilog2() as usize,
        };
        p.min(sampler.max_level).max(base)
    }

    /// True when every face holds the levels `base..=q` the sampler requires.
    pub(super) fn mip_chain_complete(
        &self,
        faces: usize,
        base: usize,
        width: u32,
        height: u32,
        sampler: &SamplerState,
    ) -> bool {
        let last = self.last_required_level(base, width, height, sampler);
        let (mut w, mut h) = (width, height);
        let mut level = base;
        while level < last {
            level += 1;
            w = (w / 2).max(1);
            h = (h / 2).max(1);
            for face in 0..faces {
                match self.faces.get(face).and_then(|f| f.get(level)) {
                    Some(l) if l.width == w && l.height == h => {}
                    _ => return false,
                }
            }
        }
        true
    }

    /// Dimensions of `face` at the sampler's base level, or `(0, 0)` when absent.
    pub(super) fn sampled_base_dims(&self, face: usize, state: &SamplerState) -> (u32, u32) {
        let Some(levels) = self.faces.get(face) else {
            return (0, 0);
        };
        let base = state.level_range(levels.len()).0;
        match levels.get(base) {
            Some(l) => (l.width, l.height),
            None => (0, 0),
        }
    }

    /// The sampler's reachable level slice of `face`, without its base dimensions.
    pub(super) fn level_window_slice(
        &self,
        face: usize,
        state: &SamplerState,
    ) -> Option<&[MipLevel]> {
        let levels = self.faces.get(face).filter(|l| !l.is_empty())?;
        // The default sampler reaches the whole chain; skip the clamp math and range `get`.
        let last = levels.len() - 1;
        if state.base_level == 0 && state.max_level >= last {
            return Some(levels);
        }
        let (base, max) = state.level_range(levels.len());
        // `level_range` always yields a valid non-empty window; `get` keeps the range slice
        // panic path out of the hot samplers.
        levels.get(base..=max)
    }

    /// The sampler's reachable level slice of `face` plus its base dimensions.
    pub(super) fn level_window(
        &self,
        face: usize,
        state: &SamplerState,
    ) -> Option<(&[MipLevel], (u32, u32))> {
        let window = self.level_window_slice(face, state)?;
        let l = window.first()?;
        Some((window, (l.width, l.height)))
    }

    /// Samples face 0 with one uniform 2x2 quad LOD derived from `u`/`v` derivatives.
    #[inline(always)]
    pub fn sample_2d(&self, state: &SamplerState, u: Lane4, v: Lane4) -> [Lane4; 4] {
        let mut color = self.sample_2d_raw(state, u, v);
        swizzle_depth_lanes(&mut color, self.depth_red_only(state));
        color
    }

    /// Body of [`Texture::sample_2d`] before the WebGL 2 depth swizzle.
    #[inline(always)]
    fn sample_2d_raw(&self, state: &SamplerState, u: Lane4, v: Lane4) -> [Lane4; 4] {
        let Some(levels) = self.faces.first().filter(|f| !f.is_empty()) else {
            return opaque_black();
        };
        let (base, max) = state.level_range(levels.len());
        let window = &levels[base..=max];
        let (w, h) = (window[0].width, window[0].height);
        if w == 0 || h == 0 {
            return opaque_black();
        }
        let us = u.to_f32s();
        let vs = v.to_f32s();
        // Without a mip filter only the base level is reachable, so no LOD is needed.
        if state.mip_filter == MipFilterMode::None {
            return sample_level0_quad(&window[0], us, vs, state, w, h);
        }
        // A single-level window clamps every LOD to 0, so skip the log2 as well.
        if window.len() <= 1 {
            return sample_single_level_quad(&window[0], us, vs, state, w, h);
        }
        if let Some(exp_offset) = nearest_mip_exp_offset(state, window.len() - 1) {
            let rho_sq =
                quad_rho_sq_scaled(u, v, Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
            let idx = nearest_mip_level_from_rho_sq(rho_sq, exp_offset, window.len() - 1);
            return sample_level_quad(
                &window[idx],
                us,
                vs,
                state.min_filter,
                state.wrap_s,
                state.wrap_t,
            );
        }
        // Hardware samples a 2x2 quad at one LOD; never fall back to per-lane mip selection.
        let lod = state.implicit_lod(u, v, w, h);
        sample_levels_quad(window, us, vs, state, lod)
    }

    /// Samples face 0 at an explicit per-lane mip level.
    #[inline(never)]
    pub fn sample_2d_lod(
        &self,
        state: &SamplerState,
        u: Lane4,
        v: Lane4,
        lod: Lane4,
    ) -> [Lane4; 4] {
        let mut color = self.sample_2d_lod_raw(state, u, v, lod);
        swizzle_depth_lanes(&mut color, self.depth_red_only(state));
        color
    }

    /// Body of [`Texture::sample_2d_lod`] before the WebGL 2 depth swizzle.
    #[inline(never)]
    fn sample_2d_lod_raw(
        &self,
        state: &SamplerState,
        u: Lane4,
        v: Lane4,
        lod: Lane4,
    ) -> [Lane4; 4] {
        let Some(levels) = self.faces.first().filter(|f| !f.is_empty()) else {
            return opaque_black();
        };
        let (base, max) = state.level_range(levels.len());
        let Some(window) = levels.get(base..=max) else {
            return opaque_black();
        };
        let Some(first) = window.first() else {
            return opaque_black();
        };
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if window.len() <= 1 && state.min_filter == state.mag_filter {
            let filter = state.min_filter;
            if state.wrap_s == WrapMode::ClampToEdge && state.wrap_t == WrapMode::ClampToEdge {
                let v = if first.y_flipped() {
                    Lane4::splat_f32(1.0).sub(v)
                } else {
                    v
                };
                if let Some(color) = sample_depth_clamp_quad_4(first, filter, u, v) {
                    return color;
                }
            }
            if let Some(color) = sample_f16_single_level_quad(first, state, filter, u, v) {
                return color;
            }
        }
        let l0 = state.clamp_lod(lane_f32(lod, 0));
        let l1 = state.clamp_lod(lane_f32(lod, 1));
        let l2 = state.clamp_lod(lane_f32(lod, 2));
        let l3 = state.clamp_lod(lane_f32(lod, 3));
        // A non-finite or non-positive LOD selects the mag filter, as in `sample_face_lod`.
        let mag = |l: f32| !l.is_finite() || l <= 0.0;
        let (m0, m1, m2, m3) = (mag(l0), mag(l1), mag(l2), mag(l3));
        if m0 && m1 && m2 && m3 {
            let filter = state.mag_filter;
            return sample_level_lanes(first, u, v, filter, state.wrap_s, state.wrap_t);
        }
        if m0 || m1 || m2 || m3 {
            if state.min_filter != state.mag_filter || state.mip_filter == MipFilterMode::Linear {
                return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
            }
            if state.mip_filter == MipFilterMode::None {
                return sample_level_lanes(
                    first,
                    u,
                    v,
                    state.min_filter,
                    state.wrap_s,
                    state.wrap_t,
                );
            }
        }
        let max_level = window.len().saturating_sub(1);
        let max_f = max_level as f32;
        let c0 = if m0 { 0.0 } else { l0.min(max_f) };
        let c1 = if m1 { 0.0 } else { l1.min(max_f) };
        let c2 = if m2 { 0.0 } else { l2.min(max_f) };
        let c3 = if m3 { 0.0 } else { l3.min(max_f) };
        match state.mip_filter {
            MipFilterMode::None => {
                sample_level_lanes(first, u, v, state.min_filter, state.wrap_s, state.wrap_t)
            }
            MipFilterMode::Nearest => {
                let i0 = nearest_level(c0, max_level);
                let i1 = nearest_level(c1, max_level);
                let i2 = nearest_level(c2, max_level);
                let i3 = nearest_level(c3, max_level);
                if i0 != i1 || i0 != i2 || i0 != i3 {
                    return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
                }
                let Some(level) = window.get(i0) else {
                    return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
                };
                let filter = state.min_filter;
                sample_level_lanes(level, u, v, filter, state.wrap_s, state.wrap_t)
            }
            MipFilterMode::Linear => {
                let lo0 = (c0.floor() as usize).min(max_level);
                let lo1 = (c1.floor() as usize).min(max_level);
                let lo2 = (c2.floor() as usize).min(max_level);
                let lo3 = (c3.floor() as usize).min(max_level);
                if lo0 != lo1 || lo0 != lo2 || lo0 != lo3 {
                    return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
                }
                let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
                let filter = state.min_filter;
                let Some(level) = window.get(lo0) else {
                    return self.sample_lanes_lod(u.to_f32s(), v.to_f32s(), lod.to_f32s(), state);
                };
                let hi = (lo0 + 1).min(max_level);
                if hi == lo0 {
                    return sample_level_lanes(level, u, v, filter, wrap_s, wrap_t);
                }
                let Some(high) = window.get(hi) else {
                    return sample_level_lanes(level, u, v, filter, wrap_s, wrap_t);
                };
                let lo_f = lo0 as f32;
                let f = Lane4::from_f32s(c0 - lo_f, c1 - lo_f, c2 - lo_f, c3 - lo_f);
                sample_level_lanes_blend(level, high, u, v, filter, wrap_s, wrap_t, f)
            }
        }
    }

    /// Per-lane `sample_face_lod`, used only when a quad straddles a mip boundary.
    #[inline(never)]
    pub(super) fn sample_lanes_lod(
        &self,
        u: [f32; 4],
        v: [f32; 4],
        lod: [f32; 4],
        state: &SamplerState,
    ) -> [Lane4; 4] {
        sample_lanes_lod_impl(self, u, v, lod, state)
    }

    /// Samples a cube map with the GL ES 2.0 major-axis face selection table.
    pub fn sample_cube(&self, state: &SamplerState, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        let mut color = self.sample_cube_raw(state, x, y, z);
        swizzle_depth_lanes(&mut color, self.depth_red_only(state));
        color
    }

    /// Body of [`Texture::sample_cube`] before the WebGL 2 depth swizzle.
    fn sample_cube_raw(&self, state: &SamplerState, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        if self.faces.len() < 6 || !self.has_base_texels() {
            return opaque_black();
        }
        let x16 = Lane16([x, Lane4::zero(), Lane4::zero(), Lane4::zero()]);
        let y16 = Lane16([y, Lane4::zero(), Lane4::zero(), Lane4::zero()]);
        let z16 = Lane16([z, Lane4::zero(), Lane4::zero(), Lane4::zero()]);
        let mut out = [Lane16::zero(); 4];
        if cube_face16::CUBE_FACE16_BATCH[1](self, state, &x16, &y16, &z16, None, 1, &mut out) {
            return [out[0].0[0], out[1].0[0], out[2].0[0], out[3].0[0]];
        }
        let (faces, ss, ts) = cube_face_lanes(x, y, z);
        let ls = if state.mip_filter == MipFilterMode::None && state.min_filter == state.mag_filter
        {
            [0.0; 4]
        } else {
            let (w, h) = self.sampled_base_dims(0, state);
            cube_implicit_lod_quad(state, w, h, x, y, z).to_f32s()
        };
        sample_cube_lod_from_lanes(self, state, faces, ss, ts, ls)
    }

    /// Cross-face and non-POT cube quads: scalar per-lane sampling, kept out of the
    /// same-face fast path's frame.
    #[cold]
    #[inline(never)]
    pub(super) fn sample_cube_quad_into(
        &self,
        state: &SamplerState,
        x: Lane4,
        y: Lane4,
        z: Lane4,
        out: &mut [Lane16; 4],
        q: usize,
    ) {
        let (faces, ss, ts) = cube_face_lanes(x, y, z);
        let ls = if state.mip_filter == MipFilterMode::None && state.min_filter == state.mag_filter
        {
            [0.0; 4]
        } else {
            let (w, h) = self.sampled_base_dims(0, state);
            cube_implicit_lod_quad(state, w, h, x, y, z).to_f32s()
        };
        let color = sample_cube_lod_from_lanes(self, state, faces, ss, ts, ls);
        write_quad_into(out, q, color);
    }

    /// Samples one cube quad at an explicit per-lane LOD straight into quad `q` of `out`.
    /// The quad's direction lanes are read from the batch pointers so the signature carries
    /// no vector parameters and the fallback can reload them after the fast-path call.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_cube_lod_quad_into(
        &self,
        state: &SamplerState,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        out: &mut [Lane16; 4],
        q: usize,
    ) {
        let q = q & 3;
        let (faces, ss, ts) = cube_face_lanes(x.0[q], y.0[q], z.0[q]);
        let color = sample_cube_lod_from_lanes(self, state, faces, ss, ts, lod.0[q].to_f32s());
        write_quad_into(out, q, color);
    }

    /// Unfiltered integer texel fetch at `(x, y)` and mip `lod`; out-of-range texels read
    /// `[0, 0, 0, 0]` per ES 3.0 §8.9.2, matching the batched 16-lane fetch. Coordinates
    /// and level selectors arrive as raw 32-bit integer lane bits.
    pub fn texel_fetch_2d(&self, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        let levels = match self.faces.first() {
            Some(l) if !l.is_empty() => l,
            _ => return opaque_black(),
        };
        if lod.to_u32s().iter().all(|&v| v == 0) {
            if let Some(level) = levels.first() {
                let w = level.width as usize;
                let h = level.height as usize;
                let count = w.saturating_mul(h);
                match &level.data {
                    TexelData::F32(data)
                        if !level.is_srgb() && count != 0 && !level.y_flipped() =>
                    {
                        if let Some(pixels) = data.as_chunks::<4>().0.get(..count) {
                            return texel_fetch_f32_quad(pixels, w, h, x, y);
                        }
                    }
                    TexelData::U8(bytes)
                        if count != 0 && !level.y_flipped() && !level.format.is_u8_integer() =>
                    {
                        if let Some(pixels) = bytes.as_chunks::<4>().0.get(..count) {
                            return if level.is_srgb() {
                                texel_fetch_srgb_u8_quad(pixels, w, h, x, y)
                            } else {
                                texel_fetch_u8_quad(pixels, w, h, x, y)
                            };
                        }
                    }
                    _ => {}
                }
            }
        }
        let xs = x.to_i32s();
        let ys = y.to_i32s();
        let ls = lod.to_i32s();
        let mut px = [Lane4::zero(); 4];
        for lane in 0..4 {
            let idx = if ls[lane] < 0 {
                0
            } else {
                (ls[lane] as usize).min(levels.len() - 1)
            };
            let Some(level) = levels.get(idx) else {
                continue;
            };
            let (xi, yi) = (i64::from(xs[lane]), i64::from(ys[lane]));
            if xi < 0 || yi < 0 || xi >= level.width as i64 || yi >= level.height as i64 {
                continue;
            }
            let yi = if level.y_flipped() {
                level.height as i64 - 1 - yi
            } else {
                yi
            };
            px[lane] =
                read_level_srgb_lane(level, yi as usize * level.width as usize + xi as usize);
        }
        Lane4::transpose4(px)
    }

    /// Dimensions of face 0 at mip `lod` relative to `TEXTURE_BASE_LEVEL`.
    pub fn size_at_lod(&self, lod: i32) -> (f32, f32) {
        let levels = match self.faces.first() {
            Some(l) if !l.is_empty() => l,
            _ => return (0.0, 0.0),
        };
        if lod < 0 {
            return (0.0, 0.0);
        }
        let base = self.effective_base_level();
        let idx = base.saturating_add(lod as usize);
        let level = if base == 0 {
            levels.get(idx.min(levels.len() - 1))
        } else {
            levels.get(idx)
        };
        match level {
            Some(l) => (l.width as f32, l.height as f32),
            None => (0.0, 0.0),
        }
    }

    pub(super) fn sample_face_lod(
        &self,
        face: usize,
        s: f32,
        t: f32,
        lod: f32,
        state: &SamplerState,
    ) -> [f32; 4] {
        let color = self.sample_face_lod_raw(face, s, t, lod, state);
        swizzle_depth_f32(color, self.depth_red_only(state))
    }

    /// Body of [`Texture::sample_face_lod`] before the WebGL 2 depth swizzle.
    fn sample_face_lod_raw(
        &self,
        face: usize,
        s: f32,
        t: f32,
        lod: f32,
        state: &SamplerState,
    ) -> [f32; 4] {
        if self.target == TextureTarget::CubeMap {
            return sample_cube_lod(self, state, face, s, t, lod);
        }
        let levels = match self.faces.get(face) {
            Some(l) if !l.is_empty() => l,
            _ => return [0.0, 0.0, 0.0, 1.0],
        };
        let (base, max) = state.level_range(levels.len());
        let lod = if lod.is_finite() {
            state.clamp_lod(lod).max(0.0)
        } else {
            0.0
        };
        let Some(base_level) = levels.get(base) else {
            return [0.0, 0.0, 0.0, 1.0];
        };
        let sample = |level: &MipLevel, filter: FilterMode| {
            let tv = if level.y_flipped() { 1.0 - t } else { t };
            sample_level(level, s, tv, filter, state.wrap_s, state.wrap_t)
        };
        if lod <= 0.0 {
            return sample(base_level, state.mag_filter);
        }
        // The LOD is measured from `base_level`, matching `glTexParameteri` semantics.
        let last = max - base;
        let lod = lod.min(last as f32);
        match state.mip_filter {
            MipFilterMode::None => sample(base_level, state.min_filter),
            MipFilterMode::Nearest => {
                let idx = base + nearest_level(lod, last);
                let Some(level) = levels.get(idx) else {
                    return [0.0, 0.0, 0.0, 1.0];
                };
                sample(level, state.min_filter)
            }
            MipFilterMode::Linear => {
                let lo = base + (lod.floor() as usize).min(last);
                let hi = (lo + 1).min(max);
                let f = lod - (lo - base) as f32;
                let Some(lo_level) = levels.get(lo) else {
                    return [0.0, 0.0, 0.0, 1.0];
                };
                let a = sample(lo_level, state.min_filter);
                let Some(hi_level) = levels.get(hi) else {
                    return a;
                };
                let b = sample(hi_level, state.min_filter);
                lerp4(a, b, f)
            }
        }
    }

    /// Samples a cube map at an explicit per-lane LOD, including trilinear mip blends.
    #[inline(never)]
    pub fn sample_cube_lod(
        &self,
        state: &SamplerState,
        x: Lane4,
        y: Lane4,
        z: Lane4,
        lod: Lane4,
    ) -> [Lane4; 4] {
        let mut color = self.sample_cube_lod_raw(state, x, y, z, lod);
        swizzle_depth_lanes(&mut color, self.depth_red_only(state));
        color
    }

    /// Body of [`Texture::sample_cube_lod`] before the WebGL 2 depth swizzle.
    #[inline(never)]
    fn sample_cube_lod_raw(
        &self,
        state: &SamplerState,
        x: Lane4,
        y: Lane4,
        z: Lane4,
        lod: Lane4,
    ) -> [Lane4; 4] {
        if self.faces.len() < 6 || !self.has_base_texels() {
            return opaque_black();
        }
        let x16 = Lane16([x, Lane4::zero(), Lane4::zero(), Lane4::zero()]);
        let y16 = Lane16([y, Lane4::zero(), Lane4::zero(), Lane4::zero()]);
        let z16 = Lane16([z, Lane4::zero(), Lane4::zero(), Lane4::zero()]);
        let lod16 = Lane16([lod, Lane4::zero(), Lane4::zero(), Lane4::zero()]);
        let mut out = [Lane16::zero(); 4];
        if cube_face16::CUBE_FACE16_BATCH[3](
            self,
            state,
            &x16,
            &y16,
            &z16,
            Some(&lod16),
            1,
            &mut out,
        ) {
            return [out[0].0[0], out[1].0[0], out[2].0[0], out[3].0[0]];
        }
        let (faces, ss, ts) = cube_face_lanes(x, y, z);
        sample_cube_lod_from_lanes(self, state, faces, ss, ts, lod.to_f32s())
    }
}

#[cfg(test)]
mod cube_simd_parity_tests {
    use super::*;

    #[derive(Clone, Copy, Debug)]
    enum FormatKind {
        U8,
        F16,
        F32,
    }

    type QuadDirs = ([f32; 4], [f32; 4], [f32; 4]);

    fn make_cube(kind: FormatKind, size: u32, levels: usize) -> Texture {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6usize {
            let (mut w, mut h) = (size, size);
            for level in 0..levels {
                match kind {
                    FormatKind::U8 => {
                        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
                        for y in 0..h {
                            for x in 0..w {
                                let base =
                                    (x * 37 + y * 53 + face as u32 * 29 + level as u32 * 17) as u8;
                                bytes.extend_from_slice(&[
                                    base,
                                    base.wrapping_mul(3),
                                    base.wrapping_add(91),
                                    255,
                                ]);
                            }
                        }
                        tex.upload_2d(
                            face,
                            level,
                            w,
                            h,
                            TexFormat::Rgba8,
                            TexDataType::UnsignedByte,
                            Some(&bytes),
                            UnpackParams::default(),
                        )
                        .expect("u8 cube upload");
                    }
                    FormatKind::F16 => {
                        let mut bytes = Vec::new();
                        for y in 0..h {
                            for x in 0..w {
                                let vals = [
                                    ((x as i32 * 3 + y as i32 * 5 + face as i32 + level as i32) % 7)
                                        as f32
                                        * 0.125
                                        - 0.25,
                                    ((x as i32 + y as i32 * 2 + face as i32 * 3) % 5) as f32 * 0.25
                                        - 0.5,
                                    ((x as i32 * 2 + y as i32 + face as i32) % 3) as f32 * 0.5
                                        - 0.25,
                                    if (x + y + face as u32).is_multiple_of(4) {
                                        0.5
                                    } else {
                                        1.0
                                    },
                                ];
                                for v in vals {
                                    bytes.extend_from_slice(&f32_to_f16(v).to_le_bytes());
                                }
                            }
                        }
                        tex.upload_2d(
                            face,
                            level,
                            w,
                            h,
                            TexFormat::Rgba16F,
                            TexDataType::HalfFloat,
                            Some(&bytes),
                            UnpackParams::default(),
                        )
                        .expect("f16 cube upload");
                    }
                    FormatKind::F32 => {
                        let mut vals = Vec::with_capacity((w * h * 4) as usize);
                        for y in 0..h {
                            for x in 0..w {
                                vals.extend_from_slice(&[
                                    ((x as i32 * 3 + y as i32 * 5 + face as i32 + level as i32) % 9)
                                        as f32
                                        * 0.125
                                        - 0.5,
                                    ((x as i32 + y as i32 * 2 + face as i32 * 3) % 7) as f32 * 0.25
                                        - 0.75,
                                    ((x as i32 * 2 + y as i32 + face as i32) % 5) as f32 * 0.5
                                        - 1.0,
                                    if (x + y + face as u32 + level as u32).is_multiple_of(3) {
                                        0.25
                                    } else {
                                        1.0
                                    },
                                ]);
                            }
                        }
                        tex.upload_rgba32f(face, level, w, h, &vals)
                            .expect("f32 cube upload");
                    }
                }
                w = (w / 2).max(1);
                h = (h / 2).max(1);
            }
        }
        tex
    }

    fn face_quad_dirs(face: usize, a: [f32; 4], b: [f32; 4]) -> QuadDirs {
        let mut xs = [0.0f32; 4];
        let mut ys = [0.0f32; 4];
        let mut zs = [0.0f32; 4];
        for lane in 0..4 {
            let (x, y, z) = match face {
                0 => (1.0, a[lane], b[lane]),
                1 => (-1.0, a[lane], b[lane]),
                2 => (a[lane], 1.0, b[lane]),
                3 => (a[lane], -1.0, b[lane]),
                4 => (a[lane], b[lane], 1.0),
                _ => (a[lane], b[lane], -1.0),
            };
            xs[lane] = x;
            ys[lane] = y;
            zs[lane] = z;
        }
        (xs, ys, zs)
    }

    fn cube_quads() -> Vec<QuadDirs> {
        let mut quads = Vec::new();
        for face in 0..6 {
            quads.push(face_quad_dirs(
                face,
                [-0.25, 0.125, 0.5, -0.5],
                [-0.5, 0.25, -0.125, 0.375],
            ));
            quads.push(face_quad_dirs(
                face,
                [0.75, -0.875, 0.875, -0.75],
                [-0.625, 0.625, -0.75, 0.75],
            ));
            quads.push(face_quad_dirs(
                face,
                [0.5, 0.25, -0.5, -0.25],
                [0.25, -0.5, 0.5, -0.25],
            ));
        }
        // Seams, corners, degenerate zeros, mixed signs and one general direction quad.
        quads.push((
            [1.0, 0.5, 1.0, 0.25],
            [0.5, 1.0, 0.25, 1.0],
            [0.25, 0.25, 0.5, 0.5],
        ));
        quads.push((
            [-1.0, 0.5, -1.0, -0.25],
            [0.5, -0.25, 0.25, -0.5],
            [0.25, 1.0, 0.5, -1.0],
        ));
        quads.push((
            [1.0, 1.0, 1.0, -1.0],
            [1.0, -1.0, 1.0, 1.0],
            [1.0, 1.0, -1.0, 1.0],
        ));
        quads.push((
            [0.0, 0.0, 0.0, -0.0],
            [0.0, -0.0, 0.0, 0.0],
            [0.0, 0.0, -0.0, 0.0],
        ));
        quads.push((
            [0.0, 1.0, 0.0, -1.0],
            [0.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ));
        quads.push((
            [1.0, -1.0, 1.0, -1.0],
            [0.125, 0.125, -0.25, -0.25],
            [0.5, -0.5, 0.25, -0.25],
        ));
        quads.push((
            [0.375, -0.3, 0.7, 0.125],
            [0.2, 0.4, -0.35, 0.6],
            [-0.5, 0.3, 0.2, -0.7],
        ));
        while quads.len() % 4 != 0 {
            quads.push(face_quad_dirs(
                0,
                [-0.25, 0.125, 0.5, -0.5],
                [-0.5, 0.25, -0.125, 0.375],
            ));
        }
        quads
    }

    fn batch_lanes(quads: &[QuadDirs]) -> (Lane16, Lane16, Lane16) {
        let pick = |f: fn(&QuadDirs) -> [f32; 4]| {
            Lane16(core::array::from_fn(|q| {
                let a = f(&quads[q]);
                Lane4::from_f32s(a[0], a[1], a[2], a[3])
            }))
        };
        (pick(|q| q.0), pick(|q| q.1), pick(|q| q.2))
    }

    fn active_quads(mask: u8) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            if mask & (1 << q) != 0 {
                Lane4::all_ones()
            } else {
                Lane4::zero()
            }
        }))
    }

    fn scalar_quad_ref(
        tex: &Texture,
        state: &SamplerState,
        x: Lane4,
        y: Lane4,
        z: Lane4,
    ) -> [Lane4; 4] {
        tex.sample_cube(state, x, y, z)
    }

    fn scalar_lod_ref(
        tex: &Texture,
        state: &SamplerState,
        x: Lane4,
        y: Lane4,
        z: Lane4,
        lod: Lane4,
    ) -> [Lane4; 4] {
        let (xs, ys, zs) = (x.to_f32s(), y.to_f32s(), z.to_f32s());
        let ls = lod.to_f32s();
        let mut out = [[0.0f32; 4]; 4];
        for lane in 0..4 {
            let (face, s, t) = cube_face(xs[lane], ys[lane], zs[lane]);
            let c = tex.sample_face_lod(face, s, t, ls[lane], state);
            for ch in 0..4 {
                out[ch][lane] = c[ch];
            }
        }
        lanes_from(out)
    }

    fn assert_color_close(got: &[Lane4; 4], want: &[Lane4; 4], tol: f32, ctx: &str) {
        for c in 0..4 {
            let (g, w) = (got[c].to_f32s(), want[c].to_f32s());
            for lane in 0..4 {
                if tol == 0.0 {
                    assert_eq!(
                        got[c].to_bits()[lane],
                        want[c].to_bits()[lane],
                        "{ctx} c{c} lane{lane}: {} vs {}",
                        g[lane],
                        w[lane]
                    );
                } else {
                    let ok =
                        (g[lane] - w[lane]).abs() <= tol || (g[lane].is_nan() && w[lane].is_nan());
                    assert!(ok, "{ctx} c{c} lane{lane}: {} vs {}", g[lane], w[lane]);
                }
            }
        }
    }

    fn assert_color_bits(got: &[Lane4; 4], want: &[Lane4; 4], ctx: &str) {
        for c in 0..4 {
            assert_eq!(
                got[c].to_bits(),
                want[c].to_bits(),
                "{ctx} c{c}: {:?} vs {:?}",
                got[c].to_f32s(),
                want[c].to_f32s()
            );
        }
    }

    fn lod_cases() -> Vec<Lane16> {
        let mixed = Lane16(core::array::from_fn(|_| {
            Lane4::from_f32s(0.0, 0.5, 1.0, 1.5)
        }));
        let nonfinite = Lane16(core::array::from_fn(|_| {
            Lane4::from_f32s(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25)
        }));
        vec![
            Lane16::splat_f32(0.0),
            Lane16::splat_f32(0.5),
            Lane16::splat_f32(1.0),
            Lane16::splat_f32(2.5),
            mixed,
            nonfinite,
        ]
    }

    fn cube_states() -> Vec<SamplerState> {
        let mut states = Vec::new();
        for wrap in [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ] {
            for mip in [
                MipFilterMode::None,
                MipFilterMode::Nearest,
                MipFilterMode::Linear,
            ] {
                for (min_filter, mag_filter) in [
                    (FilterMode::Linear, FilterMode::Linear),
                    (FilterMode::Nearest, FilterMode::Nearest),
                    (FilterMode::Linear, FilterMode::Nearest),
                    (FilterMode::Nearest, FilterMode::Linear),
                ] {
                    states.push(SamplerState {
                        min_filter,
                        mag_filter,
                        mip_filter: mip,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    });
                }
            }
        }
        states
    }

    fn per_quad_lod_states() -> Vec<SamplerState> {
        let mut states = Vec::new();
        for wrap in [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ] {
            for mip in [
                MipFilterMode::None,
                MipFilterMode::Nearest,
                MipFilterMode::Linear,
            ] {
                for filter in [FilterMode::Linear, FilterMode::Nearest] {
                    states.push(SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter: mip,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    });
                }
            }
        }
        states
    }

    fn per_quad_lod_quads() -> Vec<QuadDirs> {
        let mut quads = Vec::new();
        for face in 0..6 {
            quads.push(face_quad_dirs(
                face,
                [-0.25, 0.125, 0.5, -0.5],
                [-0.5, 0.25, -0.125, 0.375],
            ));
        }
        quads.push((
            [1.0, 0.5, 1.0, 0.25],
            [0.5, 1.0, 0.25, 1.0],
            [0.25, 0.25, 0.5, 0.5],
        ));
        quads.push((
            [1.0, -1.0, 1.0, -1.0],
            [0.125, 0.125, -0.25, -0.25],
            [0.5, -0.5, 0.25, -0.25],
        ));
        quads.push((
            [0.0, 0.0, 0.0, -0.0],
            [0.0, -0.0, 0.0, 0.0],
            [0.0, 0.0, -0.0, 0.0],
        ));
        quads.push((
            [f32::NAN, 1.0, f32::INFINITY, -1e20],
            [1.0, 0.0, 0.0, 0.5],
            [0.0, 1.0, 0.0, 0.25],
        ));
        while quads.len() % 4 != 0 {
            quads.push(face_quad_dirs(
                0,
                [-0.25, 0.125, 0.5, -0.5],
                [-0.5, 0.25, -0.125, 0.375],
            ));
        }
        quads
    }

    #[test]
    fn per_quad_lod_matches_scalar_reference_across_faces_lods_and_seams() {
        let quads = per_quad_lod_quads();
        let states = per_quad_lod_states();
        let mixed = Lane16(core::array::from_fn(|_| {
            Lane4::from_f32s(0.0, 0.5, 1.0, 1.5)
        }));
        let varying_integer = Lane16(core::array::from_fn(|_| {
            Lane4::from_f32s(0.0, 1.0, 4.0, 1.25)
        }));
        let lods = [
            Lane16::splat_f32(0.0),
            Lane16::splat_f32(0.5),
            Lane16::splat_f32(1.0),
            Lane16::splat_f32(1.25),
            Lane16::splat_f32(4.0),
            mixed,
            varying_integer,
            Lane16(core::array::from_fn(|_| {
                Lane4::from_f32s(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25)
            })),
        ];
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 8, 4)),
            (FormatKind::F16, make_cube(FormatKind::F16, 8, 4)),
            (FormatKind::F32, make_cube(FormatKind::F32, 8, 4)),
        ];
        for (kind, tex) in &textures {
            for state in &states {
                let linear = state.min_filter == FilterMode::Linear;
                let tol = match (kind, linear) {
                    (FormatKind::U8, true) => 1.0 / 255.0,
                    (FormatKind::U8, false) => 0.0,
                    (FormatKind::F16, true) | (FormatKind::F32, true) => 1e-5,
                    (FormatKind::F16, false) | (FormatKind::F32, false) => 0.0,
                };
                for chunk in quads.chunks(4) {
                    let (x16, y16, z16) = batch_lanes(chunk);
                    for (li, lod) in lods.iter().enumerate() {
                        let mut out = [Lane16::zero(); 4];
                        for q in 0..4 {
                            tex.sample_cube_lod_quad_into(
                                state, &x16, &y16, &z16, lod, &mut out, q,
                            );
                            let (xq, yq, zq) = (x16.0[q], y16.0[q], z16.0[q]);
                            let want_scalar = scalar_lod_ref(tex, state, xq, yq, zq, lod.0[q]);
                            assert_color_close(
                                &quad_color(&out, q),
                                &want_scalar,
                                tol,
                                &format!("quadlod {kind:?} {state:?} l{li} q{q}"),
                            );
                            let want = tex.sample_cube_lod(state, xq, yq, zq, lod.0[q]);
                            assert_color_close(
                                &quad_color(&out, q),
                                &want,
                                tol,
                                &format!("quadlod-api {kind:?} {state:?} l{li} q{q}"),
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn integer_lod_skips_high_level_and_keeps_finite_parity() {
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let (x16, y16, z16) = batch_lanes(&per_quad_lod_quads()[0..4]);
        let integer_lods = [0.0f32, 1.0, 2.0, 4.0];
        let fractional = Lane16::splat_f32(1.5);

        let f32_base = make_cube(FormatKind::F32, 8, 4);
        let mut f32_variant = make_cube(FormatKind::F32, 8, 4);
        for face in 0..6 {
            let changed = vec![7.5f32; 2 * 2 * 4];
            f32_variant
                .upload_rgba32f(face, 2, 2, 2, &changed)
                .expect("f32 high level overwrite");
        }
        let u8_base = make_cube(FormatKind::U8, 8, 4);
        let mut u8_variant = make_cube(FormatKind::U8, 8, 4);
        for face in 0..6 {
            let changed = vec![217u8; 2 * 2 * 4];
            u8_variant
                .upload_2d(
                    face,
                    2,
                    2,
                    2,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(&changed),
                    UnpackParams::default(),
                )
                .expect("u8 high level overwrite");
        }
        for lod in integer_lods {
            let l = Lane16::splat_f32(lod);
            let mut base_f32 = [Lane16::zero(); 4];
            let mut variant_f32 = [Lane16::zero(); 4];
            let mut base_u8 = [Lane16::zero(); 4];
            let mut variant_u8 = [Lane16::zero(); 4];
            for q in 0..4 {
                f32_base.sample_cube_lod_quad_into(&state, &x16, &y16, &z16, &l, &mut base_f32, q);
                f32_variant.sample_cube_lod_quad_into(
                    &state,
                    &x16,
                    &y16,
                    &z16,
                    &l,
                    &mut variant_f32,
                    q,
                );
                u8_base.sample_cube_lod_quad_into(&state, &x16, &y16, &z16, &l, &mut base_u8, q);
                u8_variant.sample_cube_lod_quad_into(
                    &state,
                    &x16,
                    &y16,
                    &z16,
                    &l,
                    &mut variant_u8,
                    q,
                );
                let (xq, yq, zq) = (x16.0[q], y16.0[q], z16.0[q]);
                let want = scalar_lod_ref(&f32_base, &state, xq, yq, zq, l.0[q]);
                assert_color_bits(
                    &quad_color(&base_f32, q),
                    &want,
                    &format!("f32 integer lod {lod} q{q}"),
                );
                // LOD 2 selects the overwritten level 2 as its low level; other integer
                // LODs keep the same low level across the two cubes.
                if lod != 2.0 {
                    assert_color_bits(
                        &quad_color(&base_f32, q),
                        &quad_color(&variant_f32, q),
                        &format!("f32 high-level skip {lod} q{q}"),
                    );
                    assert_color_bits(
                        &quad_color(&base_u8, q),
                        &quad_color(&variant_u8, q),
                        &format!("u8 high-level skip {lod} q{q}"),
                    );
                }
            }
        }
        // Fractional LOD still reads the high level, so the changed level moves the result.
        let mut base_frac = [Lane16::zero(); 4];
        let mut variant_frac = [Lane16::zero(); 4];
        for q in 0..4 {
            f32_base.sample_cube_lod_quad_into(
                &state,
                &x16,
                &y16,
                &z16,
                &fractional,
                &mut base_frac,
                q,
            );
            f32_variant.sample_cube_lod_quad_into(
                &state,
                &x16,
                &y16,
                &z16,
                &fractional,
                &mut variant_frac,
                q,
            );
        }
        assert!(base_frac[0].0[0].to_bits() != variant_frac[0].0[0].to_bits());
        // A finite -0.0 low texel blends with a positive high texel to +0.0 at integer LOD.
        let mut neg_zero = make_cube(FormatKind::F32, 4, 3);
        for face in 0..6 {
            let low = vec![-0.0f32; 2 * 2 * 4];
            let high = vec![1.0f32; 4];
            neg_zero
                .upload_rgba32f(face, 1, 2, 2, &low)
                .expect("neg-zero low level");
            neg_zero
                .upload_rgba32f(face, 2, 1, 1, &high)
                .expect("positive high level");
        }
        let l = Lane16::splat_f32(1.0);
        let mut got = [Lane16::zero(); 4];
        for q in 0..4 {
            neg_zero.sample_cube_lod_quad_into(&state, &x16, &y16, &z16, &l, &mut got, q);
            let (xq, yq, zq) = (x16.0[q], y16.0[q], z16.0[q]);
            let want = scalar_lod_ref(&neg_zero, &state, xq, yq, zq, l.0[q]);
            assert_color_bits(
                &quad_color(&got, q),
                &want,
                &format!("f32 signed-zero integer lod q{q}"),
            );
        }
    }

    #[test]
    fn cube_batch_implicit_and_lod_match_scalar_reference_across_formats() {
        let quads = cube_quads();
        let lods = lod_cases();
        let states = cube_states();
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 4, 3)),
            (FormatKind::U8, make_cube(FormatKind::U8, 3, 2)),
            (FormatKind::F16, make_cube(FormatKind::F16, 4, 3)),
            (FormatKind::F16, make_cube(FormatKind::F16, 3, 1)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 3)),
            (FormatKind::F32, make_cube(FormatKind::F32, 3, 1)),
        ];
        let masks = [0xF, 0x5, 0xA, 0x1, 0x8, 0xE];
        for (kind, tex) in &textures {
            for state in &states {
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, tex, *state));
                let linear = state.min_filter == FilterMode::Linear
                    || state.mag_filter == FilterMode::Linear;
                let tol = match (kind, linear) {
                    (FormatKind::U8, true) => 1.0 / 255.0,
                    (FormatKind::U8, false) => 0.0,
                    (FormatKind::F16, true) | (FormatKind::F32, true) => 1e-5,
                    (FormatKind::F16, false) | (FormatKind::F32, false) => 0.0,
                };
                for (bi, chunk) in quads.chunks(4).enumerate() {
                    let (x16, y16, z16) = batch_lanes(chunk);
                    let active = active_quads(masks[bi % masks.len()]);
                    let mask = masks[bi % masks.len()];
                    let mut out = [Lane16::zero(); 4];
                    bound.sample_cube_16(0, &x16, &y16, &z16, &active, &mut out);
                    for q in 0..4 {
                        if mask & (1 << q) == 0 {
                            for channel in &out {
                                assert_eq!(channel.0[q].to_bits(), [0; 4]);
                            }
                            continue;
                        }
                        let (xq, yq, zq) = (x16.0[q], y16.0[q], z16.0[q]);
                        let want_batch = bound.sample_cube(0, xq, yq, zq);
                        assert_color_close(
                            &quad_color(&out, q),
                            &want_batch,
                            tol,
                            &format!("cube16 {kind:?} {state:?} b{bi} q{q}"),
                        );
                        let want_scalar = scalar_quad_ref(tex, state, xq, yq, zq);
                        assert_color_close(
                            &quad_color(&out, q),
                            &want_scalar,
                            tol,
                            &format!("cube16-scalar {kind:?} {state:?} b{bi} q{q}"),
                        );
                    }
                    for (li, lod) in lods.iter().enumerate() {
                        let mut out = [Lane16::zero(); 4];
                        bound.sample_cube_lod_16(0, &x16, &y16, &z16, lod, &active, &mut out);
                        for q in 0..4 {
                            if mask & (1 << q) == 0 {
                                for channel in &out {
                                    assert_eq!(channel.0[q].to_bits(), [0; 4]);
                                }
                                continue;
                            }
                            let (xq, yq, zq) = (x16.0[q], y16.0[q], z16.0[q]);
                            let lodq = lod.0[q];
                            let want = tex.sample_cube_lod(state, xq, yq, zq, lodq);
                            assert_color_close(
                                &quad_color(&out, q),
                                &want,
                                tol,
                                &format!("cubelod {kind:?} {state:?} b{bi} l{li} q{q}"),
                            );
                            let want_scalar = scalar_lod_ref(tex, state, xq, yq, zq, lodq);
                            assert_color_close(
                                &quad_color(&out, q),
                                &want_scalar,
                                tol,
                                &format!("cubelod-scalar {kind:?} {state:?} b{bi} l{li} q{q}"),
                            );
                        }
                    }
                }
            }
        }
        // A partially active lane still samples its whole quad.
        let tex = &textures[0].1;
        let state = SamplerState::default();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, tex, state));
        let mut active = [Lane4::zero(); 4];
        active[2] = Lane4::from_f32s(1.0, 0.0, 0.0, 0.0).ne(Lane4::zero());
        let active = Lane16(active);
        let chunk = &quads[0..4];
        let (x16, y16, z16) = batch_lanes(chunk);
        let mut out = [Lane16::zero(); 4];
        bound.sample_cube_16(0, &x16, &y16, &z16, &active, &mut out);
        for q in 0..4 {
            let want = if q == 2 {
                bound.sample_cube(0, x16.0[q], y16.0[q], z16.0[q])
            } else {
                [Lane4::zero(); 4]
            };
            assert_color_close(
                &quad_color(&out, q),
                &want,
                1.0 / 255.0,
                &format!("partial q{q}"),
            );
        }
    }
}
