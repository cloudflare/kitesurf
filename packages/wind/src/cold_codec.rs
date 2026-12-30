// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact columnar and token-dictionary rANS codecs for Wind cold stores.

use alloc::boxed::Box;
use alloc::vec::Vec;

use memchr::memchr2;

const FX_K: u64 = 0x517c_c1b7_2722_0a95;
const RANS_BITS: u32 = 10;
const RANS_SCALE: u32 = 1 << RANS_BITS;
const RANS_L: u32 = 1 << 16;
const TOK_CAP: usize = 4096;
const TOK_MASK: usize = TOK_CAP - 1;
const SLOT_END: u16 = 0xFFFF;
const SLOT_LIT: u16 = 0xFFFE;
const MAX_PROBES: usize = 8;

/// Error returned when decoding malformed or truncated cold-store payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColdCodecError {
    Truncated,
    InvalidTag(u8),
    InvalidFreqTable,
    LengthMismatch,
}

#[inline(always)]
fn hash_u64(v: u64, seed: u64) -> u64 {
    (v ^ seed).wrapping_mul(FX_K) ^ (v >> 32)
}

#[inline(always)]
fn hash_bytes(b: &[u8], seed: u64) -> u64 {
    let mut h = seed ^ (b.len() as u64).wrapping_mul(FX_K);
    let (chunks, rem) = b.as_chunks::<8>();
    for c in chunks {
        h = (h.rotate_left(5) ^ u64::from_le_bytes(*c)).wrapping_mul(FX_K);
    }
    for &x in rem {
        h = (h.rotate_left(5) ^ (x as u64)).wrapping_mul(FX_K);
    }
    h
}

#[inline(always)]
fn read_arr<const N: usize>(b: &[u8], p: &mut usize) -> Result<[u8; N], ColdCodecError> {
    let end = p.checked_add(N).ok_or(ColdCodecError::Truncated)?;
    let s = b.get(*p..end).ok_or(ColdCodecError::Truncated)?;
    *p = end;
    let mut out = [0u8; N];
    out.copy_from_slice(s);
    Ok(out)
}

/// Reusable scratch buffers and per-isolate hash seed for zero-alloc cold coding.
pub struct ColdCodecScratch {
    seed: u64,
    rans_lut: Box<[u32; RANS_SCALE as usize]>,
    rans_rev: Vec<u16>,
    slot_hashes: Box<[u64; TOK_CAP]>,
    slot_counts: Box<[u32; TOK_CAP]>,
    slot_keys: Box<[(u32, u32, u16); TOK_CAP]>,
    slot_to_id: Box<[u8; TOK_CAP]>,
    tok_slots: Vec<u16>,
    rare_lits: Vec<(u32, u32, u16)>,
    ranked: Vec<(u64, u16)>,
}

impl ColdCodecScratch {
    /// Creates scratch state keyed by a caller-supplied per-isolate random seed.
    pub fn with_seed(seed: u64) -> Self {
        Self {
            seed: seed | 1,
            rans_lut: Box::new([0; RANS_SCALE as usize]),
            rans_rev: Vec::new(),
            slot_hashes: Box::new([0; TOK_CAP]),
            slot_counts: Box::new([0; TOK_CAP]),
            slot_keys: Box::new([(0, 0, 0); TOK_CAP]),
            slot_to_id: Box::new([254; TOK_CAP]),
            tok_slots: Vec::new(),
            rare_lits: Vec::new(),
            ranked: Vec::new(),
        }
    }
}

impl Default for ColdCodecScratch {
    fn default() -> Self {
        Self::with_seed(0x9e37_79b9_7f4a_7c15)
    }
}

fn build_rans_model(data: &[u8]) -> ([u16; 256], [u16; 257], [u64; 256]) {
    let mut counts = [0u32; 256];
    for &b in data {
        counts[b as usize] += 1;
    }
    let total = data.len().max(1) as u64;
    let (mut freq, mut sum, mut max_i) = ([0u16; 256], 0u32, 0usize);
    for (i, &c) in counts.iter().enumerate() {
        if c == 0 {
            continue;
        }
        let f = ((c as u64 * RANS_SCALE as u64) / total).max(1) as u16;
        freq[i] = f;
        sum += f as u32;
        if f > freq[max_i] {
            max_i = i;
        }
    }
    while sum > RANS_SCALE {
        let best = freq
            .iter()
            .enumerate()
            .max_by_key(|&(_, f)| *f)
            .map_or(max_i, |(i, _)| i);
        freq[best] -= 1;
        sum -= 1;
    }
    freq[max_i] += (RANS_SCALE - sum) as u16;
    let (mut cum, mut rcp) = ([0u16; 257], [0u64; 256]);
    for i in 0..256 {
        cum[i + 1] = cum[i] + freq[i];
        if freq[i] > 0 {
            rcp[i] = (1u64 << 32) / freq[i] as u64;
        }
    }
    (freq, cum, rcp)
}

