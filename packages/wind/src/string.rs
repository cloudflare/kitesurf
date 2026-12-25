// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! JavaScript strings: static ASCII, Latin-1, UTF-16, slices, ropes, and cached hashes.

use rustc_hash::FxHashMap;
use smallvec::{SmallVec, smallvec};

use crate::compiler::bytecode::SourceText;
use crate::error::{ErrorKind, JsError};
use crate::heap::Arena;
use crate::value::StringId;

pub(crate) use build::{TextBuilder, copy_slice_no_bulk, copy_up_to_8};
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
mod wide;
pub(crate) use wide::{WIDE_PARENT, WideSlice};
pub(crate) use view::{AsciiSlice, TextView};

/// Maximum combined UTF-16 length of one rope allocation.
pub(crate) const MAX_STRING_UNITS: u32 = 1 << 28;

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
/// Total pre-allocated static string ids (`0` is empty, `1..=128` are ASCII bytes).
pub const STATIC_STRING_COUNT: u32 = 129;
/// Non-GC parent id marking a `Slice` slot that owns an entry in `StringArena::buffers`.
/// Static strings never own slices, so `StringId(1)` cannot collide with any real parent.
pub(crate) const BUFFER_PARENT: StringId = StringId(1);
const STATIC_LAST_ID: u32 = 128;
pub(crate) const DYNAMIC_ID_OFFSET: u32 = 128;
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
    #[inline(always)]
    pub(crate) fn is_ascii(&self) -> bool {
        self.traits.is_ascii()
    }

    /// The strings that this one is made of, which have to live as long as it does.
    /// Flattening it lets go of them.
    pub(crate) fn children(&self) -> [Option<StringId>; 2] {
        match self.kind {
            StringKind::Slice { parent, .. } if parent.is_gc_managed() => [Some(parent), None],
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
    pub(super) compound: crate::heap::bits::BitSet,
    /// Shared `SourceText` buffers stay off `StringKind` so its drop glue stays trivial and hot
    /// sweep closures keep inlining; promoted strings address slots here via `Slice { EMPTY }`.
    pub(super) shared: Vec<Option<SourceText>>,
    /// Growable tail-append buffers stay off `StringKind` so its drop glue stays trivial and
    /// sweeps keep inlining; roots address slots here via `Slice { BUFFER_PARENT }`.
    pub(super) buffers: Vec<Option<Vec<u8>>>,
    pub(super) buffer_free: Vec<u32>,
    pub(super) wide: Option<Box<wide::WideStore>>,
    view: view::ViewCache,
    /// The string of each literal by the hash of its text. It keeps no string alive, so an id
    /// can be that of another string by now, and its text has to be compared.
    literals: FxHashMap<u32, StringId>,
    short_cache: short_cache::ShortCacheSlot,
    last_indexed_rope: (StringId, u32),
    pub(super) tail_unique: (StringId, u32),
    pub(super) scratch: Vec<u8>,
    /// See `Heap::call_limit`. It is here because strings are created without the heap, and some
    /// programs create nothing else.
    pub(crate) call_limit: usize,
    pub(crate) unswept: Option<Box<crate::heap::arena::ArenaSweep>>,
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
        self.dynamic
            .buffer_bytes_with_pending(self.unswept.as_ref().map_or(0, |s| s.free_pending))
    }

    #[inline]
    pub(super) fn raw(id: StringId) -> Option<u32> {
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
        let has_children = kind.has_children();
        let bytes = payload_bytes(&kind);
        let has_fallback = self.unswept.is_some();
        let unswept = &mut self.unswept;
        let raw = self.dynamic.alloc_with_fallback(
            JsStringData {
                hash: 0,
                kind,
                traits,
            },
            bytes,
            has_fallback,
            |dynamic| {
                if let Some(sweep) = unswept.as_deref_mut() {
                    dynamic.make_room(sweep, drop);
                }
            },
        );
        if self.compound.contains(raw) != has_children {
            self.note_compound(raw, has_children);
        }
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
            StringKind::Slice { parent, .. } => {
                *parent != WIDE_PARENT && self.is_ascii_root(*parent)
            }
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
            StringKind::Slice { parent, .. } => {
                *parent == WIDE_PARENT || (parent.is_gc_managed() && self.is_utf16(*parent))
            }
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
        match core::str::from_utf8(bytes) {
            Ok(text) => self.alloc_with_ascii(StringKind::Ascii(AsciiText::from_ascii(text)), true),
            Err(_) => self.alloc_latin1(bytes.to_vec()),
        }
    }

    /// Interns bytes already proven ASCII without UTF-8 validation.
    /// Stores 15+ byte strings as ASCII-tagged `Latin1` so `from_utf8` stays off the hot path.
    #[inline]
    pub(crate) fn intern_known_ascii(&mut self, bytes: &[u8]) -> StringId {
        debug_assert!(bytes.is_ascii());
        if bytes.is_empty() {
            return StringId::EMPTY;
        }
        if bytes.len() == 1 {
            return StringId(u32::from(bytes[0]) + 1);
        }
        if let Some(text) = AsciiText::short_ascii(bytes) {
            return self.alloc_with_ascii(StringKind::Ascii(text), true);
        }
        self.alloc_with_ascii(StringKind::Latin1(bytes.to_vec().into_boxed_slice()), true)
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
        if let Some(id) = self.fast_flat_slice(parent, start, len) {
            return id;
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
                }) if root_parent.is_gc_managed() => Some((*root_parent, *root_start)),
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
                StringKind::Slice { parent, start, .. } if *parent == BUFFER_PARENT => {
                    self.buffer_slice(*start, begin, end)
                }
                StringKind::Slice { parent, start, .. } if *parent == WIDE_PARENT => {
                    self.wide_slice(*start, begin, end)
                }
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
                Some(StringKind::Slice { parent, start, .. }) if parent.is_gc_managed() => {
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
            Some(StringKind::Slice { parent, .. }) if parent.is_gc_managed() => Pending::Slice,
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
        let kind = match self.latin1_bytes(id) {
            Some(bytes) => build::latin1_kind(bytes),
            None => {
                let units = self.code_units(id);
                self.flat_wide_or_utf16(&units)
            }
        };
        self.replace_kind(id, kind);
    }

    fn replace_kind(&mut self, id: StringId, kind: StringKind) {
        let ascii = self.kind_ascii(&kind);
        let flat_has_children = kind.has_children();
        if let Some(mut data) = self.get_mut(id) {
            data.kind = kind;
            data.hash = 0;
            data.traits = data.traits.with_ascii(ascii);
        }
        if !self.compound.is_empty()
            && !flat_has_children
            && let Some(raw) = Self::raw(id)
        {
            self.compound.remove(raw);
        }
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
                StringKind::Slice { parent, start, .. } if *parent == BUFFER_PARENT => {
                    self.append_buffer(&mut out, *start, 0, u32::MAX);
                }
                StringKind::Slice { parent, start, .. } if *parent == WIDE_PARENT => {
                    self.append_wide(&mut out, *start, 0, u32::MAX);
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
            Some(StringKind::Slice {
                parent,
                start: slot,
                ..
            }) if *parent == BUFFER_PARENT => {
                self.append_buffer(out, *slot, start, len);
            }
            Some(StringKind::Utf16(units)) => out.extend_from_slice(clip(units, start, len)),
            Some(StringKind::Slice {
                parent,
                start: slot,
                ..
            }) if *parent == WIDE_PARENT => {
                self.append_wide(out, *slot, start, len);
            }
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
    #[optimize(size)]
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
            Some(StringKind::Slice { parent, start, .. }) if *parent == BUFFER_PARENT => {
                self.buffer_bytes(*start)
            }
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
            StringKind::Slice { parent, start, .. } if *parent == BUFFER_PARENT => {
                hash_latin1(self.buffer_bytes(*start).unwrap_or(&[]))
            }
            StringKind::Utf16(units) => hash_units(units),
            StringKind::Slice { parent, start, .. } if *parent == WIDE_PARENT => {
                self.wide_hash(*start)
            }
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
            if !self.compound.is_empty() {
                self.compound.remove(raw);
            }
            if let Some(StringKind::Slice { parent, start, .. }) =
                self.dynamic.free_raw(raw).map(|data| data.kind)
            {
                if parent == StringId::EMPTY {
                    text::free_shared(&mut self.shared, start, &mut drop);
                } else if parent == BUFFER_PARENT {
                    text::free_buffer(&mut self.buffers, &mut self.buffer_free, start);
                } else if parent == WIDE_PARENT {
                    wide::free_wide_blocks(&mut self.wide, start);
                }
            }
            self.prune_short_cache();
            self.view = view::ViewCache::default();
            if self.tail_unique.0 == id {
                self.tail_unique = (StringId::EMPTY, 0);
            }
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

    pub(crate) fn sweep(&mut self, full: bool, mut outlived: impl FnMut(SourceText)) -> usize {
        let freed = if self.shared.is_empty() && self.buffers.is_empty() && self.wide.is_none() {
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
        if full || self.get(self.view.id()).is_none() {
            self.view = view::ViewCache::default();
        }
        if self.get(self.last_indexed_rope.0).is_none() {
            self.last_indexed_rope = (StringId::EMPTY, 0);
        }
        if self.get(self.tail_unique.0).is_none() {
            self.tail_unique = (StringId::EMPTY, 0);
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
        StringKind::Slice { parent, len, .. } if !parent.is_gc_managed() => *len as usize,
        StringKind::Slice { .. } | StringKind::Rope { .. } => size_of::<JsStringData>(),
    }
}

fn clip<T>(units: &[T], start: u32, len: u32) -> &[T] {
    let begin = (start as usize).min(units.len());
    let end = begin.saturating_add(len as usize).min(units.len());
    &units[begin..end]
}

fn static_units(id: StringId) -> Vec<u16> {
    if id.0 == 0 || id.0 > STATIC_LAST_ID {
        return Vec::new();
    }
    vec![(id.0 - 1) as u16]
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
