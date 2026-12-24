// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! JavaScript strings: static ASCII, Latin-1, UTF-16, slices, ropes, and cached hashes.

use rustc_hash::FxHashMap;
use smallvec::{SmallVec, smallvec};
use std::sync::Arc;

use crate::error::{ErrorKind, JsError};
use crate::heap::Arena;
use crate::value::StringId;

pub(crate) use build::TextBuilder;
pub(crate) use text::EvalSource;
pub(crate) use text::Text;
pub use ascii::AsciiText;
pub(crate) use ascii::SHORT as SHORT_ASCII;

mod ascii;
mod build;
mod key;
mod literal;
mod short_cache;
mod text;
mod view;
pub(crate) use view::TextView;

/// Maximum combined UTF-16 length of one rope allocation.
pub(crate) const MAX_STRING_UNITS: u32 = 1 << 28;

pub(crate) fn push_units<T: Copy>(out: &mut Vec<T>, units: &[T]) -> Result<(), JsError> {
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
    /// ASCII code units stored as UTF-8 so regex can borrow a `&str`.
    Ascii(AsciiText),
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
    },
}

impl StringKind {
    /// Returns the number of UTF-16 code units.
    pub fn len(&self) -> u32 {
        match self {
            Self::Ascii(text) => text.len() as u32,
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
    traits: key::Traits,
}

impl JsStringData {
    /// The strings that this one is made of, which have to live as long as it does.
    /// Flattening it lets go of them.
    pub(crate) fn children(&self) -> [Option<StringId>; 2] {
        match self.kind {
            StringKind::Slice { parent, .. } if parent != StringId::EMPTY => [Some(parent), None],
            StringKind::Rope { left, right, .. } => [Some(left), Some(right)],
            StringKind::Slice { .. }
            | StringKind::Ascii(_)
            | StringKind::Latin1(_)
            | StringKind::Utf16(_) => [None; 2],
        }
    }
}

enum Pending {
    None,
    Slice,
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
    /// Shared `Arc<str>` buffers stay off `StringKind` so its drop glue stays trivial and hot
    /// sweep closures keep inlining; promoted strings address slots here via `Slice { EMPTY }`.
    pub(super) shared: Vec<Option<Arc<str>>>,
    view: view::ViewCache,
    /// The string of each literal by the hash of its text. It keeps no string alive, so an id
    /// can be that of another string by now, and its text has to be compared.
    literals: FxHashMap<u32, StringId>,
    short_cache: short_cache::ShortCacheSlot,
    /// See `Heap::call_limit`. It is here because strings are created without the heap, and some
    /// programs create nothing else.
    pub(crate) call_limit: usize,
}

impl crate::heap::arena::BufferBytes for JsStringData {
    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
        payload_bytes(&self.kind)
    }
}
impl StringArena {
    /// Creates an empty string arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns total live payload bytes held by dynamic strings.
    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
        self.dynamic.buffer_bytes()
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

    fn get_mut(&mut self, id: StringId) -> Option<crate::heap::ArenaMut<'_, JsStringData>> {
        let raw = Self::raw(id)?;
        self.dynamic.get_raw_mut(raw)
    }

    fn alloc(&mut self, kind: StringKind) -> StringId {
        let ascii = self.kind_ascii(&kind);
        self.alloc_with_ascii(kind, ascii)
    }

    fn alloc_with_ascii(&mut self, kind: StringKind, ascii: bool) -> StringId {
        self.alloc_with_traits(kind, key::Traits::new(ascii))
    }

    fn alloc_with_traits(&mut self, kind: StringKind, traits: key::Traits) -> StringId {
        let bytes = payload_bytes(&kind);
        let raw = self.dynamic.alloc_raw_with_bytes(
            JsStringData {
                hash: 0,
                kind,
                traits,
            },
            bytes,
        );
        if self.dynamic.has_grown() {
            self.call_limit = 0;
        }
        Self::id_from_raw(raw)
    }

    fn kind_ascii(&self, kind: &StringKind) -> bool {
        match kind {
            StringKind::Ascii(_) => true,
            StringKind::Latin1(bytes) => bytes.is_ascii(),
            StringKind::Utf16(_) => false,
            StringKind::Slice { parent, .. } => self.is_ascii_root(*parent),
            StringKind::Rope { left, right, .. } => {
                self.is_ascii_root(*left) && self.is_ascii_root(*right)
            }
        }
    }

