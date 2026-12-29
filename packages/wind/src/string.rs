// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! JavaScript strings: static ASCII, Latin-1, UTF-16, slices, ropes, and cached hashes.

use crate::error::{ErrorKind, JsError};
use crate::heap::Arena;
use crate::value::StringId;

pub(crate) use text::{ChunkCursor, EvalSource};
/// Maximum combined UTF-16 length of one rope allocation.
pub(crate) const MAX_STRING_UNITS: u32 = (1 << 29) - 24;

#[optimize(size)]
pub(crate) fn invalid_string_length() -> JsError {
    JsError::new(ErrorKind::RangeError, "Invalid string length")
}

pub(crate) fn check_string_limit(len: usize, limit: usize) -> Result<(), JsError> {
    if len > limit {
        return Err(invalid_string_length());
    }
    Ok(())
}

/// Checks the string limit and reserves room for `more` units without aborting.
pub(crate) fn reserve_string_units<T>(
    out: &mut Vec<T>,
    more: usize,
    limit: usize,
) -> Result<(), JsError> {
    let Some(len) = out.len().checked_add(more) else {
        return Err(invalid_string_length());
    };
    check_string_limit(len, limit)?;
    if out.try_reserve(more).is_err() {
        return Err(invalid_string_length());
    }
    Ok(())
}

/// Checks the string limit and reserves room for a whole result of `count` units.
pub(crate) fn reserve_string_exact<T>(
    out: &mut Vec<T>,
    count: usize,
    limit: usize,
) -> Result<(), JsError> {
    let Some(len) = out.len().checked_add(count) else {
        return Err(invalid_string_length());
    };
    check_string_limit(len, limit)?;
    if out.try_reserve_exact(count).is_err() {
        return Err(invalid_string_length());
    }
    Ok(())
}

pub(crate) fn push_units<T: Copy>(out: &mut Vec<T>, units: &[T]) -> Result<(), JsError> {
    reserve_string_units(out, units.len(), MAX_STRING_UNITS as usize)?;
    out.extend_from_slice(units);
    Ok(())
}
pub const STATIC_STRING_COUNT: u32 = 129;
const STATIC_LAST_ID: u32 = 128;

const fn build_static_latin1() -> [u8; 128] {
    let mut table = [0u8; 128];
    let mut index = 0usize;
    while index < 128 {
        table[index] = index as u8;
        index += 1;
    }
    table
}

const STATIC_LATIN1: [u8; 128] = build_static_latin1();

enum Pending {
    None,
    Rope(StringId, StringId),
}

}

/// String storage owning static ASCII ids and GC-managed dynamic strings.
pub struct StringArena {
    pub(crate) dynamic: Arena<JsStringData>,
    /// Optional per-arena cap on single-string UTF-16 units (`0` means `MAX_STRING_UNITS`).
    max_string_units: u32,
    /// Test-only cap on materialized string bytes (`0` means unbounded).
    #[cfg(test)]
    max_total_bytes: usize,
}

impl crate::heap::arena::BufferBytes for JsStringData {
    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
    }
}
impl StringArena {
    pub fn new() -> Self {
    }

