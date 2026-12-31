// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! JavaScript strings: static ASCII, Latin-1, UTF-16, slices, ropes, and cached hashes.

use alloc::vec;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::collections::FxHashMap;
use smallvec::{SmallVec, smallvec};

use crate::compiler::bytecode::SourceText;
use crate::error::{ErrorKind, JsError};
use crate::heap::Arena;
use crate::value::StringId;

pub(crate) use build::{TextBuilder, copy_slice_no_bulk, copy_up_to_8};
pub(crate) use text::{ChunkCursor, EvalSource};
pub(crate) use text::Text;
pub use ascii::JsStringData;
pub(crate) use ascii::SHORT as SHORT_ASCII;

mod ascii;
mod build;
mod key;
mod literal;
mod short_cache;
mod text;
mod text_places;
mod view;
mod wide;
pub(crate) use wide::{WIDE_PARENT, WideSlice};
pub(crate) use text_places::MAX_CACHED_SHAPE;
#[cfg(test)]
pub(crate) use text_places::TextPlaceSlot;
pub(crate) use view::{AsciiSlice, TextView, VIEW_CACHED_LEN};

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
/// Non-GC parent id marking a `Slice` slot that owns an entry in `StringArena::buffers`.
/// Static strings never own slices, so `StringId(1)` cannot collide with any real parent.
pub(crate) const BUFFER_PARENT: StringId = StringId(1);
const STATIC_LAST_ID: u32 = 128;
pub(crate) const DYNAMIC_ID_OFFSET: u32 = 128;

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
#[derive(Clone, Debug)]
pub struct StringArena {
    pub(crate) dynamic: Arena<JsStringData>,
    pub(super) compound: crate::heap::bits::BitSet,
    /// Shared `SourceText` buffers stay off `JsStringData` so its drop glue stays trivial and hot
    /// sweep closures keep inlining; promoted strings address slots here via `Slice { EMPTY }`.
    pub(super) shared: view::SharedSlots,
    /// Growable tail-append buffers stay off `JsStringData` so its drop glue stays trivial and
    /// sweeps keep inlining; roots address slots here via `Slice { BUFFER_PARENT }`.
    pub(super) buffers: Vec<Option<Vec<u8>>>,
    pub(super) buffer_free: Vec<u32>,
    pub(super) wide: Option<Box<wide::WideStore>>,
    view: view::ViewCache,
    /// The string of each literal by the hash of its text. It keeps no string alive, so an id
    /// can be that of another string by now, and its text has to be compared.
    literals: FxHashMap<u32, StringId>,
    short_cache: short_cache::ShortCacheSlot,
    pub(crate) text_places: text_places::TextPlaceSlot,
    last_indexed_rope: (StringId, u32),
    pub(super) tail_unique: (StringId, u32),
    pub(super) scratch: Vec<u8>,
    /// See `Heap::call_limit`. It is here because strings are created without the heap, and some
    /// programs create nothing else.
    pub(crate) call_limit: usize,
    pub(crate) unswept: Option<Box<crate::heap::arena::ArenaSweep>>,
    /// Optional per-arena cap on single-string UTF-16 units (`0` means `MAX_STRING_UNITS`).
    max_string_units: u32,
    pub(super) seed: u64,
    /// Test-only cap on materialized string bytes (`0` means unbounded).
    #[cfg(test)]
    max_total_bytes: usize,
}

impl Default for StringArena {
    fn default() -> Self {
        Self::new()
    }
}

impl crate::heap::arena::BufferBytes for JsStringData {
    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
        self.payload_bytes()
    }
}
impl StringArena {
    /// Creates an empty string arena keyed by the instance hash seed.
    /// Preinit snapshots use `with_seed(0)` instead so build-time init never reads the seed.
    pub fn new() -> Self {
        Self::with_seed(crate::hash::seed())
    }

