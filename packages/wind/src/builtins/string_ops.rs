// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 string kernels with SWAR/SIMD byte search and Latin-1 preservation.

use std::borrow::Cow;
use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use icu_properties::props::{CaseIgnorable, Cased};
use icu_properties::CodePointSetData;
use memchr::memmem;
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::string::{StringArena, StringKind};
use crate::value::StringId;

type JsResult<T> = Result<T, JsError>;
type Bounds = Option<(u32, u32)>;
type Spans = Vec<(u32, u32)>;
type Find<T> = fn(&[T], &[T]) -> Option<usize>;
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
const LOW_SEVEN: u64 = 0x7F7F_7F7F_7F7F_7F7F;
const ONES: u64 = 0x0101_0101_0101_0101;
const WORD_BYTES: usize = 8;
const SIMD_THRESHOLD: usize = 32;
const REPLACEMENT: u16 = 0xFFFD;
const MAX_STRING_UNITS: u64 = crate::string::MAX_STRING_UNITS as u64;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const SIMD_BYTES: usize = 16;

const ASCII_TABLE: [u8; 128] = {
    let mut table = [0u8; 128];
    let mut index = 0usize;
    while index < 128 {
        table[index] = index as u8;
        index += 1;
    }
    table
};

pub const fn is_whitespace(unit: u16) -> bool {
    matches!(
        unit,
        0x0009..=0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000..=0x200A | 0x2028
            | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}
const fn is_lead(unit: u16) -> bool {
    unit & 0xFC00 == 0xD800
}
const fn is_trail(unit: u16) -> bool {
    unit & 0xFC00 == 0xDC00
}
fn load_u64(chunk: &[u8]) -> u64 {
    let mut buf = [0u8; WORD_BYTES];
    buf.copy_from_slice(chunk);
    u64::from_le_bytes(buf)
}
fn eq_mask(word: u64, byte: u8) -> u64 {
    let x = word ^ (u64::from(byte) * ONES);
    !((x & LOW_SEVEN).wrapping_add(0x7F7F_7F7F_7F7F_7F7F) | x) & HIGH_BITS
}
fn ge_mask(word: u64, byte: u8) -> u64 {
    (word | HIGH_BITS).wrapping_sub(u64::from(byte) * ONES) & HIGH_BITS
}
fn le_mask(word: u64, byte: u8) -> u64 {
    HIGH_BITS & !ge_mask(word, byte.saturating_add(1))
}
fn case_mask(word: u64, to_upper: bool) -> u64 {
    let (low, high) = if to_upper { (b'a', b'z') } else { (b'A', b'Z') };
    ge_mask(word, low) & le_mask(word, high)
}
fn find_byte_swar(haystack: &[u8], needle: u8) -> Option<usize> {
    let mut offset = 0usize;
    for chunk in haystack.chunks_exact(WORD_BYTES) {
        let mask = eq_mask(load_u64(chunk), needle);
        if mask != 0 {
            return Some(offset + (mask.trailing_zeros() / 8) as usize);
        }
        offset += WORD_BYTES;
    }
    haystack[offset..]
        .iter()
        .position(|&b| b == needle)
        .map(|rel| offset + rel)
}
fn rfind_byte_swar(haystack: &[u8], needle: u8) -> Option<usize> {
    let mut end = haystack.len();
    while end >= WORD_BYTES {
        let mask = eq_mask(load_u64(&haystack[end - WORD_BYTES..end]), needle);
        if mask != 0 {
            let lane = (63 - mask.leading_zeros()) / 8;
            return Some(end - WORD_BYTES + lane as usize);
        }
        end -= WORD_BYTES;
    }
    haystack[..end].iter().rposition(|&b| b == needle)
}
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn load_v128(chunk: &[u8]) -> Option<core::arch::wasm32::v128> {
    let lane = <&[u8; SIMD_BYTES]>::try_from(chunk).ok()?;
    let lo = u64::from_le_bytes(lane[..8].try_into().ok()?);
    let hi = u64::from_le_bytes(lane[8..].try_into().ok()?);
    Some(core::arch::wasm32::u64x2(lo, hi))
}
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn find_byte_simd(haystack: &[u8], needle: u8) -> Option<usize> {
    use core::arch::wasm32::{i8x16_bitmask, i8x16_eq, i8x16_splat};
    let target = i8x16_splat(needle as i8);
    let mut offset = 0usize;
    for chunk in haystack.chunks_exact(SIMD_BYTES) {
        let Some(vector) = load_v128(chunk) else {
            break;
        };
        let mask = i8x16_bitmask(i8x16_eq(vector, target));
        if mask != 0 {
            return Some(offset + mask.trailing_zeros() as usize);
        }
        offset += SIMD_BYTES;
    }
    haystack[offset..]
        .iter()
        .position(|&b| b == needle)
        .map(|rel| offset + rel)
}
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn rfind_byte_simd(haystack: &[u8], needle: u8) -> Option<usize> {
    use core::arch::wasm32::{i8x16_bitmask, i8x16_eq, i8x16_splat};
    let target = i8x16_splat(needle as i8);
    let mut end = haystack.len();
    while end >= SIMD_BYTES {
        let Some(vector) = load_v128(&haystack[end - SIMD_BYTES..end]) else {
            break;
        };
        let mask = i8x16_bitmask(i8x16_eq(vector, target));
        if mask != 0 {
            return Some(end - SIMD_BYTES + u32::from(mask).ilog2() as usize);
        }
        end -= SIMD_BYTES;
    }
    haystack[..end].iter().rposition(|&b| b == needle)
}
pub fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    if haystack.len() < SIMD_THRESHOLD {
        return find_byte_swar(haystack, needle);
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    return find_byte_simd(haystack, needle);
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    return memchr::memchr(needle, haystack);
}
pub fn rfind_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    if haystack.len() < SIMD_THRESHOLD {
        return rfind_byte_swar(haystack, needle);
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    return rfind_byte_simd(haystack, needle);
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    return memchr::memrchr(needle, haystack);
}
pub fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    match needle {
        [] => Some(0),
        [byte] => find_byte(haystack, *byte),
        _ => memmem::find(haystack, needle),
    }
}
pub fn rfind_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    match needle {
        [] => Some(haystack.len()),
        [byte] => rfind_byte(haystack, *byte),
        _ => memmem::rfind(haystack, needle),
    }
}
fn find_units(hay: &[u16], needle: &[u16]) -> Option<usize> {
    match needle {
        [] => Some(0),
        [only] => hay.iter().position(|&u| u == *only),
        _ => hay.windows(needle.len()).position(|w| w == needle),
    }
}
fn rfind_units(hay: &[u16], needle: &[u16]) -> Option<usize> {
    match needle {
        [] => Some(hay.len()),
        [only] => hay.iter().rposition(|&u| u == *only),
        _ => hay.windows(needle.len()).rposition(|w| w == needle),
    }
}
fn latin1_ref(arena: &StringArena, id: StringId) -> Option<&[u8]> {
    if !id.is_gc_managed() {
        return match id.0 {
            0 => Some(&[]),
            1..=128 => Some(&ASCII_TABLE[(id.0 - 1) as usize..id.0 as usize]),
            _ => None,
        };
    }
    match arena.get(id).map(|data| &data.kind) {
        Some(StringKind::Ascii(text)) => Some(text.as_bytes()),
        Some(StringKind::Latin1(bytes)) => Some(bytes),
        _ => None,
    }
}
fn pair_op<T>(
    heap: &mut Heap,
    left: StringId,
    right: StringId,
    on_bytes: impl FnOnce(&[u8], &[u8]) -> T,
    on_units: impl FnOnce(&[u16], &[u16]) -> T,
) -> T {
    heap.strings.flatten(left);
    heap.strings.flatten(right);
    if let (Some(a), Some(b)) = (
        latin1_ref(&heap.strings, left),
        latin1_ref(&heap.strings, right),
    ) {
        return on_bytes(a, b);
    }
    let a = heap.strings.code_units(left);
    let b = heap.strings.code_units(right);
    on_units(&a, &b)
}
fn pair_latin1<T>(
    heap: &mut Heap,
    left: StringId,
    right: StringId,
    run: impl FnOnce(&[u8], &[u8]) -> T,
) -> Option<T> {
    heap.strings.flatten(left);
    heap.strings.flatten(right);
    Some(run(
        latin1_ref(&heap.strings, left)?,
        latin1_ref(&heap.strings, right)?,
    ))
}
fn all_units(heap: &mut Heap, id: StringId) -> Vec<u16> {
    heap.strings.flatten(id);
    match latin1_ref(&heap.strings, id) {
        Some(bytes) => bytes.iter().map(|&byte| u16::from(byte)).collect(),
        None => heap.strings.code_units(id),
    }
}
fn dec(units: &[u16], index: usize) -> (Option<char>, usize) {
    match char::decode_utf16(units[index..].iter().copied()).next() {
        Some(Ok(ch)) => (Some(ch), index + ch.len_utf16()),
        _ => (None, index + 1),
    }
}
fn prev(units: &[u16], end: usize) -> (Option<char>, usize) {
    if end == 0 {
        return (None, 0);
    }
    let paired = end >= 2 && is_trail(units[end - 1]) && is_lead(units[end - 2]);
    let start = if paired { end - 2 } else { end - 1 };
    (dec(units, start).0, start)
}
fn is_cased_context(units: &[u16], index: usize, forward: bool) -> bool {
    let cased = CodePointSetData::new::<Cased>();
    let ignorable = CodePointSetData::new::<CaseIgnorable>();
    let mut at = index;
    while at > 0 && at < units.len() {
        let (scalar, next) = if forward {
            dec(units, at)
        } else {
            prev(units, at)
        };
        let Some(ch) = scalar else { return false };
        if ignorable.contains(ch) {
            at = next
        } else {
            return cased.contains(ch);
        }
    }
    false
}
fn is_final_sigma(units: &[u16], index: usize) -> bool {
    is_cased_context(units, index, false) && !is_cased_context(units, index + 1, true)
}
fn ascii_case_scan(bytes: &[u8], to_upper: bool) -> Option<bool> {
    let mut chunks = bytes.chunks_exact(WORD_BYTES);
    let mut changed = false;
    for chunk in chunks.by_ref() {
        let word = load_u64(chunk);
        if word & HIGH_BITS != 0 {
            return None;
        }
        changed |= case_mask(word, to_upper) != 0;
    }
    for &byte in chunks.remainder() {
        if !byte.is_ascii() {
            return None;
        }
        changed |= if to_upper {
            byte.is_ascii_lowercase()
        } else {
            byte.is_ascii_uppercase()
        };
    }
    Some(changed)
}
fn ascii_case_map(bytes: &[u8], to_upper: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut chunks = bytes.chunks_exact(WORD_BYTES);
    for chunk in chunks.by_ref() {
        let word = load_u64(chunk);
        let mask = case_mask(word, to_upper) >> 2;
        let mapped = if to_upper { word & !mask } else { word | mask };
        out.extend_from_slice(&mapped.to_le_bytes());
    }
    for &byte in chunks.remainder() {
        out.push(if to_upper {
            byte.to_ascii_uppercase()
        } else {
            byte.to_ascii_lowercase()
        });
    }
    out
}
fn push_chars(out: &mut Vec<u16>, chars: impl Iterator<Item = char>) {
    for ch in chars {
        let mut buf = [0u16; 2];
        out.extend_from_slice(ch.encode_utf16(&mut buf));
    }
}
fn unicode_case(units: &[u16], to_upper: bool) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    while index < units.len() {
        let (scalar, next) = dec(units, index);
        let Some(ch) = scalar else {
            out.push(units[index]);
            index = next;
            continue;
        };
        if to_upper {
            push_chars(&mut out, ch.to_uppercase());
        } else if ch == 'Σ' && is_final_sigma(units, index) {
            out.push(0x03C2);
        } else {
            push_chars(&mut out, ch.to_lowercase());
        }
        index = next;
    }
    out
}
fn clamp_position(position: i64, len: usize) -> usize {
    (position.max(0) as u64).min(len as u64) as usize
}
fn relative_index(index: i64, len: usize) -> usize {
    if index >= 0 {
        return (index as u64).min(len as u64) as usize;
    }
    let shifted = (len as i64).saturating_add(index);
    if shifted <= 0 { 0 } else { shifted as usize }
}
pub fn index_of(heap: &mut Heap, hay: StringId, needle: StringId, pos: i64) -> Option<usize> {
    let len = heap.strings.len(hay) as usize;
    let start = clamp_position(pos, len);
    let needle_len = heap.strings.len(needle) as usize;
    if needle_len == 0 {
        return Some(start);
    }
    if needle_len > len - start {
        return None;
    }
    pair_op(
        heap,
        hay,
        needle,
        |hay, pat| find_bytes(&hay[start..], pat).map(|rel| start + rel),
        |hay, pat| find_units(&hay[start..], pat).map(|rel| start + rel),
    )
}
pub fn last_index_of(heap: &mut Heap, hay: StringId, needle: StringId, pos: i64) -> Option<usize> {
    let len = heap.strings.len(hay) as usize;
    let limit = clamp_position(pos, len);
    let needle_len = heap.strings.len(needle) as usize;
    if needle_len == 0 {
        return Some(limit);
    }
    if needle_len > len {
        return None;
    }
    let prefix = len.min(limit.saturating_add(needle_len));
    pair_op(
        heap,
        hay,
        needle,
        |hay, pat| rfind_bytes(&hay[..prefix], pat),
        |hay, pat| rfind_units(&hay[..prefix], pat),
    )
}
pub fn includes(heap: &mut Heap, hay: StringId, needle: StringId, pos: i64) -> bool {
    index_of(heap, hay, needle, pos).is_some()
}
pub fn starts_with(heap: &mut Heap, hay: StringId, needle: StringId, pos: i64) -> bool {
    let len = heap.strings.len(hay) as usize;
    let start = clamp_position(pos, len);
    let needle_len = heap.strings.len(needle) as usize;
    if needle_len == 0 {
        return true;
    }
    if needle_len > len - start {
        return false;
    }
    pair_op(
        heap,
        hay,
        needle,
        |hay, pat| hay[start..start + pat.len()] == *pat,
        |hay, pat| hay[start..start + pat.len()] == *pat,
    )
}
pub fn ends_with(heap: &mut Heap, hay: StringId, needle: StringId, end_pos: i64) -> bool {
    let len = heap.strings.len(hay) as usize;
    let end = clamp_position(end_pos, len);
    let needle_len = heap.strings.len(needle) as usize;
    if needle_len == 0 {
        return true;
    }
    if needle_len > end {
        return false;
    }
    pair_op(
        heap,
        hay,
        needle,
        |hay, pat| hay[end - pat.len()..end] == *pat,
        |hay, pat| hay[end - pat.len()..end] == *pat,
    )
}
fn trim_bounds<T: Copy>(slice: &[T], unit: impl Fn(T) -> u16, head: bool, tail: bool) -> Bounds {
    let mut start = 0usize;
    let mut end = slice.len();
    while head && start < end && is_whitespace(unit(slice[start])) {
        start += 1;
    }
    while tail && end > start && is_whitespace(unit(slice[end - 1])) {
        end -= 1;
    }
    (start != 0 || end != slice.len()).then_some((start as u32, end as u32))
}
fn trim_impl(heap: &mut Heap, id: StringId, trim_start: bool, trim_end: bool) -> StringId {
    heap.strings.flatten(id);
    let bounds = if let Some(bytes) = latin1_ref(&heap.strings, id) {
        trim_bounds(bytes, u16::from, trim_start, trim_end)
    } else {
        let units = heap.strings.code_units(id);
        trim_bounds(&units, |unit| unit, trim_start, trim_end)
    };
    match bounds {
        None => id,
        Some((start, end)) => slice_units(heap, id, start as usize, end as usize),
    }
}
pub fn trim(heap: &mut Heap, id: StringId) -> StringId {
    trim_impl(heap, id, true, true)
}
pub fn trim_start(heap: &mut Heap, id: StringId) -> StringId {
    trim_impl(heap, id, true, false)
}
pub fn trim_end(heap: &mut Heap, id: StringId) -> StringId {
    trim_impl(heap, id, false, true)
}
fn case_impl(heap: &mut Heap, id: StringId, to_upper: bool) -> StringId {
    heap.strings.flatten(id);
    let ascii = latin1_ref(&heap.strings, id).and_then(|bytes| ascii_case_scan(bytes, to_upper));
    if ascii == Some(false) {
        return id;
    }
    if ascii == Some(true) {
        let mapped = latin1_ref(&heap.strings, id).map(|bytes| ascii_case_map(bytes, to_upper));
        if let Some(bytes) = mapped {
            return heap.strings.intern_latin1(&bytes);
        }
    }
    let units = all_units(heap, id);
    heap.strings.intern_utf16(&unicode_case(&units, to_upper))
}
pub fn to_lower_case(heap: &mut Heap, id: StringId) -> StringId {
    case_impl(heap, id, false)
}
pub fn to_upper_case(heap: &mut Heap, id: StringId) -> StringId {
    case_impl(heap, id, true)
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NormalizationForm {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}
fn normalize_segment<'a>(segment: &'a [u16], form: NormalizationForm) -> Cow<'a, [u16]> {
    match form {
        NormalizationForm::Nfc => ComposingNormalizerBorrowed::new_nfc().normalize_utf16(segment),
        NormalizationForm::Nfd => DecomposingNormalizerBorrowed::new_nfd().normalize_utf16(segment),
        NormalizationForm::Nfkc => ComposingNormalizerBorrowed::new_nfkc().normalize_utf16(segment),
        NormalizationForm::Nfkd => {
            DecomposingNormalizerBorrowed::new_nfkd().normalize_utf16(segment)
        }
    }
}
fn scalar_span(units: &[u16], index: usize) -> (usize, bool) {
    let unit = units[index];
    if is_lead(unit) && units.get(index + 1).is_some_and(|&next| is_trail(next)) {
        return (index + 2, false);
    }
    (index + 1, is_lead(unit) || is_trail(unit))
}
fn normalize_units(units: &[u16], form: NormalizationForm) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut segment_start = 0usize;
    let mut index = 0usize;
    while index < units.len() {
        let (next, lone) = scalar_span(units, index);
        if lone {
            if index > segment_start {
                out.extend_from_slice(
                    normalize_segment(&units[segment_start..index], form).as_ref(),
                );
            }
            out.push(units[index]);
            segment_start = next;
        }
        index = next;
    }
    if segment_start < units.len() {
        out.extend_from_slice(normalize_segment(&units[segment_start..], form).as_ref());
    }
    out
}
pub fn normalize(heap: &mut Heap, id: StringId, form: NormalizationForm) -> StringId {
    heap.strings.flatten(id);
    if latin1_ref(&heap.strings, id).is_some_and(|bytes| bytes.iter().all(u8::is_ascii)) {
        return id;
    }
    let units = all_units(heap, id);
    if units.is_empty() {
        return id;
    }
    let normalized = normalize_units(&units, form);
    if normalized == units {
        return id;
    }
    heap.strings.intern_utf16(&normalized)
}
fn units_well_formed(units: &[u16]) -> bool {
    let mut index = 0usize;
    while index < units.len() {
        let (next, lone) = scalar_span(units, index);
        if lone {
            return false;
        }
        index = next;
    }
    true
}
pub fn is_well_formed(heap: &Heap, id: StringId) -> bool {
    if !heap.strings.is_utf16(id) {
        return true;
    }
    units_well_formed(&heap.strings.code_units(id))
}
pub fn to_well_formed(heap: &mut Heap, id: StringId) -> StringId {
    if !heap.strings.is_utf16(id) {
        return id;
    }
    let units = heap.strings.code_units(id);
    if units_well_formed(&units) {
        return id;
    }
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    while index < units.len() {
        let (next, lone) = scalar_span(&units, index);
        if lone {
            out.push(REPLACEMENT);
        } else {
            out.extend_from_slice(&units[index..next]);
        }
        index = next;
    }
    heap.strings.intern_utf16(&out)
}
fn invalid_length<T>() -> JsResult<T> {
    Err(JsError::new(ErrorKind::RangeError, "Invalid string length"))
}
fn reserve<T>(count: usize) -> JsResult<Vec<T>> {
    let mut out = Vec::new();
    if out.try_reserve_exact(count).is_err() {
        return invalid_length();
    }
    Ok(out)
}
fn extend_pattern<T: Copy>(out: &mut Vec<T>, pattern: &[T], total: usize) {
    if total == 0 || pattern.is_empty() {
        return;
    }
    let base = out.len();
    let first = total.min(pattern.len());
    out.extend_from_slice(&pattern[..first]);
    let mut filled = first;
    while filled < total {
        let take = filled.min(total - filled);
        out.extend_from_within(base..base + take);
        filled += take;
    }
}
fn place_padded<T: Copy>(out: &mut Vec<T>, text: &[T], fill: &[T], need: usize, at_start: bool) {
    if at_start {
        extend_pattern(out, fill, need);
        out.extend_from_slice(text);
    } else {
        out.extend_from_slice(text);
        extend_pattern(out, fill, need);
    }
}
fn pad_impl(
    heap: &mut Heap,
    id: StringId,
    target: i64,
    pad: StringId,
    at_start: bool,
) -> JsResult<StringId> {
    let len = heap.strings.len(id) as usize;
    if target <= len as i64 {
        return Ok(id);
    }
    if target as u64 > MAX_STRING_UNITS {
        return invalid_length();
    }
    let target = target as usize;
    if heap.strings.len(pad) == 0 {
        return Ok(id);
    }
    let need = target - len;
    let built = pair_latin1(heap, id, pad, |text, fill| {
        let mut out = reserve::<u8>(target)?;
        place_padded(&mut out, text, fill, need, at_start);
        Ok(out)
    });
    if let Some(bytes) = built {
        return Ok(heap.strings.intern_latin1(&bytes?));
    }
    let text = heap.strings.code_units(id);
    let fill = heap.strings.code_units(pad);
    let mut out = reserve::<u16>(target)?;
    place_padded(&mut out, &text, &fill, need, at_start);
    Ok(heap.strings.intern_utf16(&out))
}
pub fn pad_start(heap: &mut Heap, id: StringId, target: i64, pad: StringId) -> JsResult<StringId> {
    pad_impl(heap, id, target, pad, true)
}
pub fn pad_end(heap: &mut Heap, id: StringId, target: i64, pad: StringId) -> JsResult<StringId> {
    pad_impl(heap, id, target, pad, false)
}
pub fn repeat(heap: &mut Heap, id: StringId, count: i64) -> JsResult<StringId> {
    if count < 0 {
        return Err(JsError::new(ErrorKind::RangeError, "Invalid count value"));
    }
    let len = heap.strings.len(id) as usize;
    if count == 0 || len == 0 {
        return Ok(StringId::EMPTY);
    }
    let total = (len as u64)
        .checked_mul(count as u64)
        .filter(|&value| value <= MAX_STRING_UNITS);
    let Some(total) = total else {
        return invalid_length();
    };
    pad_impl(heap, id, total as i64, id, false)
}
fn slice_units(heap: &mut Heap, id: StringId, start: usize, end: usize) -> StringId {
    if end <= start {
        return StringId::EMPTY;
    }
    heap.strings.slice(id, start as u32, (end - start) as u32)
}
pub fn slice(heap: &mut Heap, id: StringId, start: i64, end: Option<i64>) -> StringId {
    let len = heap.strings.len(id) as usize;
    let start = relative_index(start, len);
    let end = end.map_or(len, |value| relative_index(value, len));
    slice_units(heap, id, start, end)
}
pub fn substring(heap: &mut Heap, id: StringId, start: i64, end: Option<i64>) -> StringId {
    let len = heap.strings.len(id) as usize;
    let mut start = clamp_position(start, len);
    let mut end = end.map_or(len, |value| clamp_position(value, len));
    if start > end {
        core::mem::swap(&mut start, &mut end);
    }
    slice_units(heap, id, start, end)
}
pub fn substr(heap: &mut Heap, id: StringId, start: i64, length: Option<i64>) -> StringId {
    let len = heap.strings.len(id) as usize;
    let start = relative_index(start, len);
    let remaining = (len - start) as i64;
    let take = length.unwrap_or(i64::MAX).clamp(0, remaining) as usize;
    slice_units(heap, id, start, start + take)
}
fn split_spans<T: Copy + Eq>(hay: &[T], sep: &[T], lim: usize, find: Find<T>) -> Spans {
    let mut spans = Vec::new();
    let mut start = 0usize;
    while spans.len() < lim {
        let Some(rel) = find(&hay[start..], sep) else {
            break;
        };
        let at = start + rel;
        spans.push((start as u32, (at - start) as u32));
        start = at + sep.len();
    }
    if spans.len() < lim {
        spans.push((start as u32, (hay.len() - start) as u32));
    }
    spans
}
pub fn split_str(
    heap: &mut Heap,
    id: StringId,
    sep: Option<StringId>,
    limit: usize,
) -> Vec<StringId> {
    if limit == 0 {
        return Vec::new();
    }
    let Some(separator) = sep else {
        return vec![id];
    };
    if heap.strings.len(separator) == 0 {
        let pieces = (heap.strings.len(id) as usize).min(limit);
        return (0..pieces)
            .map(|index| heap.strings.slice(id, index as u32, 1))
            .collect();
    }
    let spans = pair_latin1(heap, id, separator, |hay, sep| {
        split_spans(hay, sep, limit, find_bytes)
    });
    let spans = match spans {
        Some(spans) => spans,
        None => {
            let hay = heap.strings.code_units(id);
            let sep = heap.strings.code_units(separator);
            split_spans(&hay, &sep, limit, find_units)
        }
    };
    spans
        .into_iter()
        .map(|(start, len)| heap.strings.slice(id, start, len))
        .collect()
}

#[cfg(test)]
#[path = "string_ops_tests.rs"]
mod tests;
