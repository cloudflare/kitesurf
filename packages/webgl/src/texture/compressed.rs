// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Block-compressed texture formats, raw block storage, and texel decode for S3TC and RGTC.

/// Block-compressed texture internal format from the S3TC, sRGB S3TC, and RGTC extensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressedFormat {
    RgbS3tcDxt1,
    RgbaS3tcDxt1,
    RgbaS3tcDxt3,
    RgbaS3tcDxt5,
    SrgbS3tcDxt1,
    SrgbAlphaS3tcDxt1,
    SrgbAlphaS3tcDxt3,
    SrgbAlphaS3tcDxt5,
    RedRgtc1,
    SignedRedRgtc1,
    RedGreenRgtc2,
    SignedRedGreenRgtc2,
}

impl CompressedFormat {
    /// Decodes the S3TC, sRGB S3TC, and RGTC internal format enums.
    pub const fn from_gl(gl: u32) -> Option<Self> {
        match gl {
            0x83F0 => Some(Self::RgbS3tcDxt1),
            0x83F1 => Some(Self::RgbaS3tcDxt1),
            0x83F2 => Some(Self::RgbaS3tcDxt3),
            0x83F3 => Some(Self::RgbaS3tcDxt5),
            0x8C4C => Some(Self::SrgbS3tcDxt1),
            0x8C4D => Some(Self::SrgbAlphaS3tcDxt1),
            0x8C4E => Some(Self::SrgbAlphaS3tcDxt3),
            0x8C4F => Some(Self::SrgbAlphaS3tcDxt5),
            0x8DBB => Some(Self::RedRgtc1),
            0x8DBC => Some(Self::SignedRedRgtc1),
            0x8DBD => Some(Self::RedGreenRgtc2),
            0x8DBE => Some(Self::SignedRedGreenRgtc2),
            _ => None,
        }
    }

    /// GL internal format enum for this compressed format.
    pub const fn gl_enum(self) -> u32 {
        match self {
            Self::RgbS3tcDxt1 => 0x83F0,
            Self::RgbaS3tcDxt1 => 0x83F1,
            Self::RgbaS3tcDxt3 => 0x83F2,
            Self::RgbaS3tcDxt5 => 0x83F3,
            Self::SrgbS3tcDxt1 => 0x8C4C,
            Self::SrgbAlphaS3tcDxt1 => 0x8C4D,
            Self::SrgbAlphaS3tcDxt3 => 0x8C4E,
            Self::SrgbAlphaS3tcDxt5 => 0x8C4F,
            Self::RedRgtc1 => 0x8DBB,
            Self::SignedRedRgtc1 => 0x8DBC,
            Self::RedGreenRgtc2 => 0x8DBD,
            Self::SignedRedGreenRgtc2 => 0x8DBE,
        }
    }

    /// Bytes in one 4x4 block: 8 for DXT1 and RGTC1, 16 for DXT3/DXT5 and RGTC2.
    pub const fn block_bytes(self) -> usize {
        match self {
            Self::RgbS3tcDxt1
            | Self::RgbaS3tcDxt1
            | Self::SrgbS3tcDxt1
            | Self::SrgbAlphaS3tcDxt1
            | Self::RedRgtc1
            | Self::SignedRedRgtc1 => 8,
            Self::RgbaS3tcDxt3
            | Self::RgbaS3tcDxt5
            | Self::SrgbAlphaS3tcDxt3
            | Self::SrgbAlphaS3tcDxt5
            | Self::RedGreenRgtc2
            | Self::SignedRedGreenRgtc2 => 16,
        }
    }

    /// True for the four sRGB S3TC formats, whose RGB samples decode through the sRGB LUT.
    pub const fn is_srgb(self) -> bool {
        matches!(
            self,
            Self::SrgbS3tcDxt1
                | Self::SrgbAlphaS3tcDxt1
                | Self::SrgbAlphaS3tcDxt3
                | Self::SrgbAlphaS3tcDxt5
        )
    }

