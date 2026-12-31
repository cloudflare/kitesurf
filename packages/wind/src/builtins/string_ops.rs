// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 string kernels with SWAR/SIMD byte search and Latin-1 preservation.

#[cfg(not(any(feature = "local-unicode-normalize", feature = "host-delegation")))]
compile_error!("String normalization needs local-unicode-normalize or host-delegation");

#[cfg(feature = "local-unicode-normalize")]
use alloc::borrow::Cow;
use core::ops::ControlFlow;
use alloc::vec::Vec;
#[cfg(feature = "local-unicode-normalize")]
use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use icu_properties::props::{CaseIgnorable, Cased};
use icu_properties::CodePointSetData;
use memchr::memmem;
#[path = "string_split.rs"]
mod split;

pub(crate) use split::{BudgetedArrayBuilder, match_starts};
#[cfg(test)]
pub(crate) use split::{try_match_starts, try_split_flat_byte, try_split_str};
pub use split::{split_flat_byte, split_str};
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::string::{
    SHORT_ASCII, Text, WideSlice, check_string_limit, invalid_string_length, reserve_string_exact,
    reserve_string_units,
};
use crate::value::StringId;

type JsResult<T> = Result<T, JsError>;
type Bounds = Option<(u32, u32)>;
pub(crate) use super::string::{MatchStarts, Starts};
type Find<T> = fn(&[T], &[T]) -> Option<usize>;
const SEARCH_BUDGET_FACTOR: usize = 4;
const SEARCH_BUDGET_SLACK: usize = 64;
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
const LOW_SEVEN: u64 = 0x7F7F_7F7F_7F7F_7F7F;
const ONES: u64 = 0x0101_0101_0101_0101;
const WORD_BYTES: usize = 8;
const SIMD_THRESHOLD: usize = 32;
const REPLACEMENT: u16 = 0xFFFD;
const MAX_STRING_UNITS: u64 = crate::string::MAX_STRING_UNITS as u64;