#[inline(always)]
fn rans_step_enc(st: &mut u32, f: u32, c: u32, rcp: u64, rev: &mut Vec<u16>) {
    let max_s = (((RANS_L >> RANS_BITS) as u64) << 16) * (f as u64);
    let mut x = *st;
    if (x as u64) >= max_s {
        rev.push(x as u16);
        x >>= 16;
    }
    let mut q = (((x as u64) * rcp) >> 32) as u32;
    let mut r = x - q * f;
    if r >= f {
        q += 1;
        r -= f;
    }
    *st = (q << RANS_BITS) + r + c;
}

/// Encodes `data` with 4-way 10-bit rANS or raw fallback (`out.len() <= data.len() + 1`).
pub fn encode_rans(data: &[u8], sc: &mut ColdCodecScratch, out: &mut Vec<u8>) {
    out.clear();
    if data.len() < 32 {
        out.push(0);
        out.extend_from_slice(data);
        return;
    }
    let (freq, cum, rcp) = build_rans_model(data);
    sc.rans_rev.clear();
    let (mut s, n, rem) = ([RANS_L; 4], data.len(), data.len() & 3);
    for &b in data[n - rem..].iter().rev() {
        let k = b as usize;
        rans_step_enc(
            &mut s[0],
            freq[k] as u32,
            cum[k] as u32,
            rcp[k],
            &mut sc.rans_rev,
        );
    }
    let (quads, _) = data[..n - rem].as_chunks::<4>();
    for q in quads.iter().rev() {
        for lane in (0..4).rev() {
            let k = q[lane] as usize;
            rans_step_enc(
                &mut s[lane],
                freq[k] as u32,
                cum[k] as u32,
                rcp[k],
                &mut sc.rans_rev,
            );
        }
    }
    let nz = freq.iter().filter(|&&f| f > 0).count();
    let est = 27 + nz * 3 + sc.rans_rev.len() * 2;
    if est > data.len() {
        out.push(0);
        out.extend_from_slice(data);
        return;
    }
    out.reserve(est);
    out.push(1);
    out.extend_from_slice(&(n as u32).to_le_bytes());
    out.extend_from_slice(&(nz as u16).to_le_bytes());
    for (i, &f) in freq.iter().enumerate() {
        if f > 0 {
            out.push(i as u8);
            out.extend_from_slice(&f.to_le_bytes());
        }
    }
    out.extend_from_slice(&(sc.rans_rev.len() as u32).to_le_bytes());
    for lane in s {
        out.extend_from_slice(&lane.to_le_bytes());
    }
    for &w in &sc.rans_rev {
        out.extend_from_slice(&w.to_le_bytes());
    }
}

#[inline(always)]
fn rans_step_dec(
    s: u32,
    lut: &[u32; RANS_SCALE as usize],
    rev: &mut core::iter::Rev<core::slice::Iter<'_, [u8; 2]>>,
) -> (u8, u32) {
    let mask = RANS_SCALE - 1;
    let e = lut[(s & mask) as usize];
    let mut ns = ((e >> 8) & 0x7FF) * (s >> RANS_BITS) + (s & mask) - (e >> 19);
    if ns < RANS_L
        && let Some(w) = rev.next()
    {
        ns = (ns << 16) | u16::from_le_bytes(*w) as u32;
    }
    (e as u8, ns)
}

/// Decodes a payload produced by `encode_rans` into `out`.
pub fn decode_rans(
    blob: &[u8],
    sc: &mut ColdCodecScratch,
    out: &mut Vec<u8>,
) -> Result<(), ColdCodecError> {
    out.clear();
    let &tag = blob.first().ok_or(ColdCodecError::Truncated)?;
    if tag == 0 {
        out.extend_from_slice(&blob[1..]);
        return Ok(());
    }
    if tag != 1 {
        return Err(ColdCodecError::InvalidTag(tag));
    }
    let mut p = 1usize;
    let n = u32::from_le_bytes(read_arr(blob, &mut p)?) as usize;
    let nz = u16::from_le_bytes(read_arr(blob, &mut p)?) as usize;
    if nz == 0 || nz > 256 {
        return Err(ColdCodecError::InvalidFreqTable);
    }
    let (mut freq, mut sum) = ([0u16; 256], 0u32);
    for _ in 0..nz {
        let sym = read_arr::<1>(blob, &mut p)?[0] as usize;
        let f = u16::from_le_bytes(read_arr(blob, &mut p)?);
        if f == 0 || freq[sym] != 0 {
            return Err(ColdCodecError::InvalidFreqTable);
        }
        freq[sym] = f;
        sum = sum.saturating_add(f as u32);
    }
    if sum != RANS_SCALE {
        return Err(ColdCodecError::InvalidFreqTable);
    }
    let mut cum = 0u32;
    for (sym, &f) in freq.iter().enumerate() {
        let f32 = f as u32;
        if f32 > 0 {
            sc.rans_lut[cum as usize..(cum + f32) as usize]
                .fill((sym as u32) | (f32 << 8) | (cum << 19));
            cum += f32;
        }
    }
    let n_words = u32::from_le_bytes(read_arr(blob, &mut p)?) as usize;
    let mut s = [0u32; 4];
    for lane in &mut s {
        *lane = u32::from_le_bytes(read_arr(blob, &mut p)?);
    }
    let rev_end = p
        .checked_add(n_words.checked_mul(2).ok_or(ColdCodecError::Truncated)?)
        .ok_or(ColdCodecError::Truncated)?;
    if rev_end != blob.len() {
        return Err(ColdCodecError::Truncated);
    }
    let (rev_words, _) = blob[p..rev_end].as_chunks::<2>();
    let mut rev_it = rev_words.iter().rev();
    out.resize(n, 0);
    let (quads, rem) = out.as_chunks_mut::<4>();
    for chunk in quads {
        for (dst, lane) in chunk.iter_mut().zip(s.iter_mut()) {
            let (b, ns) = rans_step_dec(*lane, &sc.rans_lut, &mut rev_it);
            *lane = ns;
            *dst = b;
        }
    }
    for dst in rem {
        let (b, ns) = rans_step_dec(s[0], &sc.rans_lut, &mut rev_it);
        s[0] = ns;
        *dst = b;
    }
    Ok(())
}