    fn is_ascii_root(&self, id: StringId) -> bool {
        if !id.is_gc_managed() {
            return true;
        }
        self.get(id).is_some_and(|data| data.traits.is_ascii())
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
        let Some(data) = self.get(id) else {
            return false;
        };
        match &data.kind {
            StringKind::Utf16(_) => true,
            StringKind::Slice { parent, .. } => self.is_utf16(*parent),
            StringKind::Rope { .. } => data.traits.is_wide(),
            StringKind::Ascii(_) | StringKind::Latin1(_) => false,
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
        if let Some(text) = AsciiText::short(bytes) {
            return self.alloc_with_ascii(StringKind::Ascii(text), true);
        }
        self.alloc_latin1(bytes.to_vec())
    }

    /// Interns bytes that the caller already knows are ASCII, skipping the
    /// high-bit scan on short formatted numbers and templates.
    pub fn intern_ascii(&mut self, bytes: &[u8]) -> StringId {
        if bytes.is_empty() {
            return StringId::EMPTY;
        }
        if bytes.len() == 1 {
            debug_assert!(bytes[0] < 128);
            return StringId(u32::from(bytes[0]) + 1);
        }
        if let Some(text) = AsciiText::short_ascii(bytes) {
            return self.alloc_with_ascii(StringKind::Ascii(text), true);
        }
        self.alloc_latin1(bytes.to_vec())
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
            return self.alloc_latin1(units.iter().map(|&unit| unit as u8).collect());
        }
        self.alloc(StringKind::Utf16(units.to_vec().into_boxed_slice()))
    }

