// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! JavaScript strings: static ASCII, Latin-1, UTF-16, slices, ropes, and cached hashes.

use crate::error::{ErrorKind, JsError};
use crate::heap::Arena;
use crate::value::StringId;

mod text;

/// Maximum combined UTF-16 length of one rope allocation.
pub(crate) const MAX_STRING_UNITS: u32 = 1 << 28;

pub(crate) fn push_units(out: &mut Vec<u16>, units: &[u16]) -> Result<(), JsError> {
    if out
        .len()
        .checked_add(units.len())
        .is_none_or(|len| len > MAX_STRING_UNITS as usize)
    {
        return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
    }
    if out.try_reserve(units.len()).is_err() {
        return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
    }
    out.extend_from_slice(units);
    Ok(())
}
/// Total pre-allocated static string ids (`0` is empty, `1..=128` are ASCII bytes).
pub const STATIC_STRING_COUNT: u32 = 129;
const STATIC_LAST_ID: u32 = 128;
const DYNAMIC_ID_OFFSET: u32 = 128;
const FNV_OFFSET: u32 = 0x811C_9DC5;
const FNV_PRIME: u32 = 0x0100_0193;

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

/// Backing representation of one dynamic string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StringKind {
    /// Latin-1 code units stored one byte each (`0x00..=0xFF`).
    Latin1(Box<[u8]>),
    /// UTF-16 code units, preserving lone surrogates losslessly.
    Utf16(Box<[u16]>),
    /// View into an already flattened parent string.
    Slice {
        parent: StringId,
        start: u32,
        len: u32,
    },
    /// Concatenation of two strings, flattened on demand.
    Rope {
        left: StringId,
        right: StringId,
        len: u32,
        is_utf16: bool,
    },
}

impl StringKind {
    /// Returns the number of UTF-16 code units.
    pub fn len(&self) -> u32 {
        match self {
            Self::Latin1(bytes) => bytes.len() as u32,
            Self::Utf16(units) => units.len() as u32,
            Self::Slice { len, .. } | Self::Rope { len, .. } => *len,
        }
    }

    /// Returns `true` when the string is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Dynamic string payload with a lazily computed hash (`0` means uncomputed).
#[derive(Clone, Debug)]
pub struct JsStringData {
    pub hash: u32,
    pub kind: StringKind,
}

enum Pending {
    None,
    Slice(StringId),
    Rope(StringId, StringId),
}

/// Work left while reading a rope. `Repeat` copies what was written since `start`, so a string
/// doubled many times over is copied instead of being walked once for every repetition.
enum Piece {
    Text(StringId),
    Repeat(usize),
}

/// String storage owning static ASCII ids and GC-managed dynamic strings.
#[derive(Clone, Debug, Default)]
pub struct StringArena {
    pub(crate) dynamic: Arena<JsStringData>,
    live_bytes: usize,
}

impl StringArena {
    /// Creates an empty string arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns total live payload bytes held by dynamic strings.
    pub fn live_bytes(&self) -> usize {
        self.live_bytes
    }