fn try_dict_encode(vals: &[u64], seed: u64) -> Option<(Vec<u64>, Vec<u8>)> {
    let (mut keys, mut lut) = ([0u64; 512], [0u16; 512]);
    let (mut dict, mut idx) = (Vec::new(), Vec::with_capacity(vals.len()));
    for &v in vals {
        let mut slot = (hash_u64(v, seed) as usize) & 511;
        let mut found = None;
        for _ in 0..MAX_PROBES {
            let cur = lut[slot];
            if cur == 0 {
                if dict.len() >= 256 {
                    return None;
                }
                keys[slot] = v;
                lut[slot] = (dict.len() + 1) as u16;
                found = Some(dict.len() as u8);
                dict.push(v);
                break;
            }
            if keys[slot] == v {
                found = Some((cur - 1) as u8);
                break;
            }
            slot = (slot + 1) & 511;
        }
        idx.push(found?);
    }
    Some((dict, idx))
}

/// Encodes a column of NaN-boxed `u64` values using Const, Linear, FOR, Dict+rANS, or Raw.
pub fn encode_column(vals: &[u64], sc: &mut ColdCodecScratch, out: &mut Vec<u8>) {
    out.clear();
    let Some(&v0) = vals.first() else {
        out.push(5);
        return;
    };
    let (n, tag0, b0) = (vals.len(), v0 & 0xFFFF_FFFF_0000_0000, v0 as u32);
    let stride = if n >= 2 {
        vals[1] as u32 as i64 - b0 as i64
    } else {
        0
    };
    let (mut all_eq, mut same_tag, mut linear) =
        (true, true, n >= 2 && i32::try_from(stride).is_ok());
    let (mut expected, mut min_v, mut max_v) = (b0 as i64, b0, b0);
    for &v in vals {
        all_eq &= v == v0;
        if (v & 0xFFFF_FFFF_0000_0000) != tag0 {
            same_tag = false;
            linear = false;
        }
        let x = v as u32;
        linear &= x as i64 == expected;
        expected += stride;
        min_v = min_v.min(x);
        max_v = max_v.max(x);
    }
    if all_eq {
        out.push(0);
        out.extend_from_slice(&v0.to_le_bytes());
        return;
    }
    if same_tag && linear {
        out.push(1);
        out.extend_from_slice(&tag0.to_le_bytes());
        out.extend_from_slice(&b0.to_le_bytes());
        out.extend_from_slice(&(stride as i32).to_le_bytes());
        return;
    }
    let bw = if max_v == min_v {
        0
    } else {
        (32 - (max_v - min_v).leading_zeros()) as u8
    };
    let for_len = if same_tag {
        14 + (n * bw as usize).div_ceil(8)
    } else {
        usize::MAX
    };
    let best_non_dict = for_len.min(1 + n * 8);
    if let Some((dict, idx)) = try_dict_encode(vals, sc.seed)
        && 3 + dict.len() * 8 < best_non_dict
    {
        let mut tmp = Vec::new();
        encode_rans(&idx, sc, &mut tmp);
        if 3 + dict.len() * 8 + tmp.len() < best_non_dict {
            out.push(4);
            out.extend_from_slice(&(dict.len() as u16).to_le_bytes());
            for v in dict {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&tmp);
            return;
        }
    }
    if same_tag && for_len < 1 + n * 8 {
        out.push(3);
        out.extend_from_slice(&tag0.to_le_bytes());
        out.extend_from_slice(&min_v.to_le_bytes());
        out.push(bw);
        if bw > 0 {
            let (mut acc, mut bits, mask) = (
                0u64,
                0u32,
                if bw == 32 { u64::MAX } else { (1u64 << bw) - 1 },
            );
            for &v in vals {
                acc |= (((v as u32 - min_v) as u64) & mask) << bits;
                bits += bw as u32;
                while bits >= 8 {
                    out.push(acc as u8);
                    acc >>= 8;
                    bits -= 8;
                }
            }
            if bits > 0 {
                out.push(acc as u8);
            }
        }
        return;
    }
    out.push(5);
    for &v in vals {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// Decodes a column of `n` values encoded with `encode_column`.
pub fn decode_column(
    raw: &[u8],
    n: usize,
    sc: &mut ColdCodecScratch,
    out: &mut Vec<u64>,
) -> Result<(), ColdCodecError> {
    out.clear();
    n.checked_mul(8).ok_or(ColdCodecError::LengthMismatch)?;
    let mut p = 0usize;
    match read_arr::<1>(raw, &mut p)?[0] {
        0 => out.resize(n, u64::from_le_bytes(read_arr(raw, &mut p)?)),
        1 => {
            let tag0 = u64::from_le_bytes(read_arr(raw, &mut p)?);
            let mut cur = u32::from_le_bytes(read_arr(raw, &mut p)?) as i64;
            let stride = i32::from_le_bytes(read_arr(raw, &mut p)?) as i64;
            out.resize(n, 0);
            for dst in out.iter_mut() {
                *dst = tag0 | (cur as u32 as u64);
                cur += stride;
            }
        }
        3 => {
            let tag0 = u64::from_le_bytes(read_arr(raw, &mut p)?);
            let min_v = u32::from_le_bytes(read_arr(raw, &mut p)?);
            let bw = read_arr::<1>(raw, &mut p)?[0];
            if bw > 32 {
                return Err(ColdCodecError::InvalidTag(bw));
            }
            let src = &raw[p..];
            let need = n
                .checked_mul(bw as usize)
                .ok_or(ColdCodecError::LengthMismatch)?
                .div_ceil(8);
            if src.len() < need {
                return Err(ColdCodecError::Truncated);
            }
            out.resize(n, tag0 | min_v as u64);
            if bw > 0 {
                let (mut acc, mut bits, mut i, mask) = (
                    0u64,
                    0u32,
                    0usize,
                    if bw == 32 { u64::MAX } else { (1u64 << bw) - 1 },
                );
                for dst in out.iter_mut() {
                    while bits < bw as u32 {
                        acc |= (*src.get(i).ok_or(ColdCodecError::Truncated)? as u64) << bits;
                        i += 1;
                        bits += 8;
                    }
                    *dst = tag0 | min_v.wrapping_add((acc & mask) as u32) as u64;
                    acc >>= bw;
                    bits -= bw as u32;
                }
            }
        }
        4 => {
            let dlen = u16::from_le_bytes(read_arr(raw, &mut p)?) as usize;
            if dlen == 0 || dlen > 256 {
                return Err(ColdCodecError::InvalidFreqTable);
            }
            let mut dict = [0u64; 256];
            for d in dict.iter_mut().take(dlen) {
                *d = u64::from_le_bytes(read_arr(raw, &mut p)?);
            }
            let mut idx = Vec::new();
            decode_rans(&raw[p..], sc, &mut idx)?;
            if idx.len() != n {
                return Err(ColdCodecError::LengthMismatch);
            }
            out.reserve(n);
            for k in idx {
                if k as usize >= dlen {
                    return Err(ColdCodecError::InvalidTag(k));
                }
                out.push(dict[k as usize]);
            }
        }
        5 => {
            let expected = n
                .checked_mul(8)
                .and_then(|bytes| bytes.checked_add(1))
                .ok_or(ColdCodecError::LengthMismatch)?;
            if raw.len() != expected {
                return Err(ColdCodecError::LengthMismatch);
            }
            out.reserve(n);
            for _ in 0..n {
                out.push(u64::from_le_bytes(read_arr(raw, &mut p)?));
            }
        }
        other => return Err(ColdCodecError::InvalidTag(other)),
    }
    Ok(())
}

/// O(1) random read for Const, Linear, FOR, and Raw columns; returns `None` for Dict+rANS.
pub fn random_get_column(raw: &[u8], row: usize) -> Result<Option<u64>, ColdCodecError> {
    let mut p = 0usize;
    match read_arr::<1>(raw, &mut p)?[0] {
        0 => Ok(Some(u64::from_le_bytes(read_arr(raw, &mut p)?))),
        1 => {
            let tag0 = u64::from_le_bytes(read_arr(raw, &mut p)?);
            let base = u32::from_le_bytes(read_arr(raw, &mut p)?) as i64;
            let stride = i32::from_le_bytes(read_arr(raw, &mut p)?) as i64;
            let value = (row as i64).wrapping_mul(stride).wrapping_add(base);
            Ok(Some(tag0 | (value as u32 as u64)))
        }
        3 => {
            let tag0 = u64::from_le_bytes(read_arr(raw, &mut p)?);
            let min_v = u32::from_le_bytes(read_arr(raw, &mut p)?);
            let bw = read_arr::<1>(raw, &mut p)?[0];
            if bw > 32 {
                return Err(ColdCodecError::InvalidTag(bw));
            }
            if bw == 0 {
                return Ok(Some(tag0 | min_v as u64));
            }
            let data = &raw[p..];
            let bit_off = row
                .checked_mul(bw as usize)
                .ok_or(ColdCodecError::Truncated)?;
            let end_bit = bit_off
                .checked_add(bw as usize)
                .ok_or(ColdCodecError::Truncated)?;
            if end_bit.div_ceil(8) > data.len() {
                return Err(ColdCodecError::Truncated);
            }
            let (byte_off, shift) = (bit_off >> 3, bit_off & 7);
            let mut w = 0u64;
            for k in 0..8.min(data.len() - byte_off) {
                w |= (data[byte_off + k] as u64) << (k * 8);
            }
            let mask = if bw == 32 { u64::MAX } else { (1u64 << bw) - 1 };
            Ok(Some(
                tag0 | min_v.wrapping_add(((w >> shift) & mask) as u32) as u64,
            ))
        }
        4 => Ok(None),
        5 => {
            p = 1 + row.checked_mul(8).ok_or(ColdCodecError::Truncated)?;
            Ok(Some(u64::from_le_bytes(read_arr(raw, &mut p)?)))
        }
        other => Err(ColdCodecError::InvalidTag(other)),
    }
}

#[inline(always)]
fn key_slice<'a>(strings: &'a [&[u8]], k: (u32, u32, u16)) -> &'a [u8] {
    &strings[k.0 as usize][k.1 as usize..k.1 as usize + k.2 as usize]
}

