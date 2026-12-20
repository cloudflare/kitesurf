// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `KSQ2` lossless RGBA8 codec: 2x2 quad deduplication with a solid-band shortcut.
//!
//! Header: magic `KSQ2`, little-endian width, little-endian height. Rows are processed as
//! 2-row bands; each band has a 1-byte tag (`0` = solid band + RGBA word, `1` = mask bytes
//! followed by per-quad literals) and odd widths/trailing rows keep raw RGBA8 pixels.

const HEADER_BYTES: usize = 12;
const MAGIC: &[u8; 4] = b"KSQ2";

/// Header length reserved by the encoded-scene wire size estimate.
pub(crate) const WIRE_HEADER_BYTES: usize = HEADER_BYTES;

/// True when `bytes` starts with a `KSQ2` header for exactly `expected_w`x`expected_h` pixels.
pub(crate) fn header_matches(bytes: &[u8], expected_w: u32, expected_h: u32) -> bool {
    let Some(header) = bytes.get(..HEADER_BYTES) else {
        return false;
    };
    &header[0..4] == MAGIC
        && u32::from_le_bytes([header[4], header[5], header[6], header[7]]) == expected_w
        && u32::from_le_bytes([header[8], header[9], header[10], header[11]]) == expected_h
}

#[inline]
fn row_all_equal_px(row: &[u8], px: u32) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i32x4_all_true, u32x4_eq, u32x4_splat, v128_load};
        let target = u32x4_splat(px);
        let chunks = row.len() / 16;
        let ptr = row.as_ptr();
        for i in 0..chunks {
            // SAFETY: i * 16 + 16 <= row.len().
            let v = unsafe { v128_load(ptr.add(i * 16).cast()) };
            if !i32x4_all_true(u32x4_eq(v, target)) {
                return false;
            }
        }
        let px_bytes = px.to_ne_bytes();
        for c in row[chunks * 16..].chunks_exact(4) {
            if c != px_bytes {
                return false;
            }
        }
        true
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let px_bytes = px.to_ne_bytes();
        row.chunks_exact(4).all(|c| c == px_bytes)
    }
}