    #[inline]
    fn raw(id: StringId) -> Option<u32> {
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

    fn get_mut(&mut self, id: StringId) -> Option<&mut JsStringData> {
        let raw = Self::raw(id)?;
        self.dynamic.get_raw_mut(raw)
    }

    fn alloc(&mut self, kind: StringKind) -> StringId {
        let bytes = payload_bytes(&kind);
        let raw = self.dynamic.alloc_raw(JsStringData { hash: 0, kind });
        self.live_bytes += bytes;
        Self::id_from_raw(raw)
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
        self.get(id).map(|data| data.kind.len()).unwrap_or(0)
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
        match self.get(id).map(|data| &data.kind) {
            Some(StringKind::Utf16(_)) => true,
            Some(StringKind::Slice { parent, .. }) => self.is_utf16(*parent),
            Some(StringKind::Rope { is_utf16, .. }) => *is_utf16,
            _ => false,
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
        self.alloc(StringKind::Latin1(bytes.to_vec().into_boxed_slice()))
    }

    /// Interns UTF-16 code units, narrowing to Latin-1 when every unit fits.
    pub fn intern_utf16(&mut self, units: &[u16]) -> StringId {
        if units.is_empty() {
            return StringId::EMPTY;
        }
        if units.len() == 1 && units[0] < 128 {
            return StringId(u32::from(units[0]) + 1);
        }
        if units.iter().all(|&unit| unit <= 0xFF) {
            let bytes: Vec<u8> = units.iter().map(|&unit| unit as u8).collect();
            return self.intern_latin1(&bytes);
        }
        self.alloc(StringKind::Utf16(units.to_vec().into_boxed_slice()))
    }

    /// Interns a Rust UTF-8 string, preserving Latin-1 when every scalar fits.
    pub fn intern_str(&mut self, text: &str) -> StringId {
        if text.is_empty() {
            return StringId::EMPTY;
        }
        if let Some(bytes) = latin1_from_str(text) {
            return self.intern_latin1(&bytes);
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        self.alloc(StringKind::Utf16(units.into_boxed_slice()))
    }

    /// Creates a slice view of `parent`, clamping ranges to the parent length.
    pub fn slice(&mut self, parent: StringId, start: u32, len: u32) -> StringId {
        self.flatten(parent);
        let parent_len = self.len(parent);
        if start >= parent_len || len == 0 {
            return StringId::EMPTY;
        }
        let clamped = len.min(parent_len - start);
        if start == 0 && clamped == parent_len {
            return parent;
        }
        self.alloc(StringKind::Slice {
            parent,
            start,
            len: clamped,
        })
    }

    fn alloc_rope(&mut self, left: StringId, right: StringId, len: u32) -> StringId {
        let is_utf16 = self.is_utf16(left) || self.is_utf16(right);
        self.alloc(StringKind::Rope {
            left,
            right,
            len,
            is_utf16,
        })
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
            .filter(|&len| len <= MAX_STRING_UNITS)
        else {
            return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
        };
        Ok(self.alloc_rope(left, right, len))
    }

    fn pending_of(&self, id: StringId) -> Pending {
        match self.get(id).map(|data| &data.kind) {
            Some(StringKind::Slice { parent, .. }) => Pending::Slice(*parent),
            Some(StringKind::Rope { left, right, .. }) => Pending::Rope(*left, *right),
            _ => Pending::None,
        }
    }

    /// Flattens a slice or rope in place, narrowing to Latin-1 whenever possible. Only `id` gets
    /// a flat copy: one for each inner rope takes quadratic memory when text grows by appending.
    pub fn flatten(&mut self, id: StringId) {
        if matches!(self.pending_of(id), Pending::None) {
            return;
        }
        let kind = kind_from_units(&self.code_units(id));
        self.replace_kind(id, kind);
    }

    fn replace_kind(&mut self, id: StringId, kind: StringKind) {
        let new_bytes = payload_bytes(&kind);
        let mut old_bytes = 0usize;
        if let Some(data) = self.get_mut(id) {
            old_bytes = payload_bytes(&data.kind);
            data.kind = kind;
            data.hash = 0;
        }
        self.live_bytes = self.live_bytes.saturating_sub(old_bytes) + new_bytes;
    }

    pub(crate) fn code_unit_at(&self, id: StringId, index: u32) -> Option<u16> {
        self.find_unit(id, index, u32::MAX).unwrap_or(None)
    }

    /// Reads one unit of a string that a script indexes. Text built by appending is a chain with
    /// a link for each piece, and a loop over it would otherwise follow that chain every time.
    pub(crate) fn code_unit_for_index(&mut self, id: StringId, index: u32) -> Option<u16> {
        const DEEP: u32 = 64;
        self.find_unit(id, index, DEEP).unwrap_or_else(|| {
            self.flatten(id);
            self.code_unit_at(id, index)
        })
    }

    /// Returns `None` when the unit is more than `steps` links away. It follows only the selected
    /// branch, so that a deep rope does not consume the native call stack.
    fn find_unit(&self, mut id: StringId, mut index: u32, steps: u32) -> Option<Option<u16>> {
        if index >= self.len(id) {
            return Some(None);
        }
        for _ in 0..steps {
            if !id.is_gc_managed() {
                let bytes = Self::static_latin1(id).unwrap_or(&[]);
                return Some(bytes.get(index as usize).copied().map(u16::from));
            }
            let Some(data) = self.get(id) else {
                return Some(None);
            };
            match &data.kind {
                StringKind::Latin1(bytes) => {
                    return Some(bytes.get(index as usize).copied().map(u16::from));
                }
                StringKind::Utf16(units) => return Some(units.get(index as usize).copied()),
                StringKind::Slice { parent, start, .. } => {
                    index += *start;
                    id = *parent;
                }
                StringKind::Rope { left, right, .. } => {
                    let split = self.len(*left);
                    if index < split {
                        id = *left;
                    } else {
                        index -= split;
                        id = *right;
                    }
                }
            }
        }
        None
    }

    pub(crate) fn next_code_point(&mut self, id: StringId, index: u32) -> Option<(StringId, u32)> {
        let first = self.code_unit_at(id, index)?;
        if (0xD800..=0xDBFF).contains(&first)
            && let Some(second) = self.code_unit_at(id, index + 1)
            && (0xDC00..=0xDFFF).contains(&second)
        {
            return Some((self.intern_utf16(&[first, second]), index + 2));
        }
        let piece = if let Ok(byte) = u8::try_from(first) {
            self.intern_latin1(&[byte])
        } else {
            self.intern_utf16(&[first])
        };
        Some((piece, index + 1))
    }

    /// Resolves `id` into UTF-16 code units without mutating the arena.
    pub fn code_units(&self, id: StringId) -> Vec<u16> {
        let mut out = Vec::with_capacity(self.len(id) as usize);
        let mut stack = vec![Piece::Text(id)];
        while let Some(piece) = stack.pop() {
            let current = match piece {
                Piece::Text(current) => current,
                Piece::Repeat(start) => {
                    out.extend_from_within(start..);
                    continue;
                }
            };
            if !current.is_gc_managed() {
                out.extend(static_units(current));
                continue;
            }
            let Some(data) = self.get(current) else {
                continue;
            };
            match &data.kind {
                StringKind::Latin1(bytes) => {
                    out.extend(bytes.iter().map(|&byte| u16::from(byte)));
                }
                StringKind::Utf16(units) => out.extend_from_slice(units),
                StringKind::Slice { parent, start, len } => {
                    self.append_slice(&mut out, *parent, *start, *len);
                }
                StringKind::Rope { left, right, .. } if left == right => {
                    stack.push(Piece::Repeat(out.len()));
                    stack.push(Piece::Text(*left));
                }
                StringKind::Rope { left, right, .. } => {
                    stack.push(Piece::Text(*right));
                    stack.push(Piece::Text(*left));
                }
            }
        }
        out
    }

    fn append_slice(&self, out: &mut Vec<u16>, parent: StringId, start: u32, len: u32) {
        if !parent.is_gc_managed() {
            let units = static_units(parent);
            extend_slice(out, &units, start, len);
            return;
        }
        match self.get(parent).map(|data| &data.kind) {
            // A short piece of a long text must not cost a pass over the whole text.
            // Parsers cut every token out of their source like this.
            Some(StringKind::Latin1(bytes)) => {
                let begin = (start as usize).min(bytes.len());
                let end = begin.saturating_add(len as usize).min(bytes.len());
                out.extend(bytes[begin..end].iter().map(|&byte| u16::from(byte)));
            }
            Some(StringKind::Utf16(units)) => extend_slice(out, units, start, len),
            _ => {
                let units = self.code_units(parent);
                extend_slice(out, &units, start, len);
            }
        }
    }

    /// Compares the string to a Rust `&str` by UTF-16 code units.
    pub fn eq_str(&self, id: StringId, other: &str) -> bool {
        let units = self.code_units(id);
        let other_units: Vec<u16> = other.encode_utf16().collect();
        units == other_units
    }

    /// Returns a lossy Rust string; lone surrogates become U+FFFD.
    pub fn to_rust_string_lossy(&self, id: StringId) -> String {
        String::from_utf16_lossy(&self.code_units(id))
    }

    /// Flattens `id` and returns its Latin-1 bytes when the string fits Latin-1.
    pub fn as_latin1(&mut self, id: StringId) -> Option<&[u8]> {
        if !id.is_gc_managed() {
            return Self::static_latin1(id);
        }
        self.flatten(id);
        match self.get(id).map(|data| &data.kind) {
            Some(StringKind::Latin1(bytes)) => Some(bytes),
            _ => None,
        }
    }

    /// Hashing a rope or slice also flattens it, as the equality check that follows a hash match
    /// would otherwise build its text again. Its parts stay as they are.
    pub fn hash_of(&mut self, id: StringId) -> u32 {
        if let Some(bytes) = Self::static_latin1(id) {
            return hash_latin1(bytes);
        }
        let Some(data) = self.get(id) else {
            return hash_latin1(&[]);
        };
        if data.hash != 0 {
            return data.hash;
        }
        let hash = match &data.kind {
            StringKind::Latin1(bytes) => hash_latin1(bytes),
            StringKind::Utf16(units) => hash_units(units),
            StringKind::Slice { .. } | StringKind::Rope { .. } => {
                let units = self.code_units(id);
                self.replace_kind(id, kind_from_units(&units));
                hash_units(&units)
            }
        };
        if let Some(data) = self.get_mut(id) {
            data.hash = hash;
        }
        hash
    }

    /// Returns the child string handles that must be traced by the GC.
    pub(crate) fn children(&self, id: StringId) -> [Option<StringId>; 2] {
        match self.pending_of(id) {
            Pending::None => [None, None],
            Pending::Slice(parent) => [Some(parent), None],
            Pending::Rope(left, right) => [Some(left), Some(right)],
        }
    }

    pub(crate) fn iter_dynamic(&self) -> impl Iterator<Item = (StringId, &JsStringData)> {
        self.dynamic
            .iter_live()
            .map(|(raw, data)| (Self::id_from_raw(raw), data))
    }

    pub(crate) fn free_dynamic(&mut self, id: StringId) {
        if let Some(raw) = Self::raw(id) {
            let bytes = self
                .dynamic
                .get_raw(raw)
                .map_or(0, |data| payload_bytes(&data.kind));
            self.live_bytes = self.live_bytes.saturating_sub(bytes);
            self.dynamic.free_raw(raw);
        }
    }
}

fn payload_bytes(kind: &StringKind) -> usize {
    match kind {
        StringKind::Latin1(bytes) => bytes.len(),
        StringKind::Utf16(units) => units.len() * 2,
        // Appending in a loop allocates only these. Left uncounted, they fill the memory
        // before anything asks for a collection.
        StringKind::Slice { .. } | StringKind::Rope { .. } => size_of::<JsStringData>(),
    }
}

fn extend_slice(out: &mut Vec<u16>, units: &[u16], start: u32, len: u32) {
    let begin = (start as usize).min(units.len());
    let end = begin.saturating_add(len as usize).min(units.len());
    out.extend_from_slice(&units[begin..end]);
}

fn kind_from_units(units: &[u16]) -> StringKind {
    if units.iter().all(|&unit| unit <= 0xFF) {
        let bytes: Vec<u8> = units.iter().map(|&unit| unit as u8).collect();
        return StringKind::Latin1(bytes.into_boxed_slice());
    }
    StringKind::Utf16(units.to_vec().into_boxed_slice())
}

fn static_units(id: StringId) -> Vec<u16> {
    if id.0 == 0 || id.0 > STATIC_LAST_ID {
        return Vec::new();
    }
    vec![(id.0 - 1) as u16]
}

fn latin1_from_str(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let code = ch as u32;
        if code > 0xFF {
            return None;
        }
        bytes.push(code as u8);
    }
    Some(bytes)
}

/// A Latin-1 unit has a zero high byte, so both multiplications of `hash_units` fold into one.
/// The two functions must agree, because equal strings can have different representations.
fn hash_latin1(bytes: &[u8]) -> u32 {
    let mut hash = FNV_OFFSET;
    for &byte in bytes {
        hash = (hash ^ u32::from(byte)).wrapping_mul(FNV_PRIME.wrapping_mul(FNV_PRIME));
    }
    hash.max(1)
}

fn hash_units(units: &[u16]) -> u32 {
    let mut hash = FNV_OFFSET;
    for unit in units {
        hash ^= u32::from(*unit & 0xFF);
        hash = hash.wrapping_mul(FNV_PRIME);
        hash ^= u32::from(*unit >> 8);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    if hash == 0 { 1 } else { hash }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn static_strings_cover_empty_and_single_ascii_bytes() {
        let mut arena = StringArena::new();
        assert_eq!(arena.intern_latin1(b""), StringId::EMPTY);
        assert_eq!(arena.intern_latin1(b"a"), StringId(98));
        assert_eq!(arena.intern_latin1(&[0x00]), StringId(1));
        assert_eq!(arena.intern_latin1(&[0x7F]), StringId(128));
        assert_eq!(arena.intern_utf16(&[u16::from(b'Z')]), StringId(91));
        assert_eq!(arena.len(StringId::EMPTY), 0);
        assert_eq!(arena.len(StringId(98)), 1);
        assert_eq!(arena.as_latin1(StringId(98)), Some(&b"a"[..]));
        assert_eq!(arena.as_latin1(StringId::EMPTY), Some(&b""[..]));
        assert_eq!(arena.code_units(StringId(98)), vec![u16::from(b'a')]);
        assert_eq!(arena.iter_dynamic().count(), 0);
    }

    #[test]
    fn latin1_is_preserved_end_to_end() {
        let mut arena = StringArena::new();
        let id = arena.intern_str("café");
        assert!(!arena.is_utf16(id));
        assert_eq!(arena.as_latin1(id), Some(&[0x63, 0x61, 0x66, 0xE9][..]));
        assert_eq!(arena.as_latin1(id).map(|bytes| bytes[3]), Some(0xE9));
        assert!(arena.eq_str(id, "café"));
        assert_eq!(arena.to_rust_string_lossy(id), "café");
        let utf16 = arena.intern_utf16(&[0x63, 0x61, 0x66, 0xE9]);
        assert!(!arena.is_utf16(utf16));
        assert!(arena.eq_str(utf16, "café"));
    }

    #[test]
    fn utf16_strings_preserve_non_bmp_pairs() {
        let mut arena = StringArena::new();
        let id = arena.intern_str("a😀b");
        assert!(arena.is_utf16(id));
        assert_eq!(arena.len(id), 4);
        assert_eq!(arena.code_units(id), vec![0x61, 0xD83D, 0xDE00, 0x62]);
        assert!(arena.eq_str(id, "a😀b"));
        assert_eq!(arena.as_latin1(id), None);
        assert_eq!(arena.to_rust_string_lossy(id), "a😀b");
    }

    #[test]
    fn lone_surrogates_survive_utf16_slicing_and_ropes() {
        let mut arena = StringArena::new();
        let units = [0xD800, 0x0041, 0xDC00];
        let id = arena.intern_utf16(&units);
        assert!(arena.is_utf16(id));
        assert_eq!(arena.code_units(id), units);
        let high = arena.slice(id, 0, 1);
        assert_eq!(arena.code_units(high), vec![0xD800]);
        let low = arena.slice(id, 2, 1);
        assert_eq!(arena.code_units(low), vec![0xDC00]);
        assert_eq!(arena.as_latin1(high), None);
        assert!(!arena.eq_str(high, "\u{FFFD}"));
        let rope = arena.rope(high, low);
        assert!(arena.is_utf16(rope));
        assert_eq!(arena.code_units(rope), vec![0xD800, 0xDC00]);
        arena.flatten(rope);
        assert_eq!(arena.code_units(rope), vec![0xD800, 0xDC00]);
        assert!(matches!(
            arena.get(rope).map(|data| &data.kind),
            Some(StringKind::Utf16(_))
        ));
        assert_eq!(arena.to_rust_string_lossy(high), "\u{FFFD}");
        assert_eq!(arena.to_rust_string_lossy(rope), "\u{10000}");
    }

    #[test]
    fn indexed_units_follow_slices_and_both_rope_branches_without_flattening() {
        let mut arena = StringArena::new();
        let input = arena.intern_utf16(&[65, 0xd83d, 0xde00, 66]);
        let slice = arena.slice(input, 1, 2);
        let prefix = arena.intern_latin1(b"ab");
        let suffix = arena.intern_latin1(b"z");
        let head = arena.rope(prefix, slice);
        let text = arena.rope(head, suffix);
        let bytes = arena.live_bytes();
        for (i, unit) in [97, 98, 0xd83d, 0xde00, 122].into_iter().enumerate() {
            assert_eq!(arena.code_unit_at(text, i as u32), Some(unit));
        }
        assert_eq!(arena.code_unit_at(slice, 2), None);
        assert_eq!(arena.code_unit_at(text, 5), None);
        assert_eq!(arena.code_unit_at(StringId::EMPTY, 0), None);
        assert_eq!(arena.live_bytes(), bytes);
    }

    #[test]
    fn indexing_a_deep_rope_flattens_it_once() {
        let mut arena = StringArena::new();
        let mut text = arena.intern_latin1(b"ab");
        for index in 0..500u32 {
            text = arena.rope(text, StringId(1 + 97 + index % 26));
        }
        assert_eq!(arena.code_unit_for_index(text, 501), Some(97 + 499 % 26));
        assert!(matches!(
            arena.get(text).map(|data| &data.kind),
            Some(StringKind::Rope { .. })
        ));
        assert_eq!(arena.code_unit_for_index(text, 0), Some(97));
        assert!(matches!(
            arena.get(text).map(|data| &data.kind),
            Some(StringKind::Latin1(_))
        ));
        assert_eq!(arena.code_unit_for_index(text, 502), None);
    }

    #[test]
    fn slices_clamp_and_flatten_to_latin1() {
        let mut arena = StringArena::new();
        let base = arena.intern_latin1(b"hello world");
        let cut = arena.slice(base, 6, 5);
        assert_eq!(arena.len(cut), 5);
        assert!(arena.eq_str(cut, "world"));
        assert_eq!(arena.as_latin1(cut), Some(&b"world"[..]));
        assert_eq!(arena.slice(base, 0, 11), base);
        assert_eq!(arena.slice(base, 11, 4), StringId::EMPTY);
        assert_eq!(arena.slice(base, 3, 0), StringId::EMPTY);
        let clamped = arena.slice(base, 6, 100);
        assert_eq!(arena.len(clamped), 5);
        assert_eq!(arena.as_latin1(clamped), Some(&b"world"[..]));
    }

    #[test]
    fn rope_concatenation_flattens_and_keeps_latin1() {
        let mut arena = StringArena::new();
        let left = arena.intern_latin1(b"ab");
        let right_part = arena.intern_latin1(b"cd");
        let ab = arena.rope(left, right_part);
        assert_eq!(arena.len(ab), 4);
        assert!(!arena.is_utf16(ab));
        let sliced = arena.slice(ab, 1, 2);
        assert!(arena.eq_str(sliced, "bc"));
        assert_eq!(arena.as_latin1(ab), Some(&b"abcd"[..]));
        let with_empty = arena.rope(StringId::EMPTY, ab);
        assert_eq!(with_empty, ab);
        let right = arena.rope(ab, StringId::EMPTY);
        assert_eq!(right, ab);
        let wide_tail = arena.intern_utf16(&[0x0100]);
        let wide = arena.rope(ab, wide_tail);
        assert!(arena.is_utf16(wide));
        assert_eq!(arena.code_units(wide), vec![0x61, 0x62, 0x63, 0x64, 0x0100]);
        let prefix = arena.slice(wide, 0, 2);
        assert_eq!(arena.as_latin1(prefix), Some(&b"ab"[..]));
    }

    #[test]
    fn hashes_are_nonzero_cached_and_content_stable() {
        let mut arena = StringArena::new();
        let first = arena.intern_latin1(b"abc");
        let second = arena.intern_utf16(&[0x0100, 0x0101]);
        let hash = arena.hash_of(first);
        assert_ne!(hash, 0);
        assert_eq!(arena.get(first).map(|data| data.hash), Some(hash));
        assert_eq!(arena.hash_of(first), hash);
        let second_hash = arena.hash_of(second);
        assert_ne!(second_hash, 0);
        assert_ne!(hash, second_hash);
        let rope = arena.rope(first, second);
        let rope_hash = arena.hash_of(rope);
        assert_ne!(rope_hash, 0);
        assert_eq!(arena.hash_of(rope), rope_hash);
        arena.flatten(rope);
        assert_eq!(arena.hash_of(rope), rope_hash);
        assert_ne!(arena.hash_of(StringId::EMPTY), 0);
    }

    #[test]
    fn try_rope_rejects_lengths_past_the_cap() {
        let mut arena = StringArena::new();
        let mut id = arena.intern_latin1(b"aa");
        for _ in 0..27 {
            id = arena.try_rope(id, id).expect("rope grows");
        }
        assert_eq!(arena.len(id), MAX_STRING_UNITS);
        let error = arena.try_rope(id, id).expect_err("overflow");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }

    #[test]
    fn string_children_report_parent_and_rope_edges() {
        let mut arena = StringArena::new();
        let base = arena.intern_latin1(b"abcdef");
        let cut = arena.slice(base, 1, 2);
        assert_eq!(arena.children(cut), [Some(base), None]);
        let joined = arena.rope(base, cut);
        assert_eq!(arena.children(joined), [Some(base), Some(cut)]);
        assert_eq!(arena.children(base), [None, None]);
        assert_eq!(arena.children(StringId(5)), [None, None]);
    }

    #[test]
    fn text_built_by_appending_flattens_in_linear_memory() {
        let mut arena = StringArena::new();
        let mut text = arena.intern_latin1(b"start");
        for index in 0..20_000u32 {
            let piece = StringId(1 + 97 + index % 26);
            text = arena.rope(text, piece);
        }
        let ropes = arena.live_bytes();
        assert!(ropes >= 20_000 * size_of::<JsStringData>());
        let units = arena.code_units(text);
        arena.flatten(text);
        assert!(arena.live_bytes() <= ropes + 20_005);
        assert_eq!(arena.code_units(text), units);
        assert_eq!((units.len(), units[5], units[30]), (20_005, 97, 122));
        assert_eq!(arena.as_latin1(text).map(<[u8]>::len), Some(20_005));
    }

    #[test]
    fn doubled_ropes_keep_their_order() {
        let mut arena = StringArena::new();
        let ab = arena.intern_latin1(b"ab");
        let twice = arena.rope(ab, ab);
        let tail = arena.rope(twice, StringId(1 + 99));
        let nested = arena.rope(tail, tail);
        let whole = arena.rope(twice, nested);
        let expected = "ababababcababc";
        assert_eq!(arena.to_rust_string_lossy(whole), expected);
        arena.flatten(whole);
        assert_eq!(arena.to_rust_string_lossy(whole), expected);
        assert_eq!(arena.children(nested), [Some(tail), Some(tail)]);
    }

    #[test]
    fn live_bytes_tracks_payloads_through_flatten_and_sweep() {
        use crate::gc::collect;
        use crate::heap::Heap;
        use crate::host::NoopHostHooks;
        use crate::value::Value;

        let mut heap = Heap::new();
        let kept = heap.alloc_latin1(b"keep");
        let big = heap.alloc_latin1(&vec![b'x'; 30_000]);
        heap.roots.push(Value::from_string(kept));
        heap.roots.push(Value::from_string(big));
        let rope = heap.strings.rope(kept, big);
        heap.strings.flatten(rope);
        assert_eq!(heap.strings.live_bytes(), 4 + 30_000 + 30_004);
        assert_eq!(heap.live_bytes(), heap.strings.live_bytes());
        while heap.roots.pop().is_some() {}
        let mut hooks = NoopHostHooks;
        collect(&mut heap, &[], &mut hooks);
        assert!(heap.strings.get(big).is_none());
        assert_eq!(heap.strings.live_bytes(), 0);
        assert_eq!(heap.live_bytes(), 0);
    }
}