fn intern_tok(
    strings: &[&[u8]],
    si: u32,
    start: usize,
    end: usize,
    sc: &mut ColdCodecScratch,
    unique: &mut usize,
) {
    let len = end - start;
    if len == 0 {
        return;
    }
    if len > usize::from(u16::MAX) {
        let mut at = start;
        while at < end {
            let stop = end.min(at.saturating_add(usize::from(u16::MAX)));
            intern_tok(strings, si, at, stop, sc, unique);
            at = stop;
        }
        return;
    }
    let tok = &strings[si as usize][start..end];
    let (k, h) = ((si, start as u32, len as u16), hash_bytes(tok, sc.seed));
    let mut slot = (h as usize) & TOK_MASK;
    for _ in 0..MAX_PROBES {
        let c = sc.slot_counts[slot];
        if c == 0 {
            if *unique < TOK_CAP / 2 {
                sc.slot_keys[slot] = k;
                sc.slot_hashes[slot] = h;
                sc.slot_counts[slot] = 1;
                *unique += 1;
                sc.tok_slots.push(slot as u16);
                return;
            }
            break;
        }
        if sc.slot_hashes[slot] == h && key_slice(strings, sc.slot_keys[slot]) == tok {
            sc.slot_counts[slot] = c.saturating_add(1);
            sc.tok_slots.push(slot as u16);
            return;
        }
        slot = (slot + 1) & TOK_MASK;
    }
    sc.tok_slots.push(SLOT_LIT);
    sc.rare_lits.push(k);
}