/// Encodes RGBA8 as 2x2 quad-dedup with solid 2-row band shortcut (`KSQ2`).
/// Returns `false` and restores `out` when output exceeds 75% of raw size.
#[inline(never)]
pub(crate) fn encode_rgba_into(rgba: &[u8], width: u32, height: u32, out: &mut Vec<u8>) -> bool {
    let w = width as usize;
    let h = height as usize;
    if w < 2 || h < 2 {
        return false;
    }
    let expected = match w.checked_mul(h).and_then(|p| p.checked_mul(4)) {
        Some(n) => n,
        None => return false,
    };
    if rgba.len() != expected {
        return false;
    }
    let max_encoded = expected / 4 * 3;
    let start = out.len();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());

    let row_stride = w * 4;
    let quad_rows = h / 2;
    let quad_cols = w / 2;
    let full_mask_bytes = quad_cols / 8;
    let tail_quads = quad_cols % 8;
    let mask_bytes = quad_cols.div_ceil(8);
    let odd_w = (w & 1) != 0;

    for qy in 0..quad_rows {
        let row0 = &rgba[(qy * 2) * row_stride..(qy * 2 + 1) * row_stride];
        let row1 = &rgba[(qy * 2 + 1) * row_stride..(qy * 2 + 2) * row_stride];
        let first_px = u32::from_ne_bytes([row0[0], row0[1], row0[2], row0[3]]);
        if row_all_equal_px(row0, first_px) && row_all_equal_px(row1, first_px) {
            out.push(0x00);
            out.extend_from_slice(&row0[0..4]);
            if out.len() - start > max_encoded {
                out.truncate(start);
                return false;
            }
            continue;
        }
        out.push(0x01);
        let mask_pos = out.len();
        out.resize(mask_pos + mask_bytes, 0);

        for mb in 0..full_mask_bytes {
            let x_base = mb * 64;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                use core::arch::wasm32::{
                    i32x4_bitmask, i32x4_shuffle, i64x2_shuffle, u32x4_eq, v128, v128_and,
                    v128_load, v128_store,
                };
                #[inline(always)]
                fn pair_mask(t: v128, b: v128) -> u8 {
                    let eq_v = u32x4_eq(t, b);
                    let eq_h = u32x4_eq(t, i32x4_shuffle::<1, 0, 3, 2>(t, t));
                    let m = i32x4_bitmask(v128_and(eq_v, eq_h));
                    ((m & 0b0011 == 0b0011) as u8) | (((m & 0b1100 == 0b1100) as u8) << 1)
                }
                // SAFETY: x_base + 64 <= full_mask_bytes * 64 <= quad_cols * 8 <= row_stride.
                let (t0, t1, t2, t3, b0, b1, b2, b3) = unsafe {
                    let p0 = row0.as_ptr().add(x_base);
                    let p1 = row1.as_ptr().add(x_base);
                    (
                        v128_load(p0.cast()),
                        v128_load(p0.add(16).cast()),
                        v128_load(p0.add(32).cast()),
                        v128_load(p0.add(48).cast()),
                        v128_load(p1.cast()),
                        v128_load(p1.add(16).cast()),
                        v128_load(p1.add(32).cast()),
                        v128_load(p1.add(48).cast()),
                    )
                };
                let mask = pair_mask(t0, b0)
                    | (pair_mask(t1, b1) << 2)
                    | (pair_mask(t2, b2) << 4)
                    | (pair_mask(t3, b3) << 6);
                out[mask_pos + mb] = mask;
                if mask == 0xFF {
                    let p0 = i32x4_shuffle::<0, 2, 4, 6>(t0, t1);
                    let p1 = i32x4_shuffle::<0, 2, 4, 6>(t2, t3);
                    out.reserve(32);
                    let cur = out.len();
                    // SAFETY: reserved 32 bytes; both v128_store writes initialize cur..cur+32.
                    unsafe {
                        let dst = out.as_mut_ptr().add(cur);
                        v128_store(dst.cast(), p0);
                        v128_store(dst.add(16).cast(), p1);
                        out.set_len(cur + 32);
                    }
                    continue;
                }
                if mask == 0x00 {
                    out.reserve(128);
                    let cur = out.len();
                    // SAFETY: reserved 128 bytes; 8 v128_store writes initialize cur..cur+128.
                    unsafe {
                        let dst = out.as_mut_ptr().add(cur);
                        v128_store(dst.cast(), i64x2_shuffle::<0, 2>(t0, b0));
                        v128_store(dst.add(16).cast(), i64x2_shuffle::<1, 3>(t0, b0));
                        v128_store(dst.add(32).cast(), i64x2_shuffle::<0, 2>(t1, b1));
                        v128_store(dst.add(48).cast(), i64x2_shuffle::<1, 3>(t1, b1));
                        v128_store(dst.add(64).cast(), i64x2_shuffle::<0, 2>(t2, b2));
                        v128_store(dst.add(80).cast(), i64x2_shuffle::<1, 3>(t2, b2));
                        v128_store(dst.add(96).cast(), i64x2_shuffle::<0, 2>(t3, b3));
                        v128_store(dst.add(112).cast(), i64x2_shuffle::<1, 3>(t3, b3));
                        out.set_len(cur + 128);
                    }
                    continue;
                }
                for k in 0..8 {
                    let x = x_base + k * 8;
                    if (mask >> k) & 1 != 0 {
                        out.extend_from_slice(&row0[x..x + 4]);
                    } else {
                        out.extend_from_slice(&row0[x..x + 8]);
                        out.extend_from_slice(&row1[x..x + 8]);
                    }
                }
            }
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            {
                let mut mask = 0u8;
                for k in 0..8 {
                    let x = x_base + k * 8;
                    let tl = &row0[x..x + 4];
                    if tl == &row0[x + 4..x + 8]
                        && tl == &row1[x..x + 4]
                        && tl == &row1[x + 4..x + 8]
                    {
                        mask |= 1u8 << k;
                        out.extend_from_slice(tl);
                    } else {
                        out.extend_from_slice(&row0[x..x + 8]);
                        out.extend_from_slice(&row1[x..x + 8]);
                    }
                }
                out[mask_pos + mb] = mask;
            }
        }
        if tail_quads > 0 {
            let x_base = full_mask_bytes * 64;
            let mut mask = 0u8;
            for k in 0..tail_quads {
                let x = x_base + k * 8;
                let tl = &row0[x..x + 4];
                if tl == &row0[x + 4..x + 8] && tl == &row1[x..x + 4] && tl == &row1[x + 4..x + 8] {
                    mask |= 1u8 << k;
                    out.extend_from_slice(tl);
                } else {
                    out.extend_from_slice(&row0[x..x + 8]);
                    out.extend_from_slice(&row1[x..x + 8]);
                }
            }
            out[mask_pos + full_mask_bytes] = mask;
        }
        if odd_w {
            out.extend_from_slice(&row0[row_stride - 4..row_stride]);
            out.extend_from_slice(&row1[row_stride - 4..row_stride]);
        }
        if out.len() - start > max_encoded {
            out.truncate(start);
            return false;
        }
    }
    if (h & 1) != 0 {
        out.extend_from_slice(&rgba[(h - 1) * row_stride..]);
        if out.len() - start > max_encoded {
            out.truncate(start);
            return false;
        }
    }
    true
}

