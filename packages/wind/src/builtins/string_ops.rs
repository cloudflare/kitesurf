// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 string kernels with SWAR/SIMD byte search and Latin-1 preservation.

#[cfg(not(any(feature = "local-unicode-normalize", feature = "host-delegation")))]
compile_error!("String normalization needs local-unicode-normalize or host-delegation");

#[cfg(feature = "local-unicode-normalize")]
use std::borrow::Cow;
#[cfg(feature = "local-unicode-normalize")]
use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use icu_properties::props::{CaseIgnorable, Cased};
use icu_properties::CodePointSetData;
use memchr::memmem;
use smallvec::SmallVec;
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::string::{
    SHORT_ASCII, Text, check_string_limit, invalid_string_length, reserve_string_exact,
    reserve_string_units,
};
use crate::value::{StringId, Value};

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
pub fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    match needle {
        [] => Some(0),
        [byte] => find_byte(haystack, *byte),
        _ => super::string::search::find_bytes_rare(haystack, needle),
    }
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
    let mut lps = Vec::new();
    if lps.try_reserve_exact(m).is_err() {
        return find_units_naive_from(hay, needle, start);
    }
    lps.push(0u32);
    let mut length = 0usize;
    for idx in 1..m {
        while length > 0 && needle[idx] != needle[length] {
            length = lps[length - 1] as usize;
        }
        if needle[idx] == needle[length] {
            length += 1;
        }
        lps.push(length as u32);
    }
    let mut matched = 0usize;
    for (index, &unit) in hay.iter().enumerate().skip(start) {
        while matched > 0 && needle[matched] != unit {
            matched = lps[matched - 1] as usize;
        }
        if needle[matched] == unit {
            matched += 1;
            if matched == m {
                return Some(index + 1 - m);
            }
        }
    }
    None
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
    let mut lps = Vec::new();
    if lps.try_reserve_exact(m).is_err() {
        return rfind_units_naive_from(hay, needle, start);
    }
    lps.push(0u32);
    let mut length = 0usize;
    for idx in 1..m {
        let unit = rev(idx);
        while length > 0 && unit != rev(length) {
            length = lps[length - 1] as usize;
        }
        if unit == rev(length) {
            length += 1;
        }
        lps.push(length as u32);
    }
    let mut matched = 0usize;
    let mut index = start + m;
    while index > 0 {
        index -= 1;
        let unit = hay[index];
        while matched > 0 && rev(matched) != unit {
            matched = lps[matched - 1] as usize;
        }
        if rev(matched) == unit {
            matched += 1;
            if matched == m {
                return Some(index);
            }
        }
    }
    None
}
fn equals_at(heap: &mut Heap, hay: StringId, needle: StringId, start: usize) -> bool {
    match heap.strings.read_pair(hay, needle) {
        (Text::Latin1(hay), Text::Latin1(pat)) => hay[start..start + pat.len()] == *pat,
        (Text::Wide(wide), Text::Latin1(pat)) => wide.eq_latin1(start, pat),
        (Text::Wide(wide), Text::Utf16(pat)) => wide.eq_utf16(start, pat),
        (hay, pat) => {
            let (hay, pat) = (hay.units(), pat.units());
            hay[start..start + pat.len()] == pat[..]
        }
    }
}
fn search_pair(
    heap: &mut Heap,
    hay: StringId,
    needle: StringId,
    on_bytes: impl FnOnce(&[u8], &[u8]) -> Option<usize>,
    on_units: impl FnOnce(&[u16], &[u16]) -> Option<usize>,
) -> Option<usize> {
    match heap.strings.read_pair(hay, needle) {
        (Text::Latin1(a), Text::Latin1(b)) => on_bytes(a, b),
        (Text::Latin1(_), Text::Utf16(b)) if b.iter().any(|&unit| unit > 0xFF) => None,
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
/// Whether any character of UTF-16 text changes case. ASCII and Latin-1 decide without the
/// Unicode tables, so text that is already cased costs one pass and no allocation.
fn case_changed(units: &[u16], to_upper: bool) -> bool {
    let mut index = 0usize;
    while index < units.len() {
        let unit = units[index];
        if unit < 0x100 {
            if latin1_case_hit(unit as u8, to_upper) != Some(false) {
                return true;
            }
            index += 1;
            continue;
        }
        let (scalar, next) = dec(units, index);
        index = next;
        let Some(ch) = scalar else { continue };
        let mut mapped = if to_upper {
            ch.to_uppercase()
        } else {
            ch.to_lowercase()
        };
        if mapped.next() != Some(ch) || mapped.next().is_some() {
            return true;
        }
    }
    false
}
fn unicode_case(units: &[u16], to_upper: bool, limit: usize) -> JsResult<Vec<u16>> {
    let mut out = Vec::new();
    reserve_string_units(&mut out, units.len().min(limit), limit)?;
    let mut index = 0usize;
    while index < units.len() {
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
    if let (Text::Wide(wide), Text::Latin1(pat)) = heap.strings.read_pair(hay, needle)
        && let Some(found) = wide.find_latin1(start, pat)
    {
        return found;
    }
    search_pair(
        heap,
        hay,
        needle,
        |hay, pat| find_bytes(&hay[start..], pat).map(|rel| start + rel),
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
    if let (Text::Wide(wide), Text::Latin1(pat)) = heap.strings.read_pair(hay, needle)
        && let Some(found) = wide.rfind_latin1(prefix, pat)
    {
        return found;
    }
    search_pair(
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
    let (len, start, needle_len) = clamped(heap, hay, needle, pos);
    if needle_len == 0 {
        return true;
    }
    if needle_len > len - start {
        return false;
    }
    equals_at(heap, hay, needle, start)
}
pub fn ends_with(heap: &mut Heap, hay: StringId, needle: StringId, end_pos: i64) -> bool {
    let (_, end, needle_len) = clamped(heap, hay, needle, end_pos);
    if needle_len == 0 {
        return true;
    }
    if needle_len > end {
        return false;
    }
    equals_at(heap, hay, needle, end - needle_len)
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
    let delta = if to_upper { -0x20i16 } else { 0x20i16 };
    for &byte in bytes {
        let hit = latin1_case_hit(byte, to_upper).unwrap_or(false);
        out.push(if hit { (i16::from(byte) + delta) as u8 } else { byte });
    }
    Ok(out)
}

fn case_with_limit(
    heap: &mut Heap,
    id: StringId,
    to_upper: bool,
    limit: usize,
) -> JsResult<StringId> {
    let text = heap.strings.read(id);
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
    let mapped = {
        let units = text.units();
        if case_changed(&units, to_upper) {
            unicode_case(&units, to_upper, limit)?
        } else {
            check_string_limit(units.len(), limit)?;
            return Ok(id);
        }
    };
    Ok(heap.strings.intern_utf16(&mapped))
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
    let text = heap.strings.read(id);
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
    let (fill_at, text_at) = if at_start {
        (0, need)
    } else {
        (text.len(), 0)
    };
    for (slot, &byte) in buf.iter_mut().skip(text_at).zip(text) {
        *slot = byte;
    }
    let fill_slots = buf.iter_mut().skip(fill_at).take(need);
    for (slot, &byte) in fill_slots.zip(fill.iter().cycle()) {
        *slot = byte;
    }
}
fn place_padded<T: Copy>(out: &mut Vec<T>, text: &[T], fill: &[T], need: usize, at_start: bool) {
    if !at_start {
        out.extend_from_slice(text);
    }
    extend_pattern(out, fill, need);
    if at_start {
        out.extend_from_slice(text);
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
    let (text, fill) = heap.strings.read_pair(id, pad);
    if let (Text::Latin1(text), Text::Latin1(fill)) = (text, fill) {
        if target <= SHORT_ASCII {
            let mut buf = [0u8; SHORT_ASCII];
            place_padded_bytes(&mut buf[..target], text, fill, at_start);
            return Ok(heap.strings.intern_latin1(&buf[..target]));
        }
        let mut out = Vec::new();
        if out.try_reserve_exact(target).is_err() {
            return invalid_length();
        }
        place_padded(&mut out, text, fill, need, at_start);
        return Ok(heap.strings.adopt_latin1(out));
    }
    let mut out = Vec::new();
    if out.try_reserve_exact(target).is_err() {
        return invalid_length();
    }
    place_padded(&mut out, &text.units(), &fill.units(), need, at_start);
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
fn scan<T>(hay: &[T], needle: &[T], limit: usize, find: Find<T>) -> Starts {
    let mut starts = Starts::new();
    let mut from = 0;
    while starts.len() < limit {
        let Some(at) = find(&hay[from..], needle) else {
            break;
        };
        starts.push((from + at) as u32);
        from += at + needle.len();
    }
    starts
}
/// Finds `needle` from left to right, without overlaps and at most `limit` times.
/// An empty needle is found before every unit and at the end, without building a list.
pub(crate) fn match_starts(
    heap: &mut Heap,
    hay: StringId,
    needle: StringId,
    limit: usize,
) -> MatchStarts {
    let hay_len = heap.strings.len(hay);
    let needle_len = heap.strings.len(needle);
    if needle_len == 0 {
        return MatchStarts::positions(hay_len, limit);
    }
    if needle_len > hay_len {
        return MatchStarts::none();
    }
    match heap.strings.read_pair(hay, needle) {
        (Text::Latin1(hay), Text::Latin1(pat)) => match pat.len() {
            1 => MatchStarts::from_starts(scan(hay, pat, limit, find_bytes)),
            _ => MatchStarts::from_starts(super::string::search::find_bytes_rare_starts(
                hay, pat, limit,
            )),
        },
        (Text::Latin1(_), Text::Utf16(pat)) if pat.iter().any(|&unit| unit > 0xFF) => {
            MatchStarts::none()
        }
        (hay, pat) => MatchStarts::from_starts(scan(&hay.units(), &pat.units(), limit, find_units)),
    }
}
fn piece(heap: &mut Heap, id: StringId, start: u32, len: u32) -> Value {
    Value::from_string(heap.strings.slice(id, start, len))
}
pub fn split_str(heap: &mut Heap, id: StringId, sep: Option<StringId>, limit: usize) -> Vec<Value> {
    if limit == 0 {
        return Vec::new();
    }
    let Some(separator) = sep else {
        return vec![Value::from_string(id)];
    };
    let (len, step) = (heap.strings.len(id), heap.strings.len(separator));
    if step == 0 {
        let pieces = (len as usize).min(limit) as u32;
        return (0..pieces).map(|at| piece(heap, id, at, 1)).collect();
    }
    let starts = match_starts(heap, id, separator, limit);
    let mut parts = Vec::with_capacity(limit.min(starts.len() + 1));
    let mut from = 0;
    for start in starts {
        parts.push(piece(heap, id, from, start - from));
        from = start + step;
    }
    if parts.len() < limit {
        parts.push(piece(heap, id, from, len - from));
    }
    parts
}

fn count_byte(hay: &[u8], needle: u8, max: usize) -> usize {
    if hay.len() < SIMD_THRESHOLD {
        let mut count = 0;
        for &byte in hay {
            count += usize::from(byte == needle);
        }
        return count.min(max);
    }
    let mut count = 0;
    let mut from = 0;
    while count < max {
        let Some(at) = find_byte(&hay[from..], needle) else {
            break;
        };
        count += 1;
        from += at + 1;
    }
    count
}

#[inline]
fn find_byte_fast(hay: &[u8], needle: u8) -> usize {
    if hay.len() < SIMD_THRESHOLD {
        for (index, &byte) in hay.iter().enumerate() {
            if byte == needle {
                return index;
            }
        }
        return hay.len();
    }
    find_byte(hay, needle).unwrap_or(hay.len())
}

#[inline]
fn push_flat_piece(
    parts: &mut Vec<Value>,
    pending: &mut SmallVec<[(usize, u32, u32); 16]>,
    hay: &[u8],
    start: usize,
    end: usize,
) {
    let len = end - start;
    if len == 0 {
        parts.push(Value::from_string(StringId::EMPTY));
    } else if len == 1 && hay[start] < 128 {
        parts.push(Value::from_string(StringId(u32::from(hay[start]) + 1)));
    } else {
        pending.push((parts.len(), start as u32, len as u32));
        parts.push(Value::UNDEFINED);
    }
}

fn fill_split_pieces(
    heap: &mut Heap,
    id: StringId,
    ascii: bool,
    mut parts: Vec<Value>,
    pending: &[(usize, u32, u32)],
) -> Vec<Value> {
    if pending.is_empty() {
        return parts;
    }
    for &(slot, start, len) in pending {
        let piece = if ascii && (len as usize) <= SHORT_ASCII {
            let mut buf = [0u8; SHORT_ASCII];
            if let Some(Text::Latin1(hay)) = heap.strings.text(id) {
                let range = start as usize..(start + len) as usize;
                buf[..len as usize].copy_from_slice(&hay[range]);
            }
            heap.strings.alloc_short_ascii(buf, len as u8)
        } else {
            heap.strings.slice(id, start, len)
        };
        parts[slot] = Value::from_string(piece);
    }
    parts
}

/// Splits flat Latin-1 `id` on one byte into an exact-sized `Vec<Value>` without `match_starts`.
/// Empty and single ASCII pieces use static ids; short ASCII copies inline and longer views slice.
pub fn split_flat_byte(heap: &mut Heap, id: StringId, needle: u8, limit: usize) -> Vec<Value> {
    if limit == 0 {
        return Vec::new();
    }
    let mut pending: SmallVec<[(usize, u32, u32); 16]> = SmallVec::new();
    let (parts, ascii) = {
        let Some(Text::Latin1(hay)) = heap.strings.text(id) else {
            return Vec::new();
        };
        let ascii = heap.strings.is_ascii(id);
        let total = count_byte(hay, needle, limit - 1) + 1;
        let mut parts = Vec::with_capacity(total);
        let mut start = 0usize;
        while parts.len() + 1 < total {
            let end = start + find_byte_fast(&hay[start..], needle);
            push_flat_piece(&mut parts, &mut pending, hay, start, end);
            start = end + 1;
        }
        let tail_end = if total == limit {
            start + find_byte_fast(&hay[start..], needle)
        } else {
            hay.len()
        };
        push_flat_piece(&mut parts, &mut pending, hay, start, tail_end);
        (parts, ascii)
    };
    fill_split_pieces(heap, id, ascii, parts, &pending)
}

#[cfg(test)]
#[path = "string_ops_tests.rs"]
mod tests;