fn scan_string_tokens(strings: &[&[u8]], sc: &mut ColdCodecScratch) {
    sc.slot_counts.fill(0);
    sc.tok_slots.clear();
    sc.rare_lits.clear();
    let mut unique = 0usize;
    for (si, &b) in strings.iter().enumerate() {
        let (mut start, mut i) = (0usize, 0usize);
        while let Some(rel) = memchr2(b' ', b'/', &b[i..]) {
            i += rel;
            if b[i] == b' ' || (i >= 12 && &b[i - 5..=i] == b"t.co/") {
                intern_tok(strings, si as u32, start, i + 1, sc, &mut unique);
                start = i + 1;
                i += 1;
            } else if i + 1 < b.len() && b[i + 1].is_ascii_digit() {
                intern_tok(strings, si as u32, start, i + 1, sc, &mut unique);
                start = i + 1;
                i = memchr2(b' ', b'/', &b[start..]).map_or(b.len(), |r| start + r);
                intern_tok(strings, si as u32, start, i, sc, &mut unique);
                start = i;
            } else {
                i += 1;
            }
        }
        if start < b.len() {
            intern_tok(strings, si as u32, start, b.len(), sc, &mut unique);
        }
        sc.tok_slots.push(SLOT_END);
    }
}

fn write_raw_strings(strings: &[&[u8]], out: &mut Vec<u8>) {
    out.clear();
    out.push(0);
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    for s in strings {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s);
    }
}