    /// Number of stored channels: 1 for RGTC1, 2 for RGTC2, 3 or 4 for DXT color formats.
    pub const fn channels(self) -> usize {
        match self {
            Self::RedRgtc1 | Self::SignedRedRgtc1 => 1,
            Self::RedGreenRgtc2 | Self::SignedRedGreenRgtc2 => 2,
            Self::RgbS3tcDxt1 | Self::SrgbS3tcDxt1 => 3,
            Self::RgbaS3tcDxt1
            | Self::RgbaS3tcDxt3
            | Self::RgbaS3tcDxt5
            | Self::SrgbAlphaS3tcDxt1
            | Self::SrgbAlphaS3tcDxt3
            | Self::SrgbAlphaS3tcDxt5 => 4,
        }
    }

    /// Exact block byte count for a 2D image or `depth`-layer volume, or `None` on overflow.
    pub fn expected_bytes(self, width: u32, height: u32, depth: u32) -> Option<usize> {
        let bx = width.div_ceil(4) as usize;
        let by = height.div_ceil(4) as usize;
        bx.checked_mul(by)?
            .checked_mul(depth as usize)?
            .checked_mul(self.block_bytes())
    }

    /// True for the DXT1 family, whose block has no separate alpha bytes.
    fn is_dxt1(self) -> bool {
        matches!(
            self,
            Self::RgbS3tcDxt1 | Self::RgbaS3tcDxt1 | Self::SrgbS3tcDxt1 | Self::SrgbAlphaS3tcDxt1
        )
    }
}

/// One compressed mip level's raw blocks in GL bottom-up texel order.
#[derive(Clone, Debug)]
pub struct CompressedBlocks {
    pub format: CompressedFormat,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub bytes: Vec<u8>,
}

impl CompressedBlocks {
    /// Allocates zeroed blocks: DXT color becomes opaque black, RGTC channels zero.
    pub fn zeroed(format: CompressedFormat, width: u32, height: u32, depth: u32) -> Self {
        let len = format.expected_bytes(width, height, depth).unwrap_or(0);
        Self::new(format, width, height, depth, vec![0; len])
    }

    /// Wraps raw block bytes as one level; callers validate length and alignment.
    pub fn new(
        format: CompressedFormat,
        width: u32,
        height: u32,
        depth: u32,
        bytes: Vec<u8>,
    ) -> Self {
        Self {
            format,
            width,
            height,
            depth,
            bytes,
        }
    }

    /// Retained block byte count.
    pub fn byte_size(&self) -> usize {
        self.bytes.len()
    }