    /// Returns total live payload bytes held by dynamic strings.
    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
    }

    /// Returns the effective per-string code unit ceiling for this arena.
    #[inline(always)]
    pub fn max_string_units(&self) -> u32 {
        if self.max_string_units == 0 {
            MAX_STRING_UNITS
        } else {
            self.max_string_units.min(MAX_STRING_UNITS)
        }
    }

    /// Configures a per-string code unit ceiling (clamped to `MAX_STRING_UNITS`).
    #[allow(dead_code)]
    pub fn set_max_string_units(&mut self, limit: u32) {
        self.max_string_units = limit.min(MAX_STRING_UNITS);
    }

    /// Configures a per-arena byte budget for string materialization (`0` clears the cap).
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn set_max_total_bytes(&mut self, limit: usize) {
        self.max_total_bytes = limit;
    }

    /// Test-only check that a materialized string fits the arena byte budget.
    #[cfg(test)]
    #[inline(always)]
    fn check_byte_budget(&self, units: u32, unit_bytes: usize) -> Result<(), JsError> {
        let byte_limit = self.max_total_bytes;
        if byte_limit != 0 {
            let Some(needed) = (units as usize).checked_mul(unit_bytes) else {
                return Err(invalid_string_length());
            };
            if needed > byte_limit || self.live_bytes().saturating_add(needed) > byte_limit {
                return Err(invalid_string_length());
            }
        }
        Ok(())
    }
    #[inline]
        if id.is_gc_managed() {
            Some(id.0 - DYNAMIC_ID_OFFSET)
        } else {
            None
        }
    }

    #[inline]
    fn id_from_raw(raw: u32) -> StringId {
        StringId(raw + DYNAMIC_ID_OFFSET)
    }

    /// Returns the dynamic payload for `id`.
    #[inline]
    pub fn get(&self, id: StringId) -> Option<&JsStringData> {
        let raw = Self::raw(id)?;
        self.dynamic.get_raw(raw)
    }

    fn get_mut(&mut self, id: StringId) -> Option<crate::heap::ArenaMut<'_, JsStringData>> {
        let raw = Self::raw(id)?;
        self.dynamic.get_raw_mut(raw)
    }

        Self::id_from_raw(raw)
    }

    fn is_ascii_root(&self, id: StringId) -> bool {
        if !id.is_gc_managed() {
            return true;
        }
    }

    /// Returns `true` when every code unit of `id` is below `0x80`.
    pub fn is_ascii(&self, id: StringId) -> bool {
        self.is_ascii_root(id)
    }

    fn static_latin1(id: StringId) -> Option<&'static [u8]> {
        if id.0 > STATIC_LAST_ID {
            return None;
        }
        if id.0 == 0 {
            return Some(&STATIC_LATIN1[..0]);
        }
        let index = (id.0 - 1) as usize;
        Some(&STATIC_LATIN1[index..=index])
    }

    /// Returns the length in UTF-16 code units.
    pub fn len(&self, id: StringId) -> u32 {
        if !id.is_gc_managed() {
            return u32::from(id.0 != 0);
        }
    }
    /// Returns `true` when the string has zero code units.
    pub fn is_empty(&self, id: StringId) -> bool {
        self.len(id) == 0
    }

    /// Returns `true` when the string is represented as UTF-16.
    pub fn is_utf16(&self, id: StringId) -> bool {
        if !id.is_gc_managed() {
            return false;
        }
        }
    }

    /// Interns Latin-1 code units, returning static ids for empty and single ASCII input.
    pub fn intern_latin1(&mut self, bytes: &[u8]) -> StringId {
        if bytes.is_empty() {
            return StringId::EMPTY;
        }
        if bytes.len() == 1 && bytes[0] < 128 {
            return StringId(u32::from(bytes[0]) + 1);
        }
    }

    /// Creates a slice view of `parent`, clamping ranges to the parent length.
    /// Slice views compose onto one root. A Latin-1 view smaller than 64 units
    /// or 1/16 of a root longer than 64 units copies out, so a small slice keeps
    /// a large parent alive within that bound; UTF-16 roots always keep a view.
    #[inline]
    pub fn slice(&mut self, parent: StringId, start: u32, len: u32) -> StringId {
        }
        self.slice_within(parent, start, len, true)
    }

    /// Creates a slice view without copying small views out of their parent.
    #[inline]
    pub fn slice_view(&mut self, parent: StringId, start: u32, len: u32) -> StringId {
        self.slice_within(parent, start, len, false)
    }

    fn slice_within(
        &mut self,
        parent: StringId,
        start: u32,
        len: u32,
        copy_small: bool,
    ) -> StringId {
        let Some(parent_data) = self.get(parent) else {
            let parent_len = self.len(parent);
            if start >= parent_len || len == 0 {
                return StringId::EMPTY;
            }
            return parent;
        };
        if start >= parent_len || len == 0 {
            return StringId::EMPTY;
        }
        let clamped = len.min(parent_len - start);
        if start == 0 && clamped == parent_len {
            return parent;
        }
                let small = copy_small
                    && parent_len > 64
                    && (clamped < 64 || (clamped as usize) * 16 < parent_len as usize);
                if small
                    && clamped == 1
                {
                    return id;
                }
                let copied = if small {
                    let begin = start as usize;
                    let end = begin.saturating_add(clamped as usize);
                        _ => None,
                    }
                } else {
                    None
                };
            }
        };
            }
        }
        let mut root = parent;
        let mut composed_start = start;
        let mut flatten = false;
        loop {
                    parent: root_parent,
                    start: root_start,
                    ..
                    flatten = true;
                    None
                }
                _ => None,
            };
            let Some((next_parent, next_start)) = step else {
                break;
            };
            composed_start = composed_start.saturating_add(next_start);
            root = next_parent;
            if !root.is_gc_managed() {
                break;
            }
        }
        if flatten {
            self.flatten(root);
        }
            return StringId::EMPTY;
        };
        let small = copy_small
            && root_len > 64
            && (clamped < 64 || (clamped as usize) * 16 < root_len as usize);
        if small
            && clamped == 1
        {
            return id;
        }
        let copied = if small {
            let begin = composed_start as usize;
            let end = begin.saturating_add(clamped as usize);
                _ => None,
            }
        } else {
            None
        };
    }

    /// Resolves `id` to its flat root, the root offset, and the view length.
    pub fn resolve_flat(&mut self, id: StringId) -> (StringId, u32, u32) {
        self.try_resolve_flat(id)
            .unwrap_or_else(|_| (id, 0, self.len(id)))
    }

    /// Resolves `id` to its flat root, propagating flatten failures instead of hiding them.
    pub fn try_resolve_flat(&mut self, id: StringId) -> Result<(StringId, u32, u32), JsError> {
        if !id.is_gc_managed() {
            return Ok((id, 0, self.len(id)));
        }
        let outer_len = self.len(id);
        let mut root = id;
        let mut offset = 0u32;
        loop {
                    self.try_flatten(root)?;
                    None
                }
                _ => None,
            };
            let Some((next, next_start)) = step else {
                break;
            };
            offset = offset.saturating_add(next_start);
            root = next;
            if !root.is_gc_managed() {
                break;
            }
        }
        Ok((root, offset, outer_len))
    }

    fn alloc_rope(&mut self, left: StringId, right: StringId, len: u32) -> StringId {
        let is_utf16 = self.is_utf16(left) || self.is_utf16(right);
        let ascii = self.is_ascii_root(left) && self.is_ascii_root(right);
    }

    /// Creates a rope concatenating `left` and `right`.
    pub fn rope(&mut self, left: StringId, right: StringId) -> StringId {
        let left_len = self.len(left);
        let right_len = self.len(right);
        if left_len == 0 {
            return right;
        }
        if right_len == 0 {
            return left;
        }
        self.alloc_rope(left, right, left_len.saturating_add(right_len))
    }

    /// Creates a rope, rejecting lengths past `MAX_STRING_UNITS`.
    pub fn try_rope(&mut self, left: StringId, right: StringId) -> Result<StringId, JsError> {
        let left_len = self.len(left);
        let right_len = self.len(right);
        if left_len == 0 {
            return Ok(right);
        }
        if right_len == 0 {
            return Ok(left);
        }
        let Some(len) = left_len
            .checked_add(right_len)
            .filter(|&len| len <= self.max_string_units())
        else {
            return Err(invalid_string_length());
        };
        #[cfg(test)]
        {
            let unit_bytes = if self.is_utf16(left) || self.is_utf16(right) {
                2
            } else {
                1
            };
            self.check_byte_budget(len, unit_bytes)?;
        }
        Ok(self.alloc_rope(left, right, len))
    }

    fn pending_of(&self, id: StringId) -> Pending {
            _ => Pending::None,
        }
    }

    pub fn flatten(&mut self, id: StringId) {
        let _ = self.try_flatten(id);
    }

    /// Flattens in place, returning a `RangeError` when the flat copy cannot be reserved.
    pub fn try_flatten(&mut self, id: StringId) -> Result<(), JsError> {
            return Ok(());
        }
        if self.len(id) > self.max_string_units() {
            return Err(invalid_string_length());
        }
        #[cfg(test)]
        {
            let len = self.len(id);
            let unit_bytes = if self.is_utf16(id) { 2 } else { 1 };
            self.check_byte_budget(len, unit_bytes)?;
        }
        let kind = match self.try_latin1_bytes(id)? {
                let units = self.try_code_units(id)?;
                self.try_flat_wide_or_utf16(units)?
        Ok(())
        if let Some(mut data) = self.get_mut(id) {
        }
    }

    /// Resolves `id` into UTF-16 code units without mutating the arena.
    pub fn code_units(&self, id: StringId) -> Vec<u16> {
        self.try_code_units(id).unwrap_or_default()
    }

    /// Resolves `id` into UTF-16 code units without mutating the arena or aborting on OOM.
    pub fn try_code_units(&self, id: StringId) -> Result<Vec<u16>, JsError> {
        let len = self.len(id);
        if len > self.max_string_units() {
            return Err(invalid_string_length());
        }
        #[cfg(test)]
        self.check_byte_budget(len, 2)?;
        let mut out = Vec::new();
        if out.try_reserve_exact(len as usize).is_err() {
            return Err(invalid_string_length());
        }
            if !current.is_gc_managed() {
                continue;
            }
            let Some(data) = self.get(current) else {
                continue;
            };
                }
                    out.extend(bytes.iter().map(|&byte| u16::from(byte)));
                }
                    self.append_slice(&mut out, *parent, *start, *len);
                }
                }
            }
        }
        Ok(out)
    }

    fn append_slice(&self, out: &mut Vec<u16>, parent: StringId, start: u32, len: u32) {
        if !parent.is_gc_managed() {
            let units = static_units(parent);
            return;
        }
                let begin = (start as usize).min(bytes.len());
                let end = begin.saturating_add(len as usize).min(bytes.len());
                out.extend(bytes[begin..end].iter().map(|&byte| u16::from(byte)));
            }
            }
            _ => {
                for chunk in self.chunk_iter(parent, start, start.saturating_add(len)) {
                    match chunk {
                        Text::Latin1(bytes) => {
                            out.extend(bytes.iter().map(|&byte| u16::from(byte)));
                        }
                        Text::Utf16(units) => out.extend_from_slice(units),
                        Text::Wide(wide) => wide.append_to(out),
                    }
                }
            }
        }
    }

    /// Compares the string to a Rust `&str` by UTF-16 code units.
    pub fn eq_str(&self, id: StringId, other: &str) -> bool {
        let units = self.code_units(id);
        let other_units: Vec<u16> = other.encode_utf16().collect();
        units == other_units
    }

    /// Returns a lossy Rust string, reporting the `RangeError` when a rope cannot be
    /// materialized.
    pub fn try_to_rust_string_lossy(&self, id: StringId) -> Result<String, JsError> {
            && let Some(bytes) = self.try_latin1_bytes(id)?
            && let Ok(text) = String::from_utf8(bytes)
            return Ok(text);
        Ok(String::from_utf16_lossy(&self.try_code_units(id)?))
    }

    /// Returns a lossy Rust string; lone surrogates become U+FFFD.
    #[optimize(size)]
    pub fn to_rust_string_lossy(&self, id: StringId) -> String {
        self.try_to_rust_string_lossy(id).unwrap_or_default()
    }

    /// Flattens `id` and returns its Latin-1 bytes when the string fits Latin-1.
    pub fn as_latin1(&mut self, id: StringId) -> Option<&[u8]> {
        self.try_as_latin1(id).ok().flatten()
    }

    /// Fallibly flattens `id` and returns its Latin-1 bytes when the string fits Latin-1.
    pub fn try_as_latin1(&mut self, id: StringId) -> Result<Option<&[u8]>, JsError> {
        if !id.is_gc_managed() {
            return Ok(Self::static_latin1(id));
        }
        self.try_flatten(id)?;
        Ok(match self.get(id) {
            _ => None,
        })
    }

            JsStringData::Slice { .. } | JsStringData::Rope { .. } => return None,
        Some((hash, store))
    }

    #[cold]
    #[inline(never)]
        let len = self.len(id);
        if (len as usize) <= SHORT_ASCII {
            let mut buf = [0u8; SHORT_ASCII];
            let mut written = 0usize;
            let mut all_ascii = true;
            let mut cursor = ChunkCursor::new(self, id, 0, len);
            while let Some(unit) = cursor.next_unit() {
                if unit >= 0x80 || written >= SHORT_ASCII {
                    all_ascii = false;
                    break;
                }
                buf[written] = unit as u8;
                written += 1;
            }
            if all_ascii && written == len as usize {
            }
        }
    }

    fn hash_flat_cached(&mut self, id: StringId) -> Option<u32> {
        let data = self.get(id)?;
        if known != 0 {
            return Some(known);
        }
        }
        Some(hash)
    }

    fn hash_of_inner(&mut self, id: StringId, fallible: bool) -> Result<u32, JsError> {
        }
        if self.get(id).is_none() {
        }
        if let Some(hash) = self.hash_flat_cached(id) {
            return Ok(hash);
        }
        match self.try_flatten(id) {
            Ok(()) => {
                if let Some(hash) = self.hash_flat_cached(id) {
                    return Ok(hash);
                }
            }
            Err(err) if fallible => return Err(err),
            Err(_) => {}
        }
    }

    /// Fallibly flattens and hashes `id`, returning `RangeError` if flattening fails.
    pub fn try_hash_of(&mut self, id: StringId) -> Result<u32, JsError> {
        self.hash_of_inner(id, true)
    }

    /// Hashing a rope or slice flattens it when possible and falls back to streaming leaves on
    /// OOM failure so hashing never recurses or traps.
    pub fn hash_of(&mut self, id: StringId) -> u32 {
        self.hash_of_inner(id, false)
    }
    pub(crate) fn children(&self, id: StringId) -> [Option<StringId>; 2] {
        }
    }

    pub(crate) fn iter_dynamic(&self) -> impl Iterator<Item = (StringId, &JsStringData)> {
        self.dynamic
            .iter_live()
            .map(|(raw, data)| (Self::id_from_raw(raw), data))
    }

        }
    }
}

    let begin = (start as usize).min(units.len());
    let end = begin.saturating_add(len as usize).min(units.len());
}

fn static_units(id: StringId) -> Vec<u16> {
    if id.0 == 0 || id.0 > STATIC_LAST_ID {
        return Vec::new();
    }
    vec![(id.0 - 1) as u16]
}

}
    }
}

#[cfg(test)]
mod tests;