/// Encodes a batch of UTF-8/byte strings with SIMD token-dict + rANS or raw fallback.
pub fn encode_strings(strings: &[&[u8]], sc: &mut ColdCodecScratch, out: &mut Vec<u8>) {
    let total_bytes: usize = strings.iter().map(|s| s.len()).sum();
    let raw_len = 5 + strings.len() * 4 + total_bytes;
    if strings.is_empty() || total_bytes < 64 {
        write_raw_strings(strings, out);
        return;
    }
    scan_string_tokens(strings, sc);
    sc.ranked.clear();
    for slot in 0..TOK_CAP {
        let (c, len) = (sc.slot_counts[slot], sc.slot_keys[slot].2 as u64);
        if c >= 2 && (2..=255).contains(&len) {
            sc.ranked.push(((c as u64) * len, slot as u16));
        }
    }
    sc.ranked
        .sort_unstable_by_key(|entry| core::cmp::Reverse(entry.0));
    sc.slot_to_id.fill(254);
    let dict_len = sc.ranked.len().min(254);
    let (mut dict_bytes, mut dict_lens) = (Vec::new(), [0u8; 254]);
    for (id, &(_, slot)) in sc.ranked.iter().take(dict_len).enumerate() {
        let sidx = (slot as usize) & TOK_MASK;
        let tok = key_slice(strings, sc.slot_keys[sidx]);
        sc.slot_to_id[sidx] = id as u8;
        dict_lens[id] = tok.len() as u8;
        dict_bytes.extend_from_slice(tok);
    }
    let (mut tok_ids, mut lit_lens, mut lit_bytes, mut ri, mut emitted) =
        (Vec::new(), Vec::new(), Vec::new(), 0usize, 0usize);
    for &slot in &sc.tok_slots {
        if slot == SLOT_END {
            tok_ids.push(255);
            continue;
        }
        let lit = if slot == SLOT_LIT {
            ri += 1;
            key_slice(strings, sc.rare_lits[ri - 1])
        } else {
            let sidx = (slot as usize) & TOK_MASK;
            let id = sc.slot_to_id[sidx];
            if id < 254 {
                emitted += key_slice(strings, sc.slot_keys[sidx]).len();
                tok_ids.push(id);
                continue;
            }
            key_slice(strings, sc.slot_keys[sidx])
        };
        emitted += lit.len();
        for chunk in lit.chunks(255) {
            tok_ids.push(254);
            lit_lens.push(chunk.len() as u8);
            lit_bytes.extend_from_slice(chunk);
        }
    }
    if emitted != total_bytes {
        write_raw_strings(strings, out);
        return;
    }
    let (mut s_tok, mut s_len, mut s_lit) = (Vec::new(), Vec::new(), Vec::new());
    encode_rans(&tok_ids, sc, &mut s_tok);
    encode_rans(&lit_lens, sc, &mut s_len);
    encode_rans(&lit_bytes, sc, &mut s_lit);
    let enc_len = 26 + dict_len + dict_bytes.len() + s_tok.len() + s_len.len() + s_lit.len();
    if enc_len >= raw_len {
        write_raw_strings(strings, out);
        return;
    }
    out.clear();
    out.reserve(enc_len);
    out.push(1);
    for v in [
        strings.len() as u32,
        total_bytes as u32,
        dict_bytes.len() as u32,
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.push(dict_len as u8);
    out.extend_from_slice(&dict_lens[..dict_len]);
    out.extend_from_slice(&dict_bytes);
    for stream in [&s_tok, &s_len, &s_lit] {
        out.extend_from_slice(&(stream.len() as u32).to_le_bytes());
        out.extend_from_slice(stream);
    }
}

/// Decodes a string block into flat `arena` bytes and `n + 1` string `offsets`.
pub fn decode_strings(
    blob: &[u8],
    sc: &mut ColdCodecScratch,
    arena: &mut Vec<u8>,
    offsets: &mut Vec<u32>,
) -> Result<(), ColdCodecError> {
    arena.clear();
    offsets.clear();
    let mut p = 0usize;
    let tag = read_arr::<1>(blob, &mut p)?[0];
    if tag == 0 {
        let n = u32::from_le_bytes(read_arr(blob, &mut p)?) as usize;
        let offsets_bytes = n.checked_mul(4).ok_or(ColdCodecError::LengthMismatch)?;
        let remaining = blob.len().saturating_sub(p);
        if offsets_bytes > remaining {
            return Err(ColdCodecError::Truncated);
        }
        let count = n.checked_add(1).ok_or(ColdCodecError::LengthMismatch)?;
        offsets.reserve(count);
        offsets.push(0);
        for _ in 0..n {
            let len = u32::from_le_bytes(read_arr(blob, &mut p)?) as usize;
            let end = p.checked_add(len).ok_or(ColdCodecError::Truncated)?;
            arena.extend_from_slice(blob.get(p..end).ok_or(ColdCodecError::Truncated)?);
            p = end;
            offsets.push(arena.len() as u32);
        }
        return if p == blob.len() {
            Ok(())
        } else {
            Err(ColdCodecError::Truncated)
        };
    }
    if tag != 1 {
        return Err(ColdCodecError::InvalidTag(tag));
    }
    let n_strings = u32::from_le_bytes(read_arr(blob, &mut p)?) as usize;
    let total_bytes = u32::from_le_bytes(read_arr(blob, &mut p)?) as usize;
    let dict_byte_len = u32::from_le_bytes(read_arr(blob, &mut p)?) as usize;
    let dict_len = read_arr::<1>(blob, &mut p)?[0] as usize;
    if dict_len > 254 {
        return Err(ColdCodecError::InvalidTag(dict_len as u8));
    }
    let dict_lens = blob
        .get(p..p.checked_add(dict_len).ok_or(ColdCodecError::Truncated)?)
        .ok_or(ColdCodecError::Truncated)?;
    p += dict_len;
    let dict_src = blob
        .get(
            p..p.checked_add(dict_byte_len)
                .ok_or(ColdCodecError::Truncated)?,
        )
        .ok_or(ColdCodecError::Truncated)?;
    p += dict_byte_len;
    let (mut dict_meta, mut off) = ([0u32; 254], 0usize);
    for (i, &l) in dict_lens.iter().enumerate() {
        dict_meta[i] = ((off as u32) << 8) | (l as u32);
        off += l as usize;
    }
    if off != dict_byte_len {
        return Err(ColdCodecError::LengthMismatch);
    }
    let pad_len = dict_byte_len
        .checked_add(8)
        .ok_or(ColdCodecError::LengthMismatch)?;
    let mut dict_pad = Vec::with_capacity(pad_len);
    dict_pad.extend_from_slice(dict_src);
    dict_pad.resize(pad_len, 0);
    let mut streams = [&[][..]; 3];
    for s in &mut streams {
        let len = u32::from_le_bytes(read_arr(blob, &mut p)?) as usize;
        let end = p.checked_add(len).ok_or(ColdCodecError::Truncated)?;
        *s = blob.get(p..end).ok_or(ColdCodecError::Truncated)?;
        p = end;
    }
    if p != blob.len() {
        return Err(ColdCodecError::Truncated);
    }
    let (mut tok_ids, mut lit_lens, mut lit_bytes) = (Vec::new(), Vec::new(), Vec::new());
    decode_rans(streams[0], sc, &mut tok_ids)?;
    decode_rans(streams[1], sc, &mut lit_lens)?;
    decode_rans(streams[2], sc, &mut lit_bytes)?;
    let arena_len = total_bytes
        .checked_add(8)
        .ok_or(ColdCodecError::LengthMismatch)?;
    arena.resize(arena_len, 0);
    let offset_count = n_strings
        .checked_add(1)
        .ok_or(ColdCodecError::LengthMismatch)?;
    offsets.reserve(offset_count);
    offsets.push(0);
    let (mut wp, mut li, mut lb) = (0usize, 0usize, 0usize);
    for id in tok_ids {
        if id < 254 {
            if id as usize >= dict_len {
                return Err(ColdCodecError::InvalidTag(id));
            }
            let meta = dict_meta[id as usize];
            let (d_off, len) = ((meta >> 8) as usize, (meta & 0xFF) as usize);
            if wp.checked_add(len).is_none_or(|end| end > total_bytes) {
                return Err(ColdCodecError::LengthMismatch);
            }
            if len <= 8 {
                arena[wp..wp + 8].copy_from_slice(&dict_pad[d_off..d_off + 8]);
            } else {
                arena[wp..wp + len].copy_from_slice(&dict_pad[d_off..d_off + len]);
            }
            wp += len;
        } else if id == 255 {
            offsets.push(wp as u32);
        } else {
            let len = *lit_lens.get(li).ok_or(ColdCodecError::Truncated)? as usize;
            li += 1;
            let wp_end = wp.checked_add(len);
            let lb_end = lb.checked_add(len);
            if wp_end.is_none_or(|end| end > total_bytes)
                || lb_end.is_none_or(|end| end > lit_bytes.len())
            {
                return Err(ColdCodecError::LengthMismatch);
            }
            arena[wp..wp + len].copy_from_slice(&lit_bytes[lb..lb + len]);
            wp += len;
            lb += len;
        }
    }
    if wp != total_bytes || offsets.len() != offset_count {
        return Err(ColdCodecError::LengthMismatch);
    }
    arena.truncate(total_bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{format, vec};
    use alloc::string::String;

    fn xorshift(mut s: u64, n: usize) -> Vec<u8> {
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s as u8
            })
            .collect()
    }

    #[test]
    fn rans_round_trip_edge_cases_and_truncation() {
        let (mut sc, mut enc, mut dec) = (ColdCodecScratch::default(), Vec::new(), Vec::new());
        let cases = [
            vec![],
            vec![42],
            vec![7; 500],
            (0u8..=255).collect(),
            xorshift(7, 1024),
            b"the quick brown fox ".repeat(60),
        ];
        for raw in cases {
            encode_rans(&raw, &mut sc, &mut enc);
            assert!(enc.len() <= raw.len() + 1);
            decode_rans(&enc, &mut sc, &mut dec).unwrap();
            assert_eq!(dec, raw);
        }
        let rep = b"aaaaaaaaaabbbbbcccccddddd".repeat(40);
        encode_rans(&rep, &mut sc, &mut enc);
        assert_eq!(enc[0], 1);
        for cut in 0..enc.len() {
            assert!(decode_rans(&enc[..cut], &mut sc, &mut dec).is_err());
        }
        assert_eq!(
            decode_rans(&[99, 0], &mut sc, &mut dec),
            Err(ColdCodecError::InvalidTag(99))
        );
    }

    #[test]
    fn column_all_modes_random_get_and_truncation() {
        let (mut sc, mut enc, mut dec) = (ColdCodecScratch::default(), Vec::new(), Vec::new());
        const TAG: u64 = 0xFFFF_0000_0000_0000;
        let cols: [(u8, Vec<u64>); 5] = [
            (0, vec![TAG | 7; 200]),
            (1, (0..200).map(|i| TAG | (1000 + i * 3)).collect()),
            (3, (0..200).map(|i| TAG | ((i * 37) % 120)).collect()),
            (
                4,
                (0..500)
                    .map(|i| {
                        if i % 10 == 0 {
                            TAG | 1
                        } else {
                            0xFFFA_0000_0000_0002
                        }
                    })
                    .collect(),
            ),
            (5, (0..50).map(|i| (i as u64).wrapping_mul(FX_K)).collect()),
        ];
        for (tag, col) in cols {
            encode_column(&col, &mut sc, &mut enc);
            assert_eq!(enc[0], tag);
            decode_column(&enc, col.len(), &mut sc, &mut dec).unwrap();
            assert_eq!(dec, col);
            for (row, &want) in col.iter().enumerate().step_by(17) {
                if let Some(got) = random_get_column(&enc, row).unwrap() {
                    assert_eq!(got, want);
                }
            }
            assert!(decode_column(&enc[..enc.len() - 1], col.len(), &mut sc, &mut dec).is_err());
        }
        encode_column(&[], &mut sc, &mut enc);
        decode_column(&enc, 0, &mut sc, &mut dec).unwrap();
        assert!(dec.is_empty());
    }

    #[test]
    fn column_decoder_rejects_oversized_counts_and_truncated_for_bits() {
        let (mut sc, mut dec) = (ColdCodecScratch::default(), Vec::new());
        let mut const_col = vec![0u8];
        const_col.extend_from_slice(&7u64.to_le_bytes());
        assert_eq!(
            decode_column(&const_col, usize::MAX, &mut sc, &mut dec),
            Err(ColdCodecError::LengthMismatch)
        );
        let mut for_col = vec![3u8];
        for_col.extend_from_slice(&0u64.to_le_bytes());
        for_col.extend_from_slice(&0u32.to_le_bytes());
        for_col.push(8);
        for_col.push(5);
        assert_eq!(
            random_get_column(&for_col, 1),
            Err(ColdCodecError::Truncated)
        );
        for_col.push(6);
        assert_eq!(random_get_column(&for_col, 1), Ok(Some(6)));
    }

    #[test]
    fn strings_round_trip_boundaries_urls_and_reuse() {
        let (mut sc, mut enc, mut arena, mut offs) = (
            ColdCodecScratch::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let mut corpus: Vec<String> = [0, 1, 15, 16, 17, 31, 32, 33]
            .into_iter()
            .map(|l| "a".repeat(l))
            .collect();
        for i in 0..80 {
            corpus.push(format!(
                "https://pbs.twimg.com/profile_images/{}/avatar.jpg",
                100 + (i % 10)
            ));
            corpus.push(format!("the new release looks fast https://t.co/{i:07x}"));
        }
        let refs: Vec<&[u8]> = corpus.iter().map(String::as_bytes).collect();
        encode_strings(&refs, &mut sc, &mut enc);
        assert_eq!(enc[0], 1);
        assert!(enc.len() * 3 < refs.iter().map(|s| s.len()).sum::<usize>());
        decode_strings(&enc, &mut sc, &mut arena, &mut offs).unwrap();
        for (i, want) in refs.iter().enumerate() {
            assert_eq!(&arena[offs[i] as usize..offs[i + 1] as usize], *want);
        }
        assert!(decode_strings(&enc[..enc.len() - 1], &mut sc, &mut arena, &mut offs).is_err());
        let small: [&[u8]; 2] = [b"hi", b""];
        encode_strings(&small, &mut sc, &mut enc);
        let (mut fresh, mut enc_fresh) = (ColdCodecScratch::with_seed(sc.seed), Vec::new());
        encode_strings(&small, &mut fresh, &mut enc_fresh);
        assert_eq!(enc, enc_fresh);
    }

    #[test]
    fn strings_with_tokens_past_u16_round_trip() {
        let (mut sc, mut enc, mut arena, mut offs) = (
            ColdCodecScratch::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        for len in [65_535usize, 65_536, 131_072] {
            let long = vec![b'x'; len];
            let mut second = vec![b'y'; 1000];
            second[0] = b' ';
            let refs: [&[u8]; 2] = [&long, &second];
            encode_strings(&refs, &mut sc, &mut enc);
            decode_strings(&enc, &mut sc, &mut arena, &mut offs)
                .unwrap_or_else(|error| panic!("len {len}: {error:?}"));
            assert_eq!(offs.len(), 3, "len {len}");
            for (index, want) in refs.iter().enumerate() {
                assert_eq!(
                    &arena[offs[index] as usize..offs[index + 1] as usize],
                    *want,
                    "len {len} string {index}"
                );
            }
        }
        let short = vec![b'z'; 65_534];
        let refs: [&[u8]; 1] = [&short];
        encode_strings(&refs, &mut sc, &mut enc);
        decode_strings(&enc, &mut sc, &mut arena, &mut offs).expect("short round trip");
        assert_eq!(&arena[..], &short[..]);
    }

    #[test]
    fn string_decoder_rejects_wrapping_length_headers() {
        let (mut sc, mut arena, mut offs) = (ColdCodecScratch::default(), Vec::new(), Vec::new());
        let mut tag0 = vec![0u8];
        tag0.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_strings(&tag0, &mut sc, &mut arena, &mut offs).is_err());
    }
}