    /// Decodes one texel as storage-order floats; out-of-range indices read `[0, 0, 0, 1]`.
    pub fn decode_texel(&self, index: usize) -> [f32; 4] {
        if self.width == 0 || self.height == 0 || self.depth == 0 {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let layer = w.saturating_mul(h);
        if layer == 0 {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let z = index / layer;
        let rem = index % layer;
        let y = rem / w;
        let x = rem % w;
        if z >= self.depth as usize {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let bx = x / 4;
        let by = y / 4;
        let lx = x & 3;
        let ly = y & 3;
        let blocks_x = self.width.div_ceil(4) as usize;
        let blocks_y = self.height.div_ceil(4) as usize;
        let bsize = self.format.block_bytes();
        let off = ((z * blocks_y + by) * blocks_x + bx) * bsize;
        let Some(block) = self.bytes.get(off..off + bsize) else {
            return [0.0, 0.0, 0.0, 1.0];
        };
        match self.format {
            format if format.is_dxt1() => {
                let transparent_alpha = matches!(
                    format,
                    CompressedFormat::RgbaS3tcDxt1 | CompressedFormat::SrgbAlphaS3tcDxt1
                );
                decode_color_block(block, 0, lx, ly, false, transparent_alpha)
            }
            CompressedFormat::RgbaS3tcDxt3 | CompressedFormat::SrgbAlphaS3tcDxt3 => {
                let nibble = (block[ly * 2 + (lx >> 1)] >> ((lx & 1) * 4)) & 0xF;
                let mut c = decode_color_block(block, 8, lx, ly, true, true);
                c[3] = (nibble | (nibble << 4)) as f32 / 255.0;
                c
            }
            CompressedFormat::RgbaS3tcDxt5 | CompressedFormat::SrgbAlphaS3tcDxt5 => {
                let mut c = decode_color_block(block, 8, lx, ly, true, true);
                c[3] = decode_bc4_unorm(&block[0..8], lx, ly);
                c
            }
            CompressedFormat::RedRgtc1 => [decode_bc4_unorm(&block[0..8], lx, ly), 0.0, 0.0, 1.0],
            CompressedFormat::SignedRedRgtc1 => {
                [decode_bc4_snorm(&block[0..8], lx, ly), 0.0, 0.0, 1.0]
            }
            CompressedFormat::RedGreenRgtc2 => [
                decode_bc4_unorm(&block[0..8], lx, ly),
                decode_bc4_unorm(&block[8..16], lx, ly),
                0.0,
                1.0,
            ],
            CompressedFormat::SignedRedGreenRgtc2 => [
                decode_bc4_snorm(&block[0..8], lx, ly),
                decode_bc4_snorm(&block[8..16], lx, ly),
                0.0,
                1.0,
            ],
            _ => [0.0, 0.0, 0.0, 1.0],
        }
    }

    /// Copies a block-aligned sub-image from `src` into this level, skipping out-of-range parts.
    #[allow(clippy::too_many_arguments)]
    pub fn sub_update(
        &mut self,
        xoffset: u32,
        yoffset: u32,
        zoffset: u32,
        width: u32,
        height: u32,
        depth: u32,
        src: &[u8],
    ) {
        let bsize = self.format.block_bytes();
        let src_blocks_x = width.div_ceil(4) as usize;
        let src_blocks_y = height.div_ceil(4) as usize;
        let dst_blocks_x = self.width.div_ceil(4) as usize;
        let dst_blocks_y = self.height.div_ceil(4) as usize;
        let bx0 = (xoffset / 4) as usize;
        let by0 = (yoffset / 4) as usize;
        let z0 = zoffset as usize;
        let dst_layers = self.depth as usize;
        if bx0 >= dst_blocks_x
            || by0 >= dst_blocks_y
            || z0 >= dst_layers
            || src_blocks_x == 0
            || src_blocks_y == 0
            || depth == 0
        {
            return;
        }
        let copy_blocks_x = src_blocks_x.min(dst_blocks_x - bx0);
        let copy_blocks_y = src_blocks_y.min(dst_blocks_y - by0);
        let copy_layers = (depth as usize).min(dst_layers - z0);
        let Some(src_row_bytes) = src_blocks_x.checked_mul(bsize) else {
            return;
        };
        let Some(copy_row_bytes) = copy_blocks_x.checked_mul(bsize) else {
            return;
        };
        let Some(src_layer_bytes) = src_blocks_y.checked_mul(src_row_bytes) else {
            return;
        };
        let Some(dst_layer_bytes) = dst_blocks_x
            .checked_mul(dst_blocks_y)
            .and_then(|blocks| blocks.checked_mul(bsize))
        else {
            return;
        };
        for layer in 0..copy_layers {
            let dst_layer = z0 + layer;
            let Some(src_layer_base) = layer.checked_mul(src_layer_bytes) else {
                continue;
            };
            let Some(dst_layer_base) = dst_layer.checked_mul(dst_layer_bytes) else {
                continue;
            };
            for row in 0..copy_blocks_y {
                let Some(src_start) = row
                    .checked_mul(src_row_bytes)
                    .and_then(|offset| src_layer_base.checked_add(offset))
                else {
                    continue;
                };
                let Some(src_end) = src_start.checked_add(copy_row_bytes) else {
                    continue;
                };
                let Some(dst_row_blocks) = (by0 + row).checked_mul(dst_blocks_x) else {
                    continue;
                };
                let Some(dst_block_row) = dst_row_blocks.checked_add(bx0) else {
                    continue;
                };
                let Some(dst_start) = dst_block_row
                    .checked_mul(bsize)
                    .and_then(|offset| dst_layer_base.checked_add(offset))
                else {
                    continue;
                };
                let Some(dst_end) = dst_start.checked_add(copy_row_bytes) else {
                    continue;
                };
                let (Some(src_slice), Some(dst_slice)) = (
                    src.get(src_start..src_end),
                    self.bytes.get_mut(dst_start..dst_end),
                ) else {
                    continue;
                };
                dst_slice.copy_from_slice(src_slice);
            }
        }
    }
}

/// Unpacks RGB565 into 8-bit channels by bit replication.
fn unpack_rgb565(c: u16) -> [u32; 3] {
    let r5 = u32::from((c >> 11) & 0x1F);
    let g6 = u32::from((c >> 5) & 0x3F);
    let b5 = u32::from(c & 0x1F);
    [
        (r5 << 3) | (r5 >> 2),
        (g6 << 2) | (g6 >> 4),
        (b5 << 3) | (b5 >> 2),
    ]
}

/// Decodes one DXT color block texel. `always_four` forces 4-color mode for DXT3/DXT5.
fn decode_color_block(
    block: &[u8],
    color_off: usize,
    lx: usize,
    ly: usize,
    always_four: bool,
    transparent_alpha: bool,
) -> [f32; 4] {
    let c0 = u16::from_le_bytes([block[color_off], block[color_off + 1]]);
    let c1 = u16::from_le_bytes([block[color_off + 2], block[color_off + 3]]);
    let code = (block[color_off + 4 + ly] >> (lx * 2)) & 0x3;
    let p0 = unpack_rgb565(c0);
    let p1 = unpack_rgb565(c1);
    if always_four || c0 > c1 {
        let rgb = match code {
            0 => p0,
            1 => p1,
            2 => [
                ((2 * p0[0] + p1[0]) * 2 + 3) / 6,
                ((2 * p0[1] + p1[1]) * 2 + 3) / 6,
                ((2 * p0[2] + p1[2]) * 2 + 3) / 6,
            ],
            _ => [
                ((p0[0] + 2 * p1[0]) * 2 + 3) / 6,
                ((p0[1] + 2 * p1[1]) * 2 + 3) / 6,
                ((p0[2] + 2 * p1[2]) * 2 + 3) / 6,
            ],
        };
        return [
            rgb[0] as f32 / 255.0,
            rgb[1] as f32 / 255.0,
            rgb[2] as f32 / 255.0,
            1.0,
        ];
    }
    let (rgb, alpha) = match code {
        0 => (p0, 1.0),
        1 => (p1, 1.0),
        2 => (
            [
                (p0[0] + p1[0]).div_ceil(2),
                (p0[1] + p1[1]).div_ceil(2),
                (p0[2] + p1[2]).div_ceil(2),
            ],
            1.0,
        ),
        _ => ([0, 0, 0], if transparent_alpha { 0.0 } else { 1.0 }),
    };
    [
        rgb[0] as f32 / 255.0,
        rgb[1] as f32 / 255.0,
        rgb[2] as f32 / 255.0,
        alpha,
    ]
}

/// Extracts the 3-bit BC4/BC5 code for block texel `(lx, ly)`.
fn bc4_code(b: &[u8], lx: usize, ly: usize) -> u32 {
    let alpha_off = (ly >> 1) * 3 + 2;
    let bits = u32::from(b[alpha_off])
        | (u32::from(b[alpha_off + 1]) << 8)
        | (u32::from(b[alpha_off + 2]) << 16);
    (bits >> ((ly & 1) * 12 + lx * 3)) & 0x7
}

/// Decodes one unsigned BC4/RGTC1 channel value in `[0, 1]`.
fn decode_bc4_unorm(b: &[u8], lx: usize, ly: usize) -> f32 {
    let a0 = u32::from(b[0]);
    let a1 = u32::from(b[1]);
    let code = bc4_code(b, lx, ly);
    let value = if a0 > a1 {
        match code {
            0 => a0,
            1 => a1,
            _ => (((8 - code) * a0 + (code - 1) * a1) * 2 + 7) / 14,
        }
    } else {
        match code {
            0 => a0,
            1 => a1,
            6 => 0,
            7 => 255,
            _ => (((6 - code) * a0 + (code - 1) * a1) * 2 + 5) / 10,
        }
    };
    value as f32 / 255.0
}

/// Decodes one signed BC4/RGTC1 channel value in `[-1, 1]`.
fn decode_bc4_snorm(b: &[u8], lx: usize, ly: usize) -> f32 {
    let a0_i = b[0] as i8;
    let a1_i = b[1] as i8;
    let e0 = f32::from(a0_i.max(-127)) / 127.0;
    let e1 = f32::from(a1_i.max(-127)) / 127.0;
    let code = bc4_code(b, lx, ly);
    if a0_i > a1_i {
        match code {
            0 => e0,
            1 => e1,
            _ => ((8 - code) as f32 * e0 + (code - 1) as f32 * e1) / 7.0,
        }
    } else {
        match code {
            0 => e0,
            1 => e1,
            6 => -1.0,
            7 => 1.0,
            _ => ((6 - code) as f32 * e0 + (code - 1) as f32 * e1) / 5.0,
        }
    }
}