pub const fn is_whitespace(unit: u16) -> bool {
    matches!(
        unit,
        0x0009..=0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000..=0x200A | 0x2028
            | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}
pub(crate) const fn is_lead(unit: u16) -> bool {
    unit & 0xFC00 == 0xD800
}
pub(crate) const fn is_trail(unit: u16) -> bool {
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
fn case_mask(word: u64, to_upper: bool) -> u64 {
    let (low, high) = if to_upper { (b'a', b'z') } else { (b'A', b'Z') };
    ge_mask(word, low) & HIGH_BITS & !ge_mask(word, high.saturating_add(1))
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
pub fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    if haystack.len() < SIMD_THRESHOLD {
        return find_byte_swar(haystack, needle);
    }
    memchr::memchr(needle, haystack)
}
pub fn rfind_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    if haystack.len() < SIMD_THRESHOLD {
        return rfind_byte_swar(haystack, needle);
    }
    memchr::memrchr(needle, haystack)
}
/// SWAR first-and-last-byte substring filter (Wojciech Mula's 8-way scan).
#[inline]
fn find_bytes_swar(hay: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(start.min(hay.len()));
    }
    if n == 1 {
        return find_byte_swar(hay.get(start..)?, needle[0]).map(|rel| start + rel);
    }
    let max_start = hay.len().checked_sub(n)?;
    if start > max_start {
        return None;
    }
    let (first, last) = (needle[0], needle[n - 1]);
    let mid = &needle[1..n - 1];
    let first_slice = &hay[start..=max_start];
    let last_slice = &hay[start + n - 1..=max_start + n - 1];
    let first_splat = u64::from(first) * ONES;
    let last_splat = u64::from(last) * ONES;
    let mut offset = start;
    for (fc, lc) in first_slice
        .chunks_exact(WORD_BYTES)
        .zip(last_slice.chunks_exact(WORD_BYTES))
    {
        let wf = load_u64(fc);
        let wl = load_u64(lc);
        let xf = wf ^ first_splat;
        let xl = wl ^ last_splat;
        let mut m = !((xf & LOW_SEVEN).wrapping_add(LOW_SEVEN) | xf)
            & !((xl & LOW_SEVEN).wrapping_add(LOW_SEVEN) | xl)
            & HIGH_BITS;
        while m != 0 {
            let lane = (m.trailing_zeros() >> 3) as usize;
            let i = offset + lane;
            if n == 2 {
                return Some(i);
            }
            let matched = match n {
                3 => hay[i + 1] == needle[1],
                4 => hay[i + 1] == needle[1] && hay[i + 2] == needle[2],
                _ => &hay[i + 1..i + n - 1] == mid,
            };
            if matched {
                return Some(i);
            }
            m &= m - 1;
        }
        offset += WORD_BYTES;
    }
    while offset <= max_start {
        let matched = match n {
            2 => hay[offset] == first && hay[offset + 1] == last,
            3 => hay[offset] == first && hay[offset + 2] == last && hay[offset + 1] == needle[1],
            4 => {
                hay[offset] == first
                    && hay[offset + 3] == last
                    && hay[offset + 1] == needle[1]
                    && hay[offset + 2] == needle[2]
            }
            _ => {
                hay[offset] == first
                    && hay[offset + n - 1] == last
                    && &hay[offset + 1..offset + n - 1] == mid
            }
        };
        if matched {
            return Some(offset);
        }
        offset += 1;
    }
    None
}
pub fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    match needle {
        [] => Some(0),
        [byte] => find_byte(haystack, *byte),
        _ => super::string::search::find_bytes_rare(haystack, needle),
    }
}
/// Finds `needle` in short haystacks via SWAR without rare-byte ranking or `SmallVec`.
/// Longer haystacks delegate to `find_bytes` so SIMD `memchr`/`memmem` still wins there.
#[inline]
pub(crate) fn find_bytes_short(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if haystack.len() <= 256 {
        return find_bytes_swar(haystack, needle, 0);
    }
    find_bytes(haystack, needle)
}
pub fn rfind_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    match needle {
        [] => Some(haystack.len()),
        [byte] => rfind_byte(haystack, *byte),
        _ => memmem::rfind(haystack, needle),
    }
}
fn search_budget(len: usize) -> usize {
    len.saturating_mul(SEARCH_BUDGET_FACTOR)
        .saturating_add(SEARCH_BUDGET_SLACK)
}
fn find_units(hay: &[u16], needle: &[u16]) -> Option<usize> {
    find_units_with_limit(hay, needle, search_budget(hay.len()))
}
fn find_units_with_limit(hay: &[u16], needle: &[u16], limit: usize) -> Option<usize> {
    match needle {
        [] => return Some(0),
        [only] => return hay.iter().position(|&u| u == *only),
        _ => {}
    }
    let m = needle.len();
    if m > hay.len() {
        return None;
    }
    let mut compared = 0usize;
    let mut start = 0usize;
    while start <= hay.len() - m {
        compared += 1;
        if hay[start] == needle[0] {
            let mut matched = 1usize;
            while matched < m {
                compared += 1;
                if hay[start + matched] != needle[matched] {
                    break;
                }
                matched += 1;
            }
            if matched == m {
                return Some(start);
            }
        }
        if compared > limit {
            return find_units_kmp(hay, needle, start);
        }
        start += 1;
    }
    None
}
fn find_units_naive_from(hay: &[u16], needle: &[u16], start: usize) -> Option<usize> {
    let last = hay.len().checked_sub(needle.len())?;
    (start..=last).find(|&i| hay[i..i + needle.len()] == *needle)
}
/// The longest-proper-prefix table for a needle of length `m` whose unit `i` is `at(i)`.
fn kmp_lps(m: usize, at: impl Fn(usize) -> u16) -> Option<Vec<u32>> {
    let mut lps = Vec::new();
    lps.try_reserve_exact(m).ok()?;
    lps.push(0u32);
    let mut length = 0usize;
    for idx in 1..m {
        let unit = at(idx);
        while length > 0 && unit != at(length) {
            length = lps[length - 1] as usize;
        }
        if unit == at(length) {
            length += 1;
        }
        lps.push(length as u32);
    }
    Some(lps)
}
/// Scans `units` for the needle the table `lps` belongs to, returning the stream position
/// of the match start.
fn kmp_scan(
    m: usize,
    lps: &[u32],
    at: impl Fn(usize) -> u16,
    units: impl Iterator<Item = u16>,
) -> Option<usize> {
    let mut matched = 0usize;
    for (index, unit) in units.enumerate() {
        while matched > 0 && at(matched) != unit {
            matched = lps[matched - 1] as usize;
        }
        if at(matched) == unit {
            matched += 1;
            if matched == m {
                return Some(index + 1 - m);
            }
        }
    }
    None
}
fn find_units_kmp(hay: &[u16], needle: &[u16], start: usize) -> Option<usize> {
    let m = needle.len();
    if m == 0 {
        return Some(0);
    }
    if m > hay.len() {
        return None;
    }
    if m > u32::MAX as usize {
        return find_units_naive_from(hay, needle, start);
    }
    let Some(lps) = kmp_lps(m, |i| needle[i]) else {
        return find_units_naive_from(hay, needle, start);
    };
    let units = hay.iter().copied().skip(start);
    kmp_scan(m, &lps, |i| needle[i], units).map(|rel| start + rel)
}
fn rfind_units(hay: &[u16], needle: &[u16]) -> Option<usize> {
    rfind_units_with_limit(hay, needle, search_budget(hay.len()))
}
fn rfind_units_with_limit(hay: &[u16], needle: &[u16], limit: usize) -> Option<usize> {
    match needle {
        [] => return Some(hay.len()),
        [only] => return hay.iter().rposition(|&u| u == *only),
        _ => {}
    }
    let m = needle.len();
    if m > hay.len() {
        return None;
    }
    let mut compared = 0usize;
    let mut start = hay.len() - m;
    loop {
        let mut matched = true;
        for k in (0..m).rev() {
            compared += 1;
            if hay[start + k] != needle[k] {
                matched = false;
                break;
            }
        }
        if matched {
            return Some(start);
        }
        if compared > limit {
            return rfind_units_kmp(hay, needle, start);
        }
        if start == 0 {
            return None;
        }
        start -= 1;
    }
}
fn rfind_units_naive_from(hay: &[u16], needle: &[u16], start: usize) -> Option<usize> {
    let last = hay.len().checked_sub(needle.len())?;
    (0..=start.min(last))
        .rev()
        .find(|&i| hay[i..i + needle.len()] == *needle)
}
fn rfind_units_kmp(hay: &[u16], needle: &[u16], start: usize) -> Option<usize> {
    let m = needle.len();
    if m == 0 {
        return Some(hay.len());
    }
    if m > hay.len() {
        return None;
    }
    if m > u32::MAX as usize {
        return rfind_units_naive_from(hay, needle, start);
    }
    let rev = |k: usize| needle[m - 1 - k];
    let Some(lps) = kmp_lps(m, rev) else {
        return rfind_units_naive_from(hay, needle, start);
    };
    let end = start + m;
    let units = hay[..end].iter().rev().copied();
    kmp_scan(m, &lps, rev, units).map(|rel| end - m - rel)
}
fn equals_text_at(hay: Text<'_>, pat: Text<'_>, start: usize) -> bool {
    match (hay, pat) {
        (Text::Latin1(hay), Text::Latin1(pat)) => hay[start..start + pat.len()] == *pat,
        (Text::Wide(wide), Text::Latin1(pat)) => wide.eq_latin1(start, pat),
        (Text::Wide(wide), Text::Utf16(pat)) => wide.eq_utf16(start, pat),
        (hay, pat) => {
            let (hay, pat) = (hay.units(), pat.units());
            hay[start..start + pat.len()] == pat[..]
        }
    }
}
fn equals_at(heap: &mut Heap, hay: StringId, needle: StringId, start: usize) -> bool {
    if let (Some(hay), Some(pat)) = (heap.strings.text(hay), heap.strings.text(needle)) {
        return equals_text_at(hay, pat, start);
    }
    let needle_len = heap.strings.len(needle);
    let begin = start as u32;
    let mut left = crate::string::ChunkCursor::new(
        &heap.strings,
        hay,
        begin,
        begin.saturating_add(needle_len),
    );
    let mut right = crate::string::ChunkCursor::new(&heap.strings, needle, 0, needle_len);
    left.eq_units(&mut right)
}
fn search_pair(
    heap: &mut Heap,
    hay: StringId,
    needle: StringId,
    on_bytes: impl FnOnce(&[u8], &[u8]) -> Option<usize>,
    on_wide: impl FnOnce(WideSlice<'_>, &[u8]) -> Option<Option<usize>>,
    on_units: impl FnOnce(&[u16], &[u16]) -> Option<usize>,
) -> Option<usize> {
    match heap.strings.read_pair(hay, needle) {
        (Text::Latin1(a), Text::Latin1(b)) => on_bytes(a, b),
        (Text::Latin1(_), Text::Utf16(b)) if b.iter().any(|&unit| unit > 0xFF) => None,
        (Text::Wide(wide), Text::Latin1(pat)) => match on_wide(wide, pat) {
            Some(found) => found,
            None => on_units(&Text::Wide(wide).units(), &Text::Latin1(pat).units()),
        },
        (a, b) => on_units(&a.units(), &b.units()),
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
        if !ignorable.contains(ch) {
            return cased.contains(ch);
        }
        at = next;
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
fn ascii_case_map(bytes: &[u8], to_upper: bool, limit: usize) -> JsResult<Vec<u8>> {
    let mut out = Vec::new();
    reserve_string_exact(&mut out, bytes.len(), limit)?;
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
    Ok(out)
}
fn push_chars(out: &mut Vec<u16>, chars: impl Iterator<Item = char>, limit: usize) -> JsResult<()> {
    for ch in chars {
        let mut buf = [0u16; 2];
        let encoded = ch.encode_utf16(&mut buf);
        let end = out.len() + encoded.len();
        if end > out.capacity() {
            reserve_string_units(out, encoded.len(), limit)?;
        } else {
            check_string_limit(end, limit)?;
        }
        out.extend_from_slice(encoded);
    }
    Ok(())
}
fn unicode_case(units: &[u16], to_upper: bool, limit: usize) -> JsResult<Vec<u16>> {
    let mut out = Vec::new();
    reserve_string_units(&mut out, units.len().min(limit), limit)?;
    let mut index = 0usize;
    while index < units.len() {
        if let Ok(byte) = u8::try_from(units[index])
            && let Some(changes) = latin1_case_hit(byte, to_upper)
        {
            reserve_string_units(&mut out, 1, limit)?;
            out.push(units[index] ^ (u16::from(changes) << 5));
            index += 1;
            continue;
        }
        let (scalar, next) = dec(units, index);
        let Some(ch) = scalar else {
            reserve_string_units(&mut out, 1, limit)?;
            out.push(units[index]);
            index = next;
            continue;
        };
        if to_upper {
            push_chars(&mut out, ch.to_uppercase(), limit)?;
        } else if ch == 'Σ' && is_final_sigma(units, index) {
            reserve_string_units(&mut out, 1, limit)?;
            out.push(0x03C2);
        } else {
            push_chars(&mut out, ch.to_lowercase(), limit)?;
        }
        index = next;
    }
    Ok(out)
}
fn clamp_position(position: i64, len: usize) -> usize {
    (position.max(0) as u64).min(len as u64) as usize
}
fn clamped(heap: &Heap, hay: StringId, needle: StringId, pos: i64) -> (usize, usize, usize) {
    let len = heap.strings.len(hay) as usize;
    (
        len,
        clamp_position(pos, len),
        heap.strings.len(needle) as usize,
    )
}
fn relative_index(index: i64, len: usize) -> usize {
    if index >= 0 {
        return (index as u64).min(len as u64) as usize;
    }
    let shifted = (len as i64).saturating_add(index);
    if shifted <= 0 { 0 } else { shifted as usize }
}
pub fn index_of(heap: &mut Heap, hay: StringId, needle: StringId, pos: i64) -> Option<usize> {
    let (len, start, needle_len) = clamped(heap, hay, needle, pos);
    if needle_len == 0 {
        return Some(start);
    }
    if needle_len > len - start {
        return None;
    }
    search_pair(
        heap,
        hay,
        needle,
        |hay, pat| find_bytes_swar(hay, pat, start),
        |wide, pat| wide.find_latin1(start, pat),
        |hay, pat| find_units(&hay[start..], pat).map(|rel| start + rel),
    )
}
pub fn last_index_of(heap: &mut Heap, hay: StringId, needle: StringId, pos: i64) -> Option<usize> {
    let (len, limit, needle_len) = clamped(heap, hay, needle, pos);
    if needle_len == 0 {
        return Some(limit);
    }
    if needle_len > len {
        return None;
    }
    let prefix = len.min(limit.saturating_add(needle_len));
    search_pair(
        heap,
        hay,
        needle,
        |hay, pat| rfind_bytes(&hay[..prefix], pat),
        |wide, pat| wide.rfind_latin1(prefix, pat),
        |hay, pat| rfind_units(&hay[..prefix], pat),
    )
}
pub fn includes(heap: &mut Heap, hay: StringId, needle: StringId, pos: i64) -> bool {
    index_of(heap, hay, needle, pos).is_some()
}
pub fn starts_with(heap: &mut Heap, hay: StringId, needle: StringId, pos: i64) -> bool {
    let (len, start, needle_len) = clamped(heap, hay, needle, pos);
    needle_len <= len - start && equals_at(heap, hay, needle, start)
}
pub fn ends_with(heap: &mut Heap, hay: StringId, needle: StringId, end_pos: i64) -> bool {
    let (_, end, needle_len) = clamped(heap, hay, needle, end_pos);
    needle_len <= end && equals_at(heap, hay, needle, end - needle_len)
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
    let bounds = match heap.strings.read(id) {
        Text::Latin1(bytes) => trim_bounds(bytes, u16::from, trim_start, trim_end),
        Text::Utf16(units) => trim_bounds(units, |unit| unit, trim_start, trim_end),
        Text::Wide(wide) => wide.trim_bounds(trim_start, trim_end, is_whitespace),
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
/// Maps ASCII bytes into `dst` in one SWAR pass and reports whether any byte changed.
/// Keeping the scan and write together avoids a second pass over long flat strings.
fn case_ascii_swar_into(src: &[u8], dst: &mut [u8], to_upper: bool) -> bool {
    debug_assert_eq!(src.len(), dst.len());
    let (lo, hi) = if to_upper { (b'a', b'z') } else { (b'A', b'Z') };
    let lo_splat = u64::from(lo) * ONES;
    let hi_splat = u64::from(hi + 1) * ONES;
    let full = src.len() / WORD_BYTES * WORD_BYTES;
    let mut any = 0u64;
    for (chunk, out) in src[..full]
        .chunks_exact(WORD_BYTES)
        .zip(dst[..full].chunks_exact_mut(WORD_BYTES))
    {
        let word = load_u64(chunk);
        let mask = (word | HIGH_BITS).wrapping_sub(lo_splat)
            & !(word | HIGH_BITS).wrapping_sub(hi_splat)
            & HIGH_BITS;
        any |= mask;
        out.copy_from_slice(&(word ^ (mask >> 2)).to_le_bytes());
    }
    let mut changed = any != 0;
    for (src, dst) in src[full..].iter().zip(&mut dst[full..]) {
        let hit = (*src >= lo) & (*src <= hi);
        *dst = if hit { *src ^ 0x20 } else { *src };
        changed |= hit;
    }
    changed
}

/// Maps short ASCII text into a stack buffer in one pass without heap allocation.
/// Returns `None` for non-ASCII or long text, and `Some(None)` when nothing changes.
#[inline]
pub(crate) fn case_ascii_short(
    bytes: &[u8],
    to_upper: bool,
) -> Option<Option<([u8; SHORT_ASCII], u8)>> {
    if bytes.len() > SHORT_ASCII {
        return None;
    }
    let mut out = [0u8; SHORT_ASCII];
    let mut changed = false;
    let (lo, hi) = if to_upper { (b'a', b'z') } else { (b'A', b'Z') };
    for (dst, &byte) in out.iter_mut().zip(bytes) {
        if byte >= 0x80 {
            return None;
        }
        let hit = (lo..=hi).contains(&byte);
        *dst = if hit { byte ^ 0x20 } else { byte };
        changed |= hit;
    }
    Some(changed.then_some((out, bytes.len() as u8)))
}

/// Maps flat ASCII strings up to 256 bytes in one SWAR pass without leaving the shortcut.
/// Longer, non-ASCII, over-limit, or fuel-exhausted calls return `Value::EMPTY` for the slow path.
#[inline(never)]
pub(crate) fn case_flat_ascii_shortcut(
    vm: &mut crate::vm::Vm,
    id: StringId,
    to_upper: bool,
) -> crate::value::Value {
    let mut buf = [0u8; 64];
    let len = {
        let Some(slice) = vm.heap.strings.fast_ascii_bytes(id) else {
            return crate::value::Value::EMPTY;
        };
        let bytes = slice.as_bytes();
        let len = bytes.len();
        if len > 256 || len > vm.heap.strings.max_string_units() as usize {
            return crate::value::Value::EMPTY;
        }
        if len <= buf.len() && !case_ascii_swar_into(bytes, &mut buf[..len], to_upper) {
            return if vm.try_charge_work(len as u32) {
                crate::value::Value::from_string(id)
            } else {
                crate::value::Value::EMPTY
            };
        }
        len
    };
    if len > buf.len() {
        return case_flat_ascii_medium(vm, id, to_upper);
    }
    if !vm.try_charge_work(len as u32) {
        return crate::value::Value::EMPTY;
    }
    if len <= SHORT_ASCII {
        let mut short = [0u8; SHORT_ASCII];
        short[..len].copy_from_slice(&buf[..len]);
        return crate::value::Value::from_string(
            vm.heap.strings.alloc_short_ascii(short, len as u8),
        );
    }
    let out = vm
        .heap
        .strings
        .alloc_latin1_inline(alloc::boxed::Box::from(&buf[..len]), true);
    crate::value::Value::from_string(out)
}

#[inline(never)]
fn case_flat_ascii_medium(
    vm: &mut crate::vm::Vm,
    id: StringId,
    to_upper: bool,
) -> crate::value::Value {
    let mut buf = [0u8; 256];
    let len = {
        let Some(slice) = vm.heap.strings.fast_ascii_bytes(id) else {
            return crate::value::Value::EMPTY;
        };
        let bytes = slice.as_bytes();
        let len = bytes.len();
        if len > buf.len() || len > vm.heap.strings.max_string_units() as usize {
            return crate::value::Value::EMPTY;
        }
        if !case_ascii_swar_into(bytes, &mut buf[..len], to_upper) {
            return if vm.try_charge_work(len as u32) {
                crate::value::Value::from_string(id)
            } else {
                crate::value::Value::EMPTY
            };
        }
        len
    };
    if !vm.try_charge_work(len as u32) {
        return crate::value::Value::EMPTY;
    }
    let out = vm
        .heap
        .strings
        .alloc_latin1_inline(alloc::boxed::Box::from(&buf[..len]), true);
    crate::value::Value::from_string(out)
}

#[inline(always)]
fn is_caseless_bmp(u: u16) -> bool {
    u.wrapping_sub(0x2000) < 0xD0
        || u.wrapping_sub(0x3000) < 0x7000
        || u.wrapping_sub(0xAC00) < 0x2BB0
}

/// Maps flat Latin-1 and caseless-BMP UTF-16 strings without falling back to `unicode_case`.
/// Expands, cased non-Latin-1 code points, ropes, and long strings return `Value::EMPTY`.
#[inline(never)]
pub(crate) fn case_flat_non_ascii_shortcut(
    vm: &mut crate::vm::Vm,
    id: StringId,
    to_upper: bool,
) -> crate::value::Value {
    let max_units = vm.heap.strings.max_string_units() as usize;
    match vm.heap.strings.get(id) {
        Some(crate::string::JsStringData::Latin1 { bytes, .. }) => {
            let len = bytes.len();
            if len > 256 || len > max_units {
                return crate::value::Value::EMPTY;
            }
            if len > 64 {
                return case_flat_latin1_medium(vm, id, to_upper);
            }
            let mut buf = [0u8; 64];
            let mut changed = false;
            for (dst, &b) in buf[..len].iter_mut().zip(bytes.iter()) {
                let Some(hit) = latin1_case_hit(b, to_upper) else {
                    return crate::value::Value::EMPTY;
                };
                *dst = b ^ (u8::from(hit) << 5);
                changed |= hit;
            }
            if !vm.try_charge_work(len as u32) {
                return crate::value::Value::EMPTY;
            }
            if !changed {
                return crate::value::Value::from_string(id);
            }
            let out = vm
                .heap
                .strings
                .alloc_latin1_inline(alloc::boxed::Box::from(&buf[..len]), false);
            crate::value::Value::from_string(out)
        }
        Some(crate::string::JsStringData::Utf16 { units, .. }) => {
            let len = units.len();
            if len > 128 || len > max_units {
                return crate::value::Value::EMPTY;
            }
            if len > 64 {
                return case_flat_utf16_medium(vm, id, to_upper);
            }
            let mut buf = [0u16; 64];
            let mut changed = false;
            let mut has_wide = false;
            for (dst, &u) in buf[..len].iter_mut().zip(units.iter()) {
                if u <= 0xFF {
                    let Some(hit) = latin1_case_hit(u as u8, to_upper) else {
                        return crate::value::Value::EMPTY;
                    };
                    *dst = u ^ (u16::from(hit) << 5);
                    changed |= hit;
                } else if is_caseless_bmp(u) {
                    *dst = u;
                    has_wide = true;
                } else {
                    return crate::value::Value::EMPTY;
                }
            }
            if !vm.try_charge_work(len as u32) {
                return crate::value::Value::EMPTY;
            }
            if !changed {
                return crate::value::Value::from_string(id);
            }
            if !has_wide {
                return crate::value::Value::EMPTY;
            }
            let out = vm
                .heap
                .strings
                .alloc_utf16_inline(alloc::boxed::Box::from(&buf[..len]));
            crate::value::Value::from_string(out)
        }
        _ => crate::value::Value::EMPTY,
    }
}

#[inline(never)]
fn case_flat_latin1_medium(
    vm: &mut crate::vm::Vm,
    id: StringId,
    to_upper: bool,
) -> crate::value::Value {
    let mut buf = [0u8; 256];
    let (len, changed) = {
        let Some(crate::string::JsStringData::Latin1 { bytes, .. }) = vm.heap.strings.get(id)
        else {
            return crate::value::Value::EMPTY;
        };
        let len = bytes.len();
        if len > buf.len() || len > vm.heap.strings.max_string_units() as usize {
            return crate::value::Value::EMPTY;
        }
        let mut changed = false;
        for (dst, &b) in buf[..len].iter_mut().zip(bytes.iter()) {
            let Some(hit) = latin1_case_hit(b, to_upper) else {
                return crate::value::Value::EMPTY;
            };
            *dst = b ^ (u8::from(hit) << 5);
            changed |= hit;
        }
        (len, changed)
    };
    if !vm.try_charge_work(len as u32) {
        return crate::value::Value::EMPTY;
    }
    if !changed {
        return crate::value::Value::from_string(id);
    }
    let out = vm
        .heap
        .strings
        .alloc_latin1_inline(alloc::boxed::Box::from(&buf[..len]), false);
    crate::value::Value::from_string(out)
}

#[inline(never)]
fn case_flat_utf16_medium(
    vm: &mut crate::vm::Vm,
    id: StringId,
    to_upper: bool,
) -> crate::value::Value {
    let mut buf = [0u16; 128];
    let (len, changed, has_wide) = {
        let Some(crate::string::JsStringData::Utf16 { units, .. }) = vm.heap.strings.get(id) else {
            return crate::value::Value::EMPTY;
        };
        let len = units.len();
        if len > buf.len() || len > vm.heap.strings.max_string_units() as usize {
            return crate::value::Value::EMPTY;
        }
        let mut changed = false;
        let mut has_wide = false;
        for (dst, &u) in buf[..len].iter_mut().zip(units.iter()) {
            if u <= 0xFF {
                let Some(hit) = latin1_case_hit(u as u8, to_upper) else {
                    return crate::value::Value::EMPTY;
                };
                *dst = u ^ (u16::from(hit) << 5);
                changed |= hit;
            } else if is_caseless_bmp(u) {
                *dst = u;
                has_wide = true;
            } else {
                return crate::value::Value::EMPTY;
            }
        }
        (len, changed, has_wide)
    };
    if !vm.try_charge_work(len as u32) {
        return crate::value::Value::EMPTY;
    }
    if !changed {
        return crate::value::Value::from_string(id);
    }
    if !has_wide {
        return crate::value::Value::EMPTY;
    }
    let out = vm
        .heap
        .strings
        .alloc_utf16_inline(alloc::boxed::Box::from(&buf[..len]));
    crate::value::Value::from_string(out)
}

/// Whether one Latin-1 byte changes case, or `None` when its mapping leaves Latin-1.
#[inline]
fn latin1_case_hit(byte: u8, to_upper: bool) -> Option<bool> {
    if !to_upper {
        let hit = (0x41..=0x5A).contains(&byte) || ((0xC0..=0xDE).contains(&byte) && byte != 0xD7);
        return Some(hit);
    }
    if matches!(byte, 0xB5 | 0xDF | 0xFF) {
        return None;
    }
    let hit = (0x61..=0x7A).contains(&byte) || ((0xE0..=0xFE).contains(&byte) && byte != 0xF7);
    Some(hit)
}

/// Whether any byte of Latin-1 text changes case, or `None` for the Unicode tables.
fn latin1_case_scan(bytes: &[u8], to_upper: bool) -> Option<bool> {
    let mut changed = false;
    for &byte in bytes {
        changed |= latin1_case_hit(byte, to_upper)?;
    }
    Some(changed)
}

/// Maps Latin-1 text whose case mapping stays inside Latin-1, without widening it.
fn latin1_case_map(bytes: &[u8], to_upper: bool, limit: usize) -> JsResult<Vec<u8>> {
    let mut out = Vec::new();
    reserve_string_exact(&mut out, bytes.len(), limit)?;
    for &byte in bytes {
        let changes = latin1_case_hit(byte, to_upper).unwrap_or(false);
        out.push(byte ^ (u8::from(changes) << 5));
    }
    Ok(out)
}

/// Whether every chunk of `id` is ASCII text that the case mapping leaves alone.
fn ascii_case_unchanged(heap: &Heap, id: StringId, to_upper: bool) -> bool {
    let chunks = heap.strings.for_each_chunk(id, true, |text| match text {
        Text::Latin1(bytes) if ascii_case_scan(bytes, to_upper) == Some(false) => {
            ControlFlow::Continue(())
        }
        Text::Utf16(_) | Text::Wide(_) | Text::Latin1(_) => ControlFlow::Break(()),
    });
    chunks.is_continue()
}

fn case_with_limit(
    heap: &mut Heap,
    id: StringId,
    to_upper: bool,
    limit: usize,
) -> JsResult<StringId> {
    if heap.strings.text(id).is_none()
        && heap.strings.is_ascii(id)
        && ascii_case_unchanged(heap, id, to_upper)
    {
        check_string_limit(heap.strings.len(id) as usize, limit)?;
        return Ok(id);
    }
    let text = heap.strings.try_read(id)?;
    if let Text::Latin1(bytes) = text {
        if let Some(mapped) = case_ascii_short(bytes, to_upper) {
            return Ok(match mapped {
                None => id,
                Some((buf, len)) => heap.strings.alloc_short_ascii(buf, len),
            });
        }
        if let Some(changed) = ascii_case_scan(bytes, to_upper) {
            if !changed {
                check_string_limit(bytes.len(), limit)?;
                return Ok(id);
            }
            let mapped = ascii_case_map(bytes, to_upper, limit)?;
            return Ok(heap.strings.adopt_ascii(mapped));
        }
        if let Some(changed) = latin1_case_scan(bytes, to_upper) {
            if !changed {
                check_string_limit(bytes.len(), limit)?;
                return Ok(id);
            }
            let mapped = latin1_case_map(bytes, to_upper, limit)?;
            return Ok(heap.strings.adopt_latin1(mapped));
        }
    }
    let units = text.units();
    let mapped = unicode_case(&units, to_upper, limit)?;
    if mapped == *units {
        return Ok(id);
    }
    heap.strings.try_adopt_utf16(mapped)
}
pub fn to_lower_case(heap: &mut Heap, id: StringId) -> JsResult<StringId> {
    case_with_limit(heap, id, false, MAX_STRING_UNITS as usize)
}
pub fn to_upper_case(heap: &mut Heap, id: StringId) -> JsResult<StringId> {
    case_with_limit(heap, id, true, MAX_STRING_UNITS as usize)
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NormalizationForm {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}
#[cfg(feature = "local-unicode-normalize")]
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
#[cfg(feature = "local-unicode-normalize")]
fn normalize_units(units: &[u16], form: NormalizationForm, limit: usize) -> JsResult<Vec<u16>> {
    let mut out = Vec::new();
    reserve_string_units(&mut out, units.len().min(limit), limit)?;
    let mut segment_start = 0usize;
    let mut index = 0usize;
    while index < units.len() {
        let (next, lone) = scalar_span(units, index);
        if lone {
            if index > segment_start {
                let segment = normalize_segment(&units[segment_start..index], form);
                reserve_string_units(&mut out, segment.len(), limit)?;
                out.extend_from_slice(segment.as_ref());
            }
            reserve_string_units(&mut out, 1, limit)?;
            out.push(units[index]);
            segment_start = next;
        }
        index = next;
    }
    if segment_start < units.len() {
        let segment = normalize_segment(&units[segment_start..], form);
        reserve_string_units(&mut out, segment.len(), limit)?;
        out.extend_from_slice(segment.as_ref());
    }
    Ok(out)
}
#[cfg(feature = "local-unicode-normalize")]
fn normalize_with_limit(
    heap: &mut Heap,
    id: StringId,
    form: NormalizationForm,
    limit: usize,
) -> JsResult<StringId> {
    if heap.strings.is_ascii(id) {
        check_string_limit(heap.strings.len(id) as usize, limit)?;
        return Ok(id);
    }
    let text = heap.strings.try_read(id)?;
    if matches!(text, Text::Latin1(bytes) if bytes.is_ascii()) {
        check_string_limit(text.len(), limit)?;
        return Ok(id);
    }
    let units = text.units();
    let normalized = normalize_units(&units, form, limit)?;
    if normalized[..] == units[..] {
        return Ok(id);
    }
    Ok(heap.strings.intern_utf16(&normalized))
}
#[cfg(feature = "local-unicode-normalize")]
pub fn normalize(heap: &mut Heap, id: StringId, form: NormalizationForm) -> JsResult<StringId> {
    normalize_with_limit(heap, id, form, MAX_STRING_UNITS as usize)
}
/// Checks UTF-16 well-formedness by streaming leaf chunks without allocating a flat copy.
pub fn is_well_formed(heap: &Heap, id: StringId) -> bool {
    if !heap.strings.is_utf16(id) {
        return true;
    }
    let mut pending_lead = false;
    let check_units = |pending: &mut bool, units: &mut dyn Iterator<Item = u16>| -> bool {
        for unit in units {
            if *pending {
                if !is_trail(unit) {
                    return false;
                }
                *pending = false;
            } else if is_lead(unit) {
                *pending = true;
            } else if is_trail(unit) {
                return false;
            }
        }
        true
    };
    let len = heap.strings.len(id);
    for chunk in heap.strings.chunk_iter(id, 0, len) {
        match chunk {
            Text::Latin1(bytes) if pending_lead && !bytes.is_empty() => return false,
            Text::Latin1(_) => {}
            Text::Utf16(units) if !check_units(&mut pending_lead, &mut units.iter().copied()) => {
                return false;
            }
            Text::Wide(wide) if !check_units(&mut pending_lead, &mut wide.iter()) => {
                return false;
            }
            Text::Utf16(_) | Text::Wide(_) => {}
        }
    }
    !pending_lead
}
pub fn to_well_formed(heap: &mut Heap, id: StringId) -> StringId {
    if !heap.strings.is_utf16(id) || is_well_formed(heap, id) {
        return id;
    }
    let units = heap.strings.code_units(id);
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
    Err(invalid_string_length())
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
/// Writes `text` and repeats of `fill` into `buf`, which is `text.len() + need` bytes long.
fn place_padded_bytes(buf: &mut [u8], text: &[u8], fill: &[u8], at_start: bool) {
    let need = buf.len().saturating_sub(text.len());
    let (fill_at, text_at) = if at_start { (0, need) } else { (text.len(), 0) };
    for (slot, &byte) in buf.iter_mut().skip(text_at).zip(text) {
        *slot = byte;
    }
    let fill_slots = buf.iter_mut().skip(fill_at).take(need);
    for (slot, &byte) in fill_slots.zip(fill.iter().cycle()) {
        *slot = byte;
    }
}
/// A buffer of `text.len() + need` items holding `text` padded with repeats of `fill`.
fn padded<T: Copy>(text: &[T], fill: &[T], need: usize, at_start: bool) -> JsResult<Vec<T>> {
    let mut out = Vec::new();
    if out.try_reserve_exact(text.len() + need).is_err() {
        return invalid_length();
    }
    if !at_start {
        out.extend_from_slice(text);
    }
    extend_pattern(&mut out, fill, need);
    if at_start {
        out.extend_from_slice(text);
    }
    Ok(out)
}
/// Pads `id` with repeats of `pad` to `target` units, at the start or the end.
pub(crate) fn pad_to(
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
    if heap.strings.len(pad) == 0 {
        return Ok(id);
    }
    if target as u64 > u64::from(heap.strings.max_string_units()) {
        return invalid_length();
    }
    let target = target as usize;
    let need = target - len;
    let (text, fill) = heap.strings.read_pair(id, pad);
    if let (Text::Latin1(text), Text::Latin1(fill)) = (text, fill) {
        if target <= SHORT_ASCII {
            let mut buf = [0u8; SHORT_ASCII];
            place_padded_bytes(&mut buf[..target], text, fill, at_start);
            return Ok(heap.strings.intern_latin1(&buf[..target]));
        }
        let out = padded(text, fill, need, at_start)?;
        return Ok(heap.strings.adopt_latin1(out));
    }
    let out = padded(&text.units(), &fill.units(), need, at_start)?;
    Ok(heap.strings.intern_utf16(&out))
}
pub fn pad_start(heap: &mut Heap, id: StringId, target: i64, pad: StringId) -> JsResult<StringId> {
    pad_to(heap, id, target, pad, true)
}
pub fn pad_end(heap: &mut Heap, id: StringId, target: i64, pad: StringId) -> JsResult<StringId> {
    pad_to(heap, id, target, pad, false)
}
pub fn repeat(heap: &mut Heap, id: StringId, count: i64) -> JsResult<StringId> {
    if count < 0 {
        return Err(JsError::new(ErrorKind::RangeError, "Invalid count value"));
    }
    let len = heap.strings.len(id) as usize;
    if count == 0 || len == 0 {
        return Ok(StringId::EMPTY);
    }
    let limit = u64::from(heap.strings.max_string_units());
    let total = (len as u64)
        .checked_mul(count as u64)
        .filter(|&value| value <= limit);
    let Some(total) = total else {
        return invalid_length();
    };
    pad_to(heap, id, total as i64, id, false)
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
    let start = clamp_position(start, len);
    let end = end.map_or(len, |value| clamp_position(value, len));
    slice_units(heap, id, start.min(end), start.max(end))
}
pub fn substr(heap: &mut Heap, id: StringId, start: i64, length: Option<i64>) -> StringId {
    let len = heap.strings.len(id) as usize;
    let start = relative_index(start, len);
    let remaining = (len - start) as i64;
    let take = length.unwrap_or(i64::MAX).clamp(0, remaining) as usize;
    slice_units(heap, id, start, start + take)
}
#[cfg(test)]
#[path = "string_ops_tests.rs"]
mod tests;