#[inline]
fn fill_row_px(row: &mut [u8], px: [u8; 4]) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i32x4_splat, v128_store};
        let v = i32x4_splat(i32::from_ne_bytes(px));
        let chunks = row.len() / 16;
        let ptr = row.as_mut_ptr();
        for i in 0..chunks {
            // SAFETY: i * 16 + 16 <= row.len().
            unsafe { v128_store(ptr.add(i * 16).cast(), v) };
        }
        for c in row[chunks * 16..].chunks_exact_mut(4) {
            c.copy_from_slice(&px);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        for c in row.chunks_exact_mut(4) {
            c.copy_from_slice(&px);
        }
    }
}

/// Decodes a `KSQ2` payload into RGBA8, rejecting anything that is not exactly `w`x`h` pixels.
/// Every read is bounds-checked, so truncated or corrupt streams return `None` without panicking.
#[inline(never)]
pub(crate) fn decode_rgba(bytes: &[u8], expected_w: u32, expected_h: u32) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    decode_rgba_into(bytes, expected_w, expected_h, &mut out)?;
    Some(out)
}

/// Decodes a `KSQ2` payload directly into `out`, reusing its allocation, and returns whether
/// every decoded pixel is fully opaque (`alpha == 255`). Returns `None` on invalid streams.
#[inline(never)]
pub(crate) fn decode_rgba_into(
    bytes: &[u8],
    expected_w: u32,
    expected_h: u32,
    out: &mut Vec<u8>,
) -> Option<bool> {
    if !header_matches(bytes, expected_w, expected_h) {
        return None;
    }
    let w = usize::try_from(expected_w).ok()?;
    let h = usize::try_from(expected_h).ok()?;
    if w < 2 || h < 2 || !super::scene_replay::decoded_size_ok(expected_w, expected_h) {
        return None;
    }
    let out_len = w.checked_mul(h)?.checked_mul(4)?;
    out.resize(out_len, 0);

    let row_stride = w * 4;
    let quad_rows = h / 2;
    let quad_cols = w / 2;
    let full_mask_bytes = quad_cols / 8;
    let tail_quads = quad_cols % 8;
    let mask_bytes = quad_cols.div_ceil(8);
    let odd_w = (w & 1) != 0;

    let mut pos = HEADER_BYTES;
    let mut alpha_and = 0xFFu8;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let mut alpha_v = core::arch::wasm32::u8x16_splat(0xFF);

    for qy in 0..quad_rows {
        let tag = *bytes.get(pos)?;
        pos += 1;
        let band_start = (qy * 2) * row_stride;
        let (row0, row1) = out[band_start..band_start + row_stride * 2].split_at_mut(row_stride);

        if tag == 0x00 {
            let px_slice = bytes.get(pos..pos + 4)?;
            pos += 4;
            let px = [px_slice[0], px_slice[1], px_slice[2], px_slice[3]];
            alpha_and &= px[3];
            fill_row_px(row0, px);
            fill_row_px(row1, px);
            continue;
        }
        if tag != 0x01 {
            return None;
        }
        let mask_slice = bytes.get(pos..pos + mask_bytes)?;
        pos += mask_bytes;

        for (mb, &mask) in mask_slice[..full_mask_bytes].iter().enumerate() {
            let x_base = mb * 64;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                use core::arch::wasm32::{
                    i32x4_shuffle, i64x2_shuffle, v128_and, v128_load, v128_store,
                };
                if mask == 0xFF {
                    if pos.checked_add(32)? > bytes.len() {
                        return None;
                    }
                    // SAFETY: pos + 32 <= bytes.len(); x_base + 64 <= row_stride.
                    unsafe {
                        let src = bytes.as_ptr().add(pos);
                        let p0 = v128_load(src.cast());
                        let p1 = v128_load(src.add(16).cast());
                        alpha_v = v128_and(alpha_v, v128_and(p0, p1));
                        let w0 = i32x4_shuffle::<0, 0, 1, 1>(p0, p0);
                        let w1 = i32x4_shuffle::<2, 2, 3, 3>(p0, p0);
                        let w2 = i32x4_shuffle::<0, 0, 1, 1>(p1, p1);
                        let w3 = i32x4_shuffle::<2, 2, 3, 3>(p1, p1);
                        let d0 = row0.as_mut_ptr().add(x_base);
                        let d1 = row1.as_mut_ptr().add(x_base);
                        v128_store(d0.cast(), w0);
                        v128_store(d0.add(16).cast(), w1);
                        v128_store(d0.add(32).cast(), w2);
                        v128_store(d0.add(48).cast(), w3);
                        v128_store(d1.cast(), w0);
                        v128_store(d1.add(16).cast(), w1);
                        v128_store(d1.add(32).cast(), w2);
                        v128_store(d1.add(48).cast(), w3);
                    }
                    pos += 32;
                    continue;
                }
                if mask == 0x00 {
                    if pos.checked_add(128)? > bytes.len() {
                        return None;
                    }
                    // SAFETY: pos + 128 <= bytes.len(); x_base + 64 <= row_stride.
                    unsafe {
                        let src = bytes.as_ptr().add(pos);
                        let d0 = row0.as_mut_ptr().add(x_base);
                        let d1 = row1.as_mut_ptr().add(x_base);
                        for i in 0..4 {
                            let q0 = v128_load(src.add(i * 32).cast());
                            let q1 = v128_load(src.add(i * 32 + 16).cast());
                            alpha_v = v128_and(alpha_v, v128_and(q0, q1));
                            let top = i64x2_shuffle::<0, 2>(q0, q1);
                            let bot = i64x2_shuffle::<1, 3>(q0, q1);
                            v128_store(d0.add(i * 16).cast(), top);
                            v128_store(d1.add(i * 16).cast(), bot);
                        }
                    }
                    pos += 128;
                    continue;
                }
            }
            for k in 0..8 {
                let x = x_base + k * 8;
                if (mask >> k) & 1 != 0 {
                    let px = bytes.get(pos..pos + 4)?;
                    pos += 4;
                    alpha_and &= px[3];
                    row0[x..x + 4].copy_from_slice(px);
                    row0[x + 4..x + 8].copy_from_slice(px);
                    row1[x..x + 4].copy_from_slice(px);
                    row1[x + 4..x + 8].copy_from_slice(px);
                } else {
                    let q = bytes.get(pos..pos + 16)?;
                    pos += 16;
                    alpha_and &= q[3] & q[7] & q[11] & q[15];
                    row0[x..x + 8].copy_from_slice(&q[0..8]);
                    row1[x..x + 8].copy_from_slice(&q[8..16]);
                }
            }
        }
        if tail_quads > 0 {
            let x_base = full_mask_bytes * 64;
            let mask = mask_slice[full_mask_bytes];
            for k in 0..tail_quads {
                let x = x_base + k * 8;
                if (mask >> k) & 1 != 0 {
                    let px = bytes.get(pos..pos + 4)?;
                    pos += 4;
                    alpha_and &= px[3];
                    row0[x..x + 4].copy_from_slice(px);
                    row0[x + 4..x + 8].copy_from_slice(px);
                    row1[x..x + 4].copy_from_slice(px);
                    row1[x + 4..x + 8].copy_from_slice(px);
                } else {
                    let q = bytes.get(pos..pos + 16)?;
                    pos += 16;
                    alpha_and &= q[3] & q[7] & q[11] & q[15];
                    row0[x..x + 8].copy_from_slice(&q[0..8]);
                    row1[x..x + 8].copy_from_slice(&q[8..16]);
                }
            }
        }
        if odd_w {
            let col = bytes.get(pos..pos + 8)?;
            pos += 8;
            alpha_and &= col[3] & col[7];
            row0[row_stride - 4..row_stride].copy_from_slice(&col[0..4]);
            row1[row_stride - 4..row_stride].copy_from_slice(&col[4..8]);
        }
    }
    if (h & 1) != 0 {
        let last_row = bytes.get(pos..pos + row_stride)?;
        pos += row_stride;
        for px in last_row.chunks_exact(4) {
            alpha_and &= px[3];
        }
        out[(h - 1) * row_stride..].copy_from_slice(last_row);
    }
    if pos != bytes.len() {
        return None;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let simd_opaque = {
        use core::arch::wasm32::{i32x4_all_true, u32x4_eq, u32x4_splat, v128_and};
        let amask = u32x4_splat(0xFF00_0000);
        i32x4_all_true(u32x4_eq(v128_and(alpha_v, amask), amask))
    };
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let simd_opaque = true;
    Some(alpha_and == 0xFF && simd_opaque)
}
