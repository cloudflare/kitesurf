// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font container decoding and its size prechecks.

use linebender_resource_handle::Blob;

use super::FontError;

/// The limit of Chrome (`kMaxDecompressedSizeMb`), on sizes that a font header declares.
pub(super) const MAX_FONT_BYTES: usize = 128 * 1024 * 1024;

/// Decode SFNT, WOFF or WOFF2 bytes once, into a blob that any number of faces and registries
/// can hold without a copy.
pub fn decode_font_blob(bytes: Vec<u8>) -> Result<Blob<u8>, FontError> {
    decode_font_container(bytes).map(Blob::from)
}

fn decode_font_container(bytes: Vec<u8>) -> Result<Vec<u8>, FontError> {
    let sfnt = if bytes.starts_with(b"wOFF") {
        validate_woff1_bounds(&bytes, MAX_FONT_BYTES)?;
        wuff::decompress_woff1(&bytes).map_err(|_| FontError::DecompressFailed)?
    } else if bytes.starts_with(b"wOF2") {
        validate_woff2_bounds(&bytes)?;
        wuff::decompress_woff2(&bytes).map_err(|_| FontError::DecompressFailed)?
    } else {
        bytes
    };
    Ok(sfnt)
}

fn read_base128_u32(bytes: &[u8], offset: &mut usize) -> Result<u32, FontError> {
    let mut result: u32 = 0;
    for i in 0..5 {
        let code = *bytes.get(*offset).ok_or(FontError::DecompressFailed)?;
        *offset += 1;
        if i == 0 && code == 0x80 {
            return Err(FontError::DecompressFailed);
        }
        if (result & 0xfe00_0000) != 0 {
            return Err(FontError::DecompressFailed);
        }
        result = (result << 7) | u32::from(code & 0x7f);
        if (code & 0x80) == 0 {
            return Ok(result);
        }
    }
    Err(FontError::DecompressFailed)
}

pub(super) fn validate_woff2_bounds(bytes: &[u8]) -> Result<(), FontError> {
    const HEADER_LEN: usize = 48;
    if bytes.len() < HEADER_LEN || &bytes[0..4] != b"wOF2" {
        return Err(FontError::DecompressFailed);
    }
    if &bytes[4..8] == b"ttcf" {
        return Err(FontError::DecompressFailed);
    }
    let num_tables = usize::from(u16::from_be_bytes([bytes[12], bytes[13]]));
    if num_tables == 0 {
        return Err(FontError::DecompressFailed);
    }
    let total_sfnt_size = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    if total_sfnt_size == 0 || total_sfnt_size > MAX_FONT_BYTES {
        return Err(FontError::DecompressFailed);
    }
    let total_compressed_size =
        u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as usize;
    if total_compressed_size > bytes.len() {
        return Err(FontError::DecompressFailed);
    }
    let mut offset = HEADER_LEN;
    let mut sum_orig = 12usize
        .checked_add(
            num_tables
                .checked_mul(16)
                .ok_or(FontError::DecompressFailed)?,
        )
        .ok_or(FontError::DecompressFailed)?;
    if sum_orig > MAX_FONT_BYTES {
        return Err(FontError::DecompressFailed);
    }
    let mut sum_data = 0usize;
    for _ in 0..num_tables {
        let flags = *bytes.get(offset).ok_or(FontError::DecompressFailed)?;
        offset += 1;
        let tag_index = flags & 0x3f;
        let format = flags >> 6;
        let mut is_glyf_or_loca = tag_index == 10 || tag_index == 11;
        if tag_index == 63 {
            let raw = bytes
                .get(offset..offset + 4)
                .ok_or(FontError::DecompressFailed)?;
            offset += 4;
            is_glyf_or_loca = raw == b"glyf" || raw == b"loca";
        }
        let orig_length = read_base128_u32(bytes, &mut offset)? as usize;
        let transformed = if is_glyf_or_loca {
            format == 0
        } else {
            format != 0
        };
        let data_length = if transformed {
            read_base128_u32(bytes, &mut offset)? as usize
        } else {
            orig_length
        };
        let padded = orig_length
            .checked_add(3)
            .ok_or(FontError::DecompressFailed)?
            & !3;
        sum_orig = sum_orig
            .checked_add(padded)
            .ok_or(FontError::DecompressFailed)?;
        sum_data = sum_data
            .checked_add(data_length)
            .ok_or(FontError::DecompressFailed)?;
        if sum_orig > MAX_FONT_BYTES || sum_data > MAX_FONT_BYTES {
            return Err(FontError::DecompressFailed);
        }
    }
    Ok(())
}

pub(super) fn validate_woff1_bounds(bytes: &[u8], max_sfnt: usize) -> Result<(), FontError> {
    if bytes.len() < 44 {
        return Err(FontError::DecompressFailed);
    }
    let num_tables = usize::from(u16::from_be_bytes([bytes[12], bytes[13]]));
    let total_sfnt = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    if total_sfnt == 0 || total_sfnt > max_sfnt {
        return Err(FontError::DecompressFailed);
    }
    let dir_end = 44usize
        .checked_add(num_tables.saturating_mul(20))
        .ok_or(FontError::DecompressFailed)?;
    if dir_end > bytes.len() {
        return Err(FontError::DecompressFailed);
    }
    let mut sum: usize = 12usize
        .checked_add(
            num_tables
                .checked_mul(16)
                .ok_or(FontError::DecompressFailed)?,
        )
        .ok_or(FontError::DecompressFailed)?;
    if sum > max_sfnt {
        return Err(FontError::DecompressFailed);
    }
    let be32 = |at: usize| -> usize {
        u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize
    };
    for i in 0..num_tables {
        let off = 44 + i * 20;
        let offset = be32(off + 4);
        let comp_length = be32(off + 8);
        let orig_length = be32(off + 12);
        if comp_length > orig_length {
            return Err(FontError::DecompressFailed);
        }
        match offset.checked_add(comp_length) {
            Some(end) if end <= bytes.len() => {}
            _ => return Err(FontError::DecompressFailed),
        }
        let padded = orig_length
            .checked_add(3)
            .ok_or(FontError::DecompressFailed)?
            & !3;
        sum = sum.checked_add(padded).ok_or(FontError::DecompressFailed)?;
        if sum > max_sfnt {
            return Err(FontError::DecompressFailed);
        }
    }
    Ok(())
}