    /// Creates an empty string arena keyed by `seed` (`0` for build-time preinit snapshots).
    /// Avoids reading the runtime hash seed until `set_seed` runs during realm re-keying.
    pub(crate) fn with_seed(seed: u64) -> Self {
        Self {
            dynamic: Arena::default(),
            compound: crate::heap::bits::BitSet::default(),
            shared: view::SharedSlots::default(),
            buffers: Vec::new(),
            buffer_free: Vec::new(),
            wide: None,
            view: view::ViewCache::default(),
            literals: FxHashMap::default(),
            short_cache: short_cache::ShortCacheSlot::default(),
            text_places: text_places::TextPlaceSlot::default(),
            last_indexed_rope: (StringId::EMPTY, 0),
            tail_unique: (StringId::EMPTY, 0),
            scratch: Vec::new(),
            call_limit: 0,
            unswept: None,
            max_string_units: 0,
            seed,
            #[cfg(test)]
            max_total_bytes: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn seed(&self) -> u64 {
        self.seed
    }

    /// Re-keys string hashes and the literal cache after snapshot load with the runtime seed.
    /// Clears cached string hashes so no pre-rekey hash survives into runtime collections.
    pub(crate) fn set_seed(&mut self, seed: u64) {
        if self.seed == seed {
            return;
        }
        self.seed = seed;
        for raw in 1..self.dynamic.slots_len() {
            if let Some(data) = self.dynamic.slot_mut(raw) {
                data.set_hash(0);
            }
        }
        self.literals.clear();
    }

    /// Returns total live payload bytes held by dynamic strings.
    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
        self.dynamic
            .buffer_bytes_with_pending(self.unswept.as_ref().map_or(0, |s| s.free_pending))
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

    #[inline(always)]
    fn set_compound_bit(&mut self, raw: u32, has_children: bool) {
        if let Some(word) = self.compound.word_mut(raw) {
            let bit = 1u64 << (raw & 63);
            let prev = *word;
            let next = if has_children {
                prev | bit
            } else {
                prev & !bit
            };
            if next != prev {
                *word = next;
            }
        } else if has_children {
            self.note_compound(raw, true);
        }
    }

    #[inline(always)]
    pub(super) fn intern_pair_bytes(&mut self, b0: u8, b1: u8) -> StringId {
        let key = 2u64 | (u64::from(b0) << 8) | (u64::from(b1) << 16);
        self.probe_short_key(key)
            .unwrap_or_else(|| self.intern_short_key_miss(key))
    }

    pub(super) fn alloc_data(&mut self, data: JsStringData) -> StringId {
        let has_children = data.has_children();
        let bytes = data.payload_bytes();
        let has_fallback = self.unswept.is_some();
        let unswept = &mut self.unswept;
        let raw = self
            .dynamic
            .alloc_with_fallback(data, bytes, has_fallback, |dynamic| {
                if let Some(sweep) = unswept.as_deref_mut() {
                    dynamic.make_room(sweep, drop);
                }
            });
        self.set_compound_bit(raw, has_children);
        if self.dynamic.has_grown() {
            self.call_limit = 0;
        }
        Self::id_from_raw(raw)
    }

    #[inline]
    pub(crate) fn alloc_short_data(&mut self, bytes: [u8; SHORT_ASCII], len: u8) -> StringId {
        let data = JsStringData::ascii_short(bytes, len);
        let has_fallback = self.unswept.is_some();
        let unswept = &mut self.unswept;
        let raw =
            self.dynamic
                .alloc_with_fallback(data, usize::from(len), has_fallback, |dynamic| {
                    if let Some(sweep) = unswept.as_deref_mut() {
                        dynamic.make_room(sweep, drop);
                    }
                });
        self.set_compound_bit(raw, false);
        if self.dynamic.has_grown() {
            self.call_limit = 0;
        }
        Self::id_from_raw(raw)
    }

    /// Writes a 2..=12-byte inline ASCII string into a free slot without `Drop` glue.
    /// Empty free lists and `gc_zeal` move `data` into a cold helper instead of dropping inline.
    #[inline(always)]
    pub(crate) fn alloc_short_inline(&mut self, bytes: [u8; SHORT_ASCII], len: u8) -> StringId {
        debug_assert!((2..=SHORT_ASCII).contains(&usize::from(len)));
        let data = JsStringData::ascii_short(bytes, len);
        #[cfg(not(feature = "gc_zeal"))]
        match self
            .dynamic
            .try_alloc_free_with_bytes(data, usize::from(len))
        {
            Ok(raw) => {
                self.set_compound_bit(raw, false);
                Self::id_from_raw(raw)
            }
            Err(data) => self.alloc_short_data_cold(data, len),
        }
        #[cfg(feature = "gc_zeal")]
        self.alloc_short_data_cold(data, len)
    }

    #[cold]
    #[inline(never)]
    fn alloc_short_data_cold(&mut self, data: JsStringData, len: u8) -> StringId {
        let has_fallback = self.unswept.is_some();
        let unswept = &mut self.unswept;
        let raw =
            self.dynamic
                .alloc_with_fallback(data, usize::from(len), has_fallback, |dynamic| {
                    if let Some(sweep) = unswept.as_deref_mut() {
                        dynamic.make_room(sweep, drop);
                    }
                });
        self.set_compound_bit(raw, false);
        if self.dynamic.has_grown() {
            self.call_limit = 0;
        }
        Self::id_from_raw(raw)
    }

    /// Writes a GC-parented ASCII `Slice` into a free slot without `Drop` glue.
    /// Empty free lists and `gc_zeal` move `data` into a cold helper instead of dropping inline.
    #[inline(always)]
    pub(crate) fn alloc_ascii_slice_inline(
        &mut self,
        parent: StringId,
        start: u32,
        len: u32,
    ) -> StringId {
        debug_assert!(parent.is_gc_managed());
        let data = JsStringData::slice(parent, start, len, true, false);
        #[cfg(not(feature = "gc_zeal"))]
        match self
            .dynamic
            .try_alloc_free_with_bytes(data, core::mem::size_of::<JsStringData>())
        {
            Ok(raw) => {
                self.set_compound_bit(raw, true);
                Self::id_from_raw(raw)
            }
            Err(data) => self.alloc_data_cold(data),
        }
        #[cfg(feature = "gc_zeal")]
        self.alloc_data_cold(data)
    }

    /// Writes a boxed Latin-1 string into a free slot without inline `Drop` glue.
    /// Empty free lists and `gc_zeal` route `data` to the cold allocator helper.
    #[inline(always)]
    pub(crate) fn alloc_latin1_inline(
        &mut self,
        bytes: alloc::boxed::Box<[u8]>,
        ascii: bool,
    ) -> StringId {
        let len = bytes.len();
        let data = JsStringData::latin1(bytes, ascii);
        #[cfg(not(feature = "gc_zeal"))]
        match self.dynamic.try_alloc_free_with_bytes(data, len) {
            Ok(raw) => {
                self.set_compound_bit(raw, false);
                Self::id_from_raw(raw)
            }
            Err(data) => self.alloc_data_cold(data),
        }
        #[cfg(feature = "gc_zeal")]
        self.alloc_data_cold(data)
    }

    /// Writes a boxed UTF-16 string into a free slot without inline `Drop` glue.
    /// Empty free lists and `gc_zeal` route `data` to the cold allocator helper.
    #[inline(always)]
    pub(crate) fn alloc_utf16_inline(&mut self, units: alloc::boxed::Box<[u16]>) -> StringId {
        let data = JsStringData::utf16(units);
        let bytes = data.payload_bytes();
        #[cfg(not(feature = "gc_zeal"))]
        match self.dynamic.try_alloc_free_with_bytes(data, bytes) {
            Ok(raw) => {
                self.set_compound_bit(raw, false);
                Self::id_from_raw(raw)
            }
            Err(data) => self.alloc_data_cold(data),
        }
        #[cfg(feature = "gc_zeal")]
        self.alloc_data_cold(data)
    }

    /// Writes a `Rope` node into a free slot so repeated strings avoid heap buffers.
    /// Empty free lists and `gc_zeal` route `data` to the cold allocator helper.
    #[inline(always)]
    pub(crate) fn alloc_rope_inline(
        &mut self,
        left: StringId,
        right: StringId,
        len: u32,
        ascii: bool,
        wide: bool,
    ) -> StringId {
        let data = JsStringData::rope(left, right, len, ascii, wide);
        #[cfg(not(feature = "gc_zeal"))]
        match self
            .dynamic
            .try_alloc_free_with_bytes(data, core::mem::size_of::<JsStringData>())
        {
            Ok(raw) => {
                self.set_compound_bit(raw, true);
                Self::id_from_raw(raw)
            }
            Err(data) => self.alloc_data_cold(data),
        }
        #[cfg(feature = "gc_zeal")]
        self.alloc_data_cold(data)
    }

    #[cold]
    #[inline(never)]
    fn alloc_data_cold(&mut self, data: JsStringData) -> StringId {
        self.alloc_data(data)
    }

    fn is_ascii_root(&self, id: StringId) -> bool {
        if !id.is_gc_managed() {
            return true;
        }
        self.get(id).is_some_and(|data| data.is_ascii())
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
        self.get(id).map(|data| data.len()).unwrap_or(0)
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
        match data {
            JsStringData::Utf16 { .. } => true,
            JsStringData::Slice { parent, .. } => {
                *parent == WIDE_PARENT || (parent.is_gc_managed() && self.is_utf16(*parent))
            }
            JsStringData::Rope { .. } => data.is_wide_flag(),
            JsStringData::AsciiShort { .. }
            | JsStringData::AsciiLong { .. }
            | JsStringData::Latin1 { .. } => false,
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
        if let Some(data) = JsStringData::short(bytes) {
            return self.alloc_data(data);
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
        if let Some(data) = JsStringData::short_ascii(bytes) {
            return self.alloc_data(data);
        }
        match core::str::from_utf8(bytes) {
            Ok(text) => self.alloc_data(JsStringData::from_ascii(text)),
            Err(_) => self.alloc_latin1(bytes.to_vec()),
        }
    }

    /// Interns bytes already proven ASCII without UTF-8 validation.
    /// Stores 13+ byte strings as ASCII-tagged `Latin1` so `from_utf8` stays off the hot path.
    #[inline]
    pub(crate) fn intern_known_ascii(&mut self, bytes: &[u8]) -> StringId {
        debug_assert!(bytes.is_ascii());
        if bytes.is_empty() {
            return StringId::EMPTY;
        }
        if bytes.len() == 1 {
            return StringId(u32::from(bytes[0]) + 1);
        }
        if let Some(data) = JsStringData::short_ascii(bytes) {
            return self.alloc_data(data);
        }
        self.alloc_data(JsStringData::latin1(
            bytes.to_vec().into_boxed_slice(),
            true,
        ))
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
        self.alloc_data(JsStringData::from_ascii(text))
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
        let parent_len = parent_data.len();
        if start >= parent_len || len == 0 {
            return StringId::EMPTY;
        }
        let clamped = len.min(parent_len - start);
        if start == 0 && clamped == parent_len {
            return parent;
        }
        let parent_ascii = parent_data.is_ascii();
        let flat = match parent_data {
            JsStringData::Slice { .. } | JsStringData::Rope { .. } => None,
            data => {
                let small = copy_small
                    && !matches!(data, JsStringData::Utf16 { .. })
                    && parent_len > 64
                    && (clamped < 64 || (clamped as usize) * 16 < parent_len as usize);
                if small
                    && clamped == 1
                    && let Some(id) = self.single_ascii_id(data, start as usize)
                {
                    return id;
                }
                let copied = if small {
                    let begin = start as usize;
                    let end = begin.saturating_add(clamped as usize);
                    match data {
                        data @ (JsStringData::AsciiShort { .. }
                        | JsStringData::AsciiLong { .. }) => data
                            .ascii_str_range(begin..end)
                            .map(JsStringData::from_ascii),
                        JsStringData::Latin1 { bytes, .. } => bytes.get(begin..end).map(|sliced| {
                            JsStringData::latin1(sliced.to_vec().into_boxed_slice(), parent_ascii)
                        }),
                        _ => None,
                    }
                } else {
                    None
                };
                Some((parent_ascii, data.is_wide_flag(), copied))
            }
        };
        if let Some((ascii, wide, copied)) = flat {
            if let Some(data) = copied {
                return self.alloc_data(data);
            }
            let data = JsStringData::slice(parent, start, clamped, ascii, wide);
            return self.alloc_data(data);
        }
        let mut root = parent;
        let mut composed_start = start;
        let mut flatten = false;
        loop {
            let step = match self.get(root) {
                Some(JsStringData::Slice {
                    parent: root_parent,
                    start: root_start,
                    ..
                }) if root_parent.is_gc_managed() => Some((*root_parent, *root_start)),
                Some(JsStringData::Rope { .. }) => {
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
        let Some(root_data) = self.get(root) else {
            return StringId::EMPTY;
        };
        let root_len = root_data.len();
        let root_ascii = root_data.is_ascii();
        let root_wide = root_data.is_wide_flag();
        let small = copy_small
            && !matches!(root_data, JsStringData::Utf16 { .. })
            && root_len > 64
            && (clamped < 64 || (clamped as usize) * 16 < root_len as usize);
        if small
            && clamped == 1
            && let Some(id) = self.single_ascii_id(root_data, composed_start as usize)
        {
            return id;
        }
        let copied = if small {
            let begin = composed_start as usize;
            let end = begin.saturating_add(clamped as usize);
            match root_data {
                data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => data
                    .ascii_str_range(begin..end)
                    .map(JsStringData::from_ascii),
                JsStringData::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                    self.shared_slice(*start, begin, end)
                }
                JsStringData::Latin1 { bytes, .. } => bytes.get(begin..end).map(|sliced| {
                    JsStringData::latin1(sliced.to_vec().into_boxed_slice(), root_ascii)
                }),
                JsStringData::Slice { parent, start, .. } if *parent == BUFFER_PARENT => {
                    self.buffer_slice(*start, begin, end)
                }
                JsStringData::Slice { parent, start, .. } if *parent == WIDE_PARENT => {
                    self.wide_slice(*start, begin, end)
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(data) = copied {
            return self.alloc_data(data);
        }
        let data = JsStringData::slice(root, composed_start, clamped, root_ascii, root_wide);
        self.alloc_data(data)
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
            let step = match self.get(root) {
                Some(JsStringData::Slice { parent, start, .. }) if parent.is_gc_managed() => {
                    Some((*parent, *start))
                }
                Some(JsStringData::Rope { .. }) => {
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
        let data = JsStringData::rope(left, right, len, ascii, is_utf16);
        self.alloc_data(data)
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
        match self.get(id) {
            Some(JsStringData::Slice { parent, .. }) if parent.is_gc_managed() => Pending::Slice,
            Some(JsStringData::Rope { left, right, .. }) => Pending::Rope(*left, *right),
            _ => Pending::None,
        }
    }

    /// Flattens a slice or rope in place, narrowing to Latin-1 whenever possible. Only `id` gets
    /// a flat copy: one for each inner rope takes quadratic memory when text grows by appending.
    pub fn flatten(&mut self, id: StringId) {
        let _ = self.try_flatten(id);
    }

    /// Flattens in place, returning a `RangeError` when the flat copy cannot be reserved.
    pub fn try_flatten(&mut self, id: StringId) -> Result<(), JsError> {
        if matches!(self.pending_of(id), Pending::None) {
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
            Some(bytes) => build::latin1_kind(bytes),
            None => {
                let units = self.try_code_units(id)?;
                self.try_flat_wide_or_utf16(units)?
            }
        };
        self.replace_kind(id, kind);
        Ok(())
    }

    fn replace_kind(&mut self, id: StringId, mut next: JsStringData) {
        let flat_has_children = next.has_children();
        if let Some(mut data) = self.get_mut(id) {
            let atom = data.atom_raw();
            next.set_atom_raw(atom);
            *data = next;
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
            match data {
                data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => {
                    let bytes = data.ascii_bytes().unwrap_or(&[]);
                    out.extend(bytes.iter().map(|&byte| u16::from(byte)));
                }
                JsStringData::Latin1 { bytes, .. } => {
                    out.extend(bytes.iter().map(|&byte| u16::from(byte)));
                }
                JsStringData::Utf16 { units, .. } => out.extend_from_slice(units),
                JsStringData::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                    self.append_shared(&mut out, *start, 0, u32::MAX);
                }
                JsStringData::Slice { parent, start, .. } if *parent == BUFFER_PARENT => {
                    self.append_buffer(&mut out, *start, 0, u32::MAX);
                }
                JsStringData::Slice { parent, start, .. } if *parent == WIDE_PARENT => {
                    self.append_wide(&mut out, *start, 0, u32::MAX);
                }
                JsStringData::Slice {
                    parent, start, len, ..
                } => {
                    self.append_slice(&mut out, *parent, *start, *len);
                }
                JsStringData::Rope { left, right, .. } if left == right => {
                    stack.push(Piece::Repeat(out.len()));
                    stack.push(Piece::Text(*left));
                }
                JsStringData::Rope { left, right, .. } => {
                    stack.push(Piece::Text(*right));
                    stack.push(Piece::Text(*left));
                }
            }
        }
        Ok(out)
    }

    fn append_slice(&self, out: &mut Vec<u16>, parent: StringId, start: u32, len: u32) {
        if !parent.is_gc_managed() {
            let units = static_units(parent);
            out.extend_from_slice(clip(&units, start, len));
            return;
        }
        match self.get(parent) {
            // A short piece of a long text must not cost a pass over the whole text.
            // Parsers cut every token out of their source like this.
            Some(data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. })) => {
                let bytes = data.ascii_bytes().unwrap_or(&[]);
                let begin = (start as usize).min(bytes.len());
                let end = begin.saturating_add(len as usize).min(bytes.len());
                out.extend(bytes[begin..end].iter().map(|&byte| u16::from(byte)));
            }
            Some(JsStringData::Slice {
                parent,
                start: slot,
                ..
            }) if *parent == StringId::EMPTY => {
                self.append_shared(out, *slot, start, len);
            }
            Some(JsStringData::Latin1 { bytes, .. }) => {
                out.extend(clip(bytes, start, len).iter().map(|&byte| u16::from(byte)));
            }
            Some(JsStringData::Slice {
                parent,
                start: slot,
                ..
            }) if *parent == BUFFER_PARENT => {
                self.append_buffer(out, *slot, start, len);
            }
            Some(JsStringData::Utf16 { units, .. }) => {
                out.extend_from_slice(clip(units, start, len))
            }
            Some(JsStringData::Slice {
                parent,
                start: slot,
                ..
            }) if *parent == WIDE_PARENT => {
                self.append_wide(out, *slot, start, len);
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
        if self.is_ascii(id)
            && let Some(bytes) = self.try_latin1_bytes(id)?
            && let Ok(text) = String::from_utf8(bytes)
        {
            return Ok(text);
        }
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
            Some(data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. })) => {
                data.ascii_bytes()
            }
            Some(JsStringData::Slice { parent, start, .. }) if *parent == StringId::EMPTY => {
                self.shared_text(*start).map(str::as_bytes)
            }
            Some(JsStringData::Latin1 { bytes, .. }) => Some(bytes),
            Some(JsStringData::Slice { parent, start, .. }) if *parent == BUFFER_PARENT => {
                self.buffer_bytes(*start)
            }
            _ => None,
        })
    }

    fn flat_hash(&self, seed: u64, data: &JsStringData) -> Option<(u32, bool)> {
        let store = matches!(
            data,
            JsStringData::AsciiLong { .. }
                | JsStringData::Latin1 { .. }
                | JsStringData::Utf16 { .. }
        );
        let hash = match data {
            JsStringData::AsciiShort { hi, bytes, .. } => {
                ascii::hash_short_words(seed, bytes, u32::from(*hi >> 4))
            }
            JsStringData::AsciiLong { text, .. } => hash_latin1_seeded(seed, text.as_bytes()),
            JsStringData::Latin1 { bytes, .. } => hash_latin1_seeded(seed, bytes),
            JsStringData::Utf16 { units, .. } => hash_units_seeded(seed, units),
            JsStringData::Slice { parent, start, .. } if *parent == StringId::EMPTY => {
                hash_latin1_seeded(
                    seed,
                    self.shared_text(*start).map_or(&[][..], str::as_bytes),
                )
            }
            JsStringData::Slice { parent, start, .. } if *parent == BUFFER_PARENT => {
                hash_latin1_seeded(seed, self.buffer_bytes(*start).unwrap_or(&[]))
            }
            JsStringData::Slice { parent, start, .. } if *parent == WIDE_PARENT => {
                self.wide_hash_seeded(seed, *start)
            }
            JsStringData::Slice { .. } | JsStringData::Rope { .. } => return None,
        };
        Some((hash, store))
    }

    /// Streams the keyed hash across leaf chunks without flattening or recursing.
    /// Agrees bit-for-bit with both short-ASCII and UTF-16 flat string hashes.
    #[cold]
    #[inline(never)]
    pub(super) fn stream_hash_seeded(&self, seed: u64, id: StringId) -> u32 {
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
                return ascii::hash_short_words(seed, &buf, len);
            }
        }
        let key = seed ^ crate::hash::STRING_HASH_DOMAIN;
        let mut cursor = ChunkCursor::new(self, id, 0, len);
        let units = core::iter::from_fn(|| cursor.next_unit());
        crate::hash::fold_u64_nonzero(crate::hash::hash_u16_iter(key, len as usize, units))
    }

    #[cfg(test)]
    fn stream_hash(&self, id: StringId) -> u32 {
        self.stream_hash_seeded(self.seed, id)
    }

    fn hash_flat_cached(&mut self, id: StringId) -> Option<u32> {
        let seed = self.seed;
        let data = self.get(id)?;
        let known = data.known_hash_with_seed(seed);
        if known != 0 {
            return Some(known);
        }
        let (hash, store) = self.flat_hash(seed, data)?;
        if store
            && let Some(raw) = Self::raw(id)
            && let Some(slot) = self.dynamic.slot_mut(raw)
        {
            slot.set_hash(hash);
        }
        Some(hash)
    }

    fn hash_of_inner(&mut self, id: StringId, fallible: bool) -> Result<u32, JsError> {
        if !id.is_gc_managed() {
            return Ok(hash_static_seeded(self.seed, id));
        }
        if self.get(id).is_none() {
            return Ok(hash_static_seeded(self.seed, StringId::EMPTY));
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
        Ok(self.stream_hash_seeded(self.seed, id))
    }

    /// Fallibly flattens and hashes `id`, returning `RangeError` if flattening fails.
    pub fn try_hash_of(&mut self, id: StringId) -> Result<u32, JsError> {
        self.hash_of_inner(id, true)
    }

    /// Hashing a rope or slice flattens it when possible and falls back to streaming leaves on
    /// OOM failure so hashing never recurses or traps.
    pub fn hash_of(&mut self, id: StringId) -> u32 {
        self.hash_of_inner(id, false)
            .unwrap_or_else(|_| self.stream_hash_seeded(self.seed, id))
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
            if let Some(JsStringData::Slice { parent, start, .. }) = self.dynamic.free_raw(raw) {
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
            self.text_places.clear();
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

#[inline(always)]
pub(super) fn hash_static_seeded(seed: u64, id: StringId) -> u32 {
    let key = seed ^ crate::hash::STRING_HASH_DOMAIN;
    if id == StringId::EMPTY || id.0 > STATIC_LAST_ID {
        return crate::hash::hash_short_words(key, 0, 0, 0);
    }
    crate::hash::hash_short_words(key, u64::from(id.0 - 1), 0, 1)
}

/// Keyed hash over Latin-1 bytes matching `hash_units_seeded` and `hash_short_words`.
/// Short ASCII slices take the two-word path so every string representation hashes alike.
pub(super) fn hash_latin1_seeded(seed: u64, bytes: &[u8]) -> u32 {
    if bytes.len() <= SHORT_ASCII && bytes.is_ascii() {
        let buf = ascii::pack_short(bytes);
        return ascii::hash_short_words(seed, &buf, bytes.len() as u32);
    }
    let key = seed ^ crate::hash::STRING_HASH_DOMAIN;
    crate::hash::fold_u64_nonzero(crate::hash::hash_latin1_as_u16s(key, bytes))
}

/// Keyed hash over UTF-16 code units matching `hash_latin1_seeded` bit-for-bit.
/// Checks short ASCII first so widened slices still agree with inline `AsciiShort` strings.
pub(super) fn hash_units_seeded(seed: u64, units: &[u16]) -> u32 {
    if units.len() <= SHORT_ASCII && units.iter().all(|&unit| unit < 0x80) {
        let mut buf = [0u8; SHORT_ASCII];
        for (done, &unit) in units.iter().enumerate() {
            buf[done] = unit as u8;
        }
        return ascii::hash_short_words(seed, &buf, units.len() as u32);
    }
    let key = seed ^ crate::hash::STRING_HASH_DOMAIN;
    crate::hash::fold_u64_nonzero(crate::hash::hash_u16s(key, units))
}

/// Keyed hash over a wide slice matching `hash_latin1_seeded` and `hash_units_seeded`.
/// Handles short all-ASCII views of wide blocks without copying them into a flat string.
pub(super) fn hash_wide_slice_seeded(seed: u64, wide: WideSlice<'_>) -> u32 {
    let len = wide.len();
    if len <= SHORT_ASCII {
        let mut buf = [0u8; SHORT_ASCII];
        let mut all_ascii = true;
        for (idx, unit) in wide.iter().enumerate() {
            if unit >= 0x80 || idx >= SHORT_ASCII {
                all_ascii = false;
                break;
            }
            buf[idx] = unit as u8;
        }
        if all_ascii {
            return ascii::hash_short_words(seed, &buf, len as u32);
        }
    }
    let key = seed ^ crate::hash::STRING_HASH_DOMAIN;
    crate::hash::fold_u64_nonzero(crate::hash::hash_u16_iter(key, len, wide.iter()))
}

#[cfg(test)]
pub(super) fn hash_units(units: &[u16]) -> u32 {
    hash_units_seeded(crate::hash::seed(), units)
}

#[cfg(test)]
mod tests;