    /// Interns a Rust UTF-8 string, preserving Latin-1 when every scalar fits.
    pub fn intern_str(&mut self, text: &str) -> StringId {
        if text.is_empty() {
            return StringId::EMPTY;
        }
        if text.is_ascii() {
            let bytes = text.as_bytes();
            if bytes.len() == 1 {
                return StringId(u32::from(bytes[0]) + 1);
            }
            return self.alloc(StringKind::Ascii(text.into()));
        }
        if let Some(bytes) = latin1_from_str(text) {
            return self.intern_latin1(&bytes);
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        self.alloc(StringKind::Utf16(units.into_boxed_slice()))
    }

    /// Interns pure ASCII text directly without re-scanning or allocating a temporary Vec.
    /// Empty and single-byte strings still resolve to their preallocated static ids.
    #[inline]
    pub(crate) fn intern_ascii_str(&mut self, text: &str) -> StringId {
        debug_assert!(text.is_ascii());
        let bytes = text.as_bytes();
        if bytes.is_empty() {
            return StringId::EMPTY;
        }
        if bytes.len() == 1 {
            return StringId(u32::from(bytes[0]) + 1);
        }
        self.alloc_with_ascii(StringKind::Ascii(AsciiText::from_ascii(text)), true)
    }

    /// Creates a slice view of `parent`, clamping ranges to the parent length.
    /// Slice views compose onto one root. A Latin-1 view smaller than 64 units
    /// or 1/16 of a root longer than 64 units copies out, so a small slice keeps
    /// a large parent alive within that bound; UTF-16 roots always keep a view.
    #[inline]
    pub fn slice(&mut self, parent: StringId, start: u32, len: u32) -> StringId {
        if len == 1 {
            if let Some(id) = self.ascii_char(parent, start) {
                return id;
            }
            if matches!(self.pending_of(parent), Pending::Rope(..)) {
                let unit = self.unit_at(parent, start);
                return unit.map_or(StringId::EMPTY, |unit| self.unit_text(unit));
            }
        }
        if let Some(data) = self.get(parent)
            && !matches!(
                data.kind,
                StringKind::Slice { .. } | StringKind::Rope { .. }
            )
        {
            let parent_len = data.kind.len();
            if start < parent_len && len > 0 {
                let clamped = len.min(parent_len - start);
                let small = !matches!(data.kind, StringKind::Utf16(_))
                    && parent_len > 64
                    && (clamped < 64 || (clamped as usize) * 16 < parent_len as usize);
                if !small && !(start == 0 && clamped == parent_len) {
                    let ascii = data.traits.is_ascii();
                    let kind = StringKind::Slice {
                        parent,
                        start,
                        len: clamped,
                    };
                    return self.alloc_with_ascii(kind, ascii);
                }
            }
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
        let parent_len = parent_data.kind.len();
        if start >= parent_len || len == 0 {
            return StringId::EMPTY;
        }
        let clamped = len.min(parent_len - start);
        if start == 0 && clamped == parent_len {
            return parent;
        }
        let flat = match &parent_data.kind {
            StringKind::Slice { .. } | StringKind::Rope { .. } => None,
            kind => {
                let small = copy_small
                    && !matches!(kind, StringKind::Utf16(_))
                    && parent_len > 64
                    && (clamped < 64 || (clamped as usize) * 16 < parent_len as usize);
                if small
                    && clamped == 1
                    && let Some(id) = self.single_ascii_id(kind, start as usize)
                {
                    return id;
                }
                let copied = if small {
                    let begin = start as usize;
                    let end = begin.saturating_add(clamped as usize);
                    match kind {
                        StringKind::Ascii(text) => text
                            .get(begin..end)
                            .map(|sliced| StringKind::Ascii(sliced.into())),
                        StringKind::Latin1(bytes) => bytes
                            .get(begin..end)
                            .map(|sliced| StringKind::Latin1(sliced.to_vec().into_boxed_slice())),
                        _ => None,
                    }
                } else {
                    None
                };
                Some((parent_data.traits.is_ascii(), copied))
            }
        };
        if let Some((ascii, copied)) = flat {
            if let Some(kind) = copied {
                return self.alloc_with_ascii(kind, ascii);
            }
            let kind = StringKind::Slice {
                parent,
                start,
                len: clamped,
            };
            return self.alloc_with_ascii(kind, ascii);
        }
        let mut root = parent;
        let mut composed_start = start;
        let mut flatten = false;
        loop {
            let step = match self.get(root).map(|data| &data.kind) {
                Some(StringKind::Slice {
                    parent: root_parent,
                    start: root_start,
                    ..
                }) if *root_parent != StringId::EMPTY => Some((*root_parent, *root_start)),
                Some(StringKind::Rope { .. }) => {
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
        let Some(data) = self.get(root) else {
            return StringId::EMPTY;
        };
        let root_len = data.kind.len();
        let root_ascii = data.traits.is_ascii();
        let small = copy_small
            && !matches!(data.kind, StringKind::Utf16(_))
            && root_len > 64
            && (clamped < 64 || (clamped as usize) * 16 < root_len as usize);
        if small
            && clamped == 1
            && let Some(id) = self.single_ascii_id(&data.kind, composed_start as usize)
        {
            return id;
        }
        let copied = if small {
            let begin = composed_start as usize;
            let end = begin.saturating_add(clamped as usize);
            match &data.kind {
                StringKind::Ascii(text) => text
                    .get(begin..end)
                    .map(|sliced| StringKind::Ascii(sliced.into())),
                StringKind::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                    self.shared_slice(*start, begin, end)
                }
                StringKind::Latin1(bytes) => bytes
                    .get(begin..end)
                    .map(|sliced| StringKind::Latin1(sliced.to_vec().into_boxed_slice())),
                _ => None,
            }
        } else {
            None
        };
        if let Some(kind) = copied {
            let ascii = matches!(kind, StringKind::Ascii(_)) || root_ascii;
            return self.alloc_with_ascii(kind, ascii);
        }
        let kind = StringKind::Slice {
            parent: root,
            start: composed_start,
            len: clamped,
        };
        self.alloc_with_ascii(kind, root_ascii)
    }

    /// Resolves `id` to its flat root, the root offset, and the view length.
    pub fn resolve_flat(&mut self, id: StringId) -> (StringId, u32, u32) {
        if !id.is_gc_managed() {
            return (id, 0, self.len(id));
        }
        let outer_len = self.len(id);
        let mut root = id;
        let mut offset = 0u32;
        loop {
            let step = match self.get(root).map(|data| &data.kind) {
                Some(StringKind::Slice { parent, start, .. }) if *parent != StringId::EMPTY => {
                    Some((*parent, *start))
                }
                Some(StringKind::Rope { .. }) => {
                    self.flatten(root);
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
        (root, offset, outer_len)
    }

    fn alloc_rope(&mut self, left: StringId, right: StringId, len: u32) -> StringId {
        let is_utf16 = self.is_utf16(left) || self.is_utf16(right);
        let ascii = self.is_ascii_root(left) && self.is_ascii_root(right);
        let traits = key::Traits::new(ascii).with_wide(is_utf16);
        self.alloc_with_traits(StringKind::Rope { left, right, len }, traits)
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
            Some(StringKind::Slice { parent, .. }) if *parent != StringId::EMPTY => Pending::Slice,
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
        let kind = self.flat_kind(id);
        self.replace_kind(id, kind);
    }

    fn replace_kind(&mut self, id: StringId, kind: StringKind) {
        let ascii = self.kind_ascii(&kind);
        if let Some(mut data) = self.get_mut(id) {
            data.kind = kind;
            data.hash = 0;
            data.traits = data.traits.with_ascii(ascii);
        }
    }

    pub(crate) fn code_unit_at(&self, id: StringId, index: u32) -> Option<u16> {
        self.find_unit(id, index, u32::MAX).unwrap_or(None)
    }

    /// Reads one unit of a string that a script indexes. Text built by appending is a chain with
    /// a link for each piece, and a loop over it would otherwise follow that chain every time.
    pub(crate) fn code_unit_for_index(&mut self, id: StringId, index: u32) -> Option<u16> {
        const DEEP: u32 = 24;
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
                StringKind::Ascii(text) => {
                    let unit = text.as_bytes().get(index as usize);
                    return Some(unit.copied().map(u16::from));
                }
                StringKind::Latin1(bytes) => {
                    return Some(bytes.get(index as usize).copied().map(u16::from));
                }
                StringKind::Utf16(units) => return Some(units.get(index as usize).copied()),
                StringKind::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                    return Some(self.shared_unit(*start, index));
                }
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
        let first = self.code_unit_for_index(id, index)?;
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
        let mut stack: SmallVec<[Piece; 16]> = smallvec![Piece::Text(id)];
        while let Some(piece) = stack.pop() {
            let current = match piece {
                Piece::Text(current) => current,
                Piece::Repeat(start) => {
                    out.extend_from_within(start..);
                    continue;
                }
            };
            if !current.is_gc_managed() {
                // Text built by appending has a piece for every character, so a vector for each
                // piece would be an allocation per character.
                let bytes = Self::static_latin1(current).unwrap_or(&[]);
                out.extend(bytes.iter().map(|&byte| u16::from(byte)));
                continue;
            }
            let Some(data) = self.get(current) else {
                continue;
            };
            match &data.kind {
                StringKind::Ascii(text) => {
                    out.extend(text.as_bytes().iter().map(|&byte| u16::from(byte)));
                }
                StringKind::Latin1(bytes) => {
                    out.extend(bytes.iter().map(|&byte| u16::from(byte)));
                }
                StringKind::Utf16(units) => out.extend_from_slice(units),
                StringKind::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                    self.append_shared(&mut out, *start, 0, u32::MAX);
                }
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
            out.extend_from_slice(clip(&units, start, len));
            return;
        }
        match self.get(parent).map(|data| &data.kind) {
            // A short piece of a long text must not cost a pass over the whole text.
            // Parsers cut every token out of their source like this.
            Some(StringKind::Ascii(text)) => {
                let bytes = text.as_bytes();
                let begin = (start as usize).min(bytes.len());
                let end = begin.saturating_add(len as usize).min(bytes.len());
                out.extend(bytes[begin..end].iter().map(|&byte| u16::from(byte)));
            }
            Some(StringKind::Slice {
                parent,
                start: slot,
                ..
            }) if *parent == StringId::EMPTY => {
                self.append_shared(out, *slot, start, len);
            }
            Some(StringKind::Latin1(bytes)) => {
                out.extend(clip(bytes, start, len).iter().map(|&byte| u16::from(byte)));
            }
            Some(StringKind::Utf16(units)) => out.extend_from_slice(clip(units, start, len)),
            _ => {
                let units = self.code_units(parent);
                out.extend_from_slice(clip(&units, start, len));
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
        if self.is_ascii(id)
            && let Some(Ok(text)) = self.latin1_bytes(id).map(String::from_utf8)
        {
            return text;
        }
        String::from_utf16_lossy(&self.code_units(id))
    }

    /// Flattens `id` and returns its Latin-1 bytes when the string fits Latin-1.
    pub fn as_latin1(&mut self, id: StringId) -> Option<&[u8]> {
        if !id.is_gc_managed() {
            return Self::static_latin1(id);
        }
        self.flatten(id);
        match self.get(id).map(|data| &data.kind) {
            Some(StringKind::Ascii(text)) => Some(text.as_bytes()),
            Some(StringKind::Slice { parent, start, .. }) if *parent == StringId::EMPTY => {
                self.shared_text(*start).map(str::as_bytes)
            }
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
            StringKind::Ascii(text) => hash_latin1(text.as_bytes()),
            StringKind::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                hash_latin1(self.shared_text(*start).map_or(&[][..], str::as_bytes))
            }
            StringKind::Latin1(bytes) => hash_latin1(bytes),
            StringKind::Utf16(units) => hash_units(units),
            StringKind::Slice { .. } | StringKind::Rope { .. } => {
                self.flatten(id);
                return self.hash_of(id);
            }
        };
        if let Some(mut data) = self.get_mut(id) {
            data.hash = hash;
        }
        hash
    }

    #[cfg(test)]
    pub(crate) fn children(&self, id: StringId) -> [Option<StringId>; 2] {
        self.get(id).map_or([None; 2], JsStringData::children)
    }

    #[cfg(test)]
    pub(crate) fn free_dynamic(&mut self, id: StringId) {
        if let Some(raw) = Self::raw(id) {
            if let Some(StringKind::Slice {
                parent: StringId::EMPTY,
                start,
                ..
            }) = self.dynamic.free_raw(raw).map(|data| data.kind)
            {
                text::free_shared(&mut self.shared, start, &mut drop);
            }
            self.prune_short_cache();
            self.view = view::ViewCache::default();
        }
    }

    #[cfg(test)]
    pub(crate) fn iter_dynamic(&self) -> impl Iterator<Item = (StringId, &JsStringData)> {
        self.dynamic
            .iter_live()
            .map(|(raw, data)| (Self::id_from_raw(raw), data))
    }

    /// Returns the text of `id` when the running collection has not seen it yet. Its parts are
    /// strings too, and have to be kept for as long as it refers to them.
    #[inline]
    pub(crate) fn settle(&mut self, id: StringId) -> Option<&JsStringData> {
        self.dynamic.settle(Self::raw(id)?)
    }

    #[inline(always)]
    pub(crate) fn is_settled(&self, id: StringId) -> bool {
        Self::raw(id).is_none_or(|raw| self.dynamic.is_clean(raw))
    }

    #[cfg(test)]
    pub(crate) fn is_old(&self, id: StringId) -> bool {
        Self::raw(id).is_none_or(|raw| self.dynamic.is_old(raw))
    }

    pub(crate) fn sweep(&mut self, full: bool, mut outlived: impl FnMut(Arc<str>)) -> usize {
        let freed = if self.shared.is_empty() {
            self.dynamic.sweep(full, drop)
        } else {
            self.sweep_shared(full, &mut outlived)
        };
        if freed > 0 {
            self.prune_short_cache();
        }
        if full {
            self.forget_freed_literals();
        }
        if self.get(self.view.id()).is_none() {
            self.view = view::ViewCache::default();
        }
        freed
    }
}

fn payload_bytes(kind: &StringKind) -> usize {
    match kind {
        StringKind::Ascii(text) => text.len(),
        StringKind::Latin1(bytes) => bytes.len(),
        StringKind::Utf16(units) => units.len() * 2,
        // Appending in a loop allocates only these. Left uncounted, they fill the memory
        // before anything asks for a collection.
        StringKind::Slice { parent, len, .. } if *parent == StringId::EMPTY => *len as usize,
        StringKind::Slice { .. } | StringKind::Rope { .. } => size_of::<JsStringData>(),
    }
}

fn clip<T>(units: &[T], start: u32, len: u32) -> &[T] {
    let begin = (start as usize).min(units.len());
    let end = begin.saturating_add(len as usize).min(units.len());
    &units[begin..end]
}

fn kind_from_units(units: &[u16]) -> StringKind {
    if units.iter().all(|&unit| unit <= 0xFF) {
        return build::latin1_kind(units.iter().map(|&unit| unit as u8).collect());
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
mod tests;
