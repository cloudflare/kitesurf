// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Indexed elements storage with unboxed numeric fast paths and promotion.

use core::ops::{Deref, DerefMut};

use hashbrown::HashMap;
use rustc_hash::FxBuildHasher;

use super::arena::Arena;
use crate::builtins::MAX_DENSE_ARRAY_LEN;
use crate::value::{ElementsId, Value};

/// Arrays stay dense within `MAX_DENSE_ARRAY_LEN` and `DENSE_MAX_GAP` holes after
/// the end; writes beyond either bound switch to sparse storage, and lengths
/// beyond the cap become sparse without allocating dense slots.
pub const DENSE_MAX_GAP: u32 = 1024;

/// Sparse elements map keyed by array index plus the logical array length.
#[derive(Clone, Debug, Default)]
pub struct SparseElements {
    entries: HashMap<u32, Value, FxBuildHasher>,
    length: u32,
}

impl SparseElements {
    /// Creates an empty sparse map with a logical array length.
    pub fn with_len(length: u32) -> Self {
        Self {
            entries: HashMap::default(),
            length,
        }
    }

    /// Returns the logical array length.
    pub fn length(&self) -> u32 {
        self.length
    }

    /// Updates the logical array length.
    pub fn set_length(&mut self, length: u32) {
        self.length = length;
    }

    /// Drops entries beyond `length` and updates the logical array length.
    pub fn shrink(&mut self, length: u32) {
        if length < self.length {
            if self.length - length <= 64 {
                for key in length..self.length {
                    self.entries.remove(&key);
                }
            } else {
                self.entries.retain(|key, _| *key < length);
            }
        }
        self.length = length;
    }
}

impl Deref for SparseElements {
    type Target = HashMap<u32, Value, FxBuildHasher>;

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl DerefMut for SparseElements {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.entries
    }
}

/// Indexed elements storage with unboxed numeric fast paths.
#[derive(Clone, Debug)]
pub enum ElementsKind {
    /// No elements allocated.
    Empty,
    /// Dense unboxed `i32` elements.
    PackedI32(Vec<i32>),
    /// Dense unboxed `f64` elements.
    PackedF64(Vec<f64>),
    /// Dense boxed values; holes are `Value::EMPTY`.
    PackedValues(Vec<Value>),
    /// Sparse index-to-value map.
    Sparse(Box<SparseElements>),
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<Option<ElementsKind>>() == 16);

fn insert_value_at(data: &mut Vec<Value>, index: u32, value: Value) {
    let position = index as usize;
    debug_assert!(position < MAX_DENSE_ARRAY_LEN as usize);
    if position >= MAX_DENSE_ARRAY_LEN as usize {
        return;
    }
    if let Some(slot) = data.get_mut(position) {
        *slot = value;
        return;
    }
    data.resize(position, Value::EMPTY);
    data.push(value);
}

fn convert_i32_to_f64(data: &[i32]) -> Vec<f64> {
    data.iter().map(|&value| f64::from(value)).collect()
}

fn convert_i32_to_values(data: &[i32]) -> Vec<Value> {
    data.iter().map(|&value| Value::from_i32(value)).collect()
}

fn convert_f64_to_values(data: &[f64]) -> Vec<Value> {
    data.iter().map(|&value| Value::from_f64(value)).collect()
}

impl super::arena::BufferBytes for ElementsKind {
    fn entries(&self) -> usize {
        match self {
            Self::PackedValues(data) => data.len(),
            _ => 0,
        }
    }

    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::PackedI32(data) => data.capacity() * core::mem::size_of::<i32>(),
            Self::PackedF64(data) => data.capacity() * core::mem::size_of::<f64>(),
            Self::PackedValues(data) => data.capacity() * core::mem::size_of::<Value>(),
            Self::Sparse(map) => {
                core::mem::size_of::<SparseElements>()
                    + map.capacity() * (core::mem::size_of::<(u32, Value)>() + 1)
            }
        }
    }
}
impl ElementsKind {
    /// Returns the dense length or sparse entry count.
    #[inline(always)]
    pub fn len(&self) -> u32 {
        match self {
            Self::Empty => 0,
            Self::PackedI32(data) => data.len() as u32,
            Self::PackedF64(data) => data.len() as u32,
            Self::PackedValues(data) => data.len() as u32,
            Self::Sparse(map) => map.length(),
        }
    }

    /// Returns `true` when no elements are present.
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends the elements of packed storage to `out`. Sparse storage has no place for its
    /// missing elements there, so callers handle it themselves.
    pub(crate) fn append_to(&self, out: &mut Vec<Value>) {
        match self {
            Self::PackedValues(data) => out.extend_from_slice(data),
            Self::PackedI32(data) => out.extend(data.iter().map(|&item| Value::from_i32(item))),
            Self::PackedF64(data) => out.extend(data.iter().map(|&item| Value::from_f64(item))),
            Self::Empty | Self::Sparse(_) => {}
        }
    }

    /// Reads the element at `index`.
    #[inline(always)]
    pub fn get(&self, index: u32) -> Option<Value> {
        match self {
            Self::Empty => None,
            Self::PackedI32(data) => data.get(index as usize).map(|&v| Value::from_i32(v)),
            Self::PackedF64(data) => data.get(index as usize).map(|&v| Value::from_f64(v)),
            Self::PackedValues(data) => data.get(index as usize).copied(),
            Self::Sparse(map) => map.get(&index).copied(),
        }
    }

    /// Writes an element, promoting the representation when needed.
    #[inline]
    pub fn set(&mut self, index: u32, value: Value) {
        let position = index as usize;
        let in_dense = position < MAX_DENSE_ARRAY_LEN as usize;
        match self {
            Self::PackedF64(data) if in_dense && value.is_number() && position <= data.len() => {
                Self::set_f64(data, index, value.as_f64().unwrap_or(f64::NAN));
                return;
            }
            Self::PackedI32(data) if in_dense && value.is_i32() && position <= data.len() => {
                Self::set_i32(data, index, value.as_i32_unchecked());
                return;
            }
            Self::PackedValues(data) if in_dense && position <= data.len() => {
                if position == data.len() {
                    data.push(value);
                } else {
                    data[position] = value;
                }
                return;
            }
            Self::Sparse(map) => {
                map.insert(index, value);
                if index >= map.length() {
                    map.set_length(index.saturating_add(1));
                }
                return;
            }
            _ => {}
        }
        self.set_slow(index, value);
    }

    #[inline(never)]
    fn set_slow(&mut self, index: u32, value: Value) {
        if index >= MAX_DENSE_ARRAY_LEN
            || index as usize > self.len() as usize + DENSE_MAX_GAP as usize
        {
            self.set_sparse(index, value);
            return;
        }
        match self {
            Self::Empty => self.set_from_empty(index, value),
            Self::PackedI32(data) => {
                if value.is_i32() && index as usize <= data.len() {
                    Self::set_i32(data, index, value.as_i32_unchecked());
                    return;
                }
                if value.is_number() && index as usize <= data.len() {
                    let mut converted = convert_i32_to_f64(data);
                    Self::set_f64(&mut converted, index, value.as_f64().unwrap_or(f64::NAN));
                    *self = Self::PackedF64(converted);
                    return;
                }
                let mut converted = convert_i32_to_values(data);
                insert_value_at(&mut converted, index, value);
                *self = Self::PackedValues(converted);
            }
            Self::PackedF64(data) => {
                if value.is_number() && index as usize <= data.len() {
                    Self::set_f64(data, index, value.as_f64().unwrap_or(f64::NAN));
                    return;
                }
                let mut converted = convert_f64_to_values(data);
                insert_value_at(&mut converted, index, value);
                *self = Self::PackedValues(converted);
            }
            Self::PackedValues(data) => insert_value_at(data, index, value),
            Self::Sparse(map) => {
                map.insert(index, value);
                if index >= map.length() {
                    map.set_length(index.saturating_add(1));
                }
            }
        }
    }

    fn set_sparse(&mut self, index: u32, value: Value) {
        if let Self::Sparse(map) = self {
            map.insert(index, value);
            if index >= map.length() {
                map.set_length(index.saturating_add(1));
            }
            return;
        }
        let length = self.len().max(index.saturating_add(1));
        let old = core::mem::replace(self, Self::Empty);
        let mut next = old.into_sparse(length);
        if let Self::Sparse(map) = &mut next {
            map.insert(index, value);
        }
        *self = next;
    }

    /// Converts dense storage into a sparse map with a logical array length.
    pub fn into_sparse(self, length: u32) -> Self {
        let mut map = Box::new(SparseElements::with_len(length));
        match self {
            Self::Empty => {}
            Self::PackedI32(data) => {
                for (index, value) in data.into_iter().enumerate() {
                    if (index as u32) < length {
                        map.entries.insert(index as u32, Value::from_i32(value));
                    }
                }
            }
            Self::PackedF64(data) => {
                for (index, value) in data.into_iter().enumerate() {
                    if (index as u32) < length {
                        map.entries.insert(index as u32, Value::from_f64(value));
                    }
                }
            }
            Self::PackedValues(data) => {
                for (index, value) in data.into_iter().enumerate() {
                    if (index as u32) < length && !value.is_empty() {
                        map.entries.insert(index as u32, value);
                    }
                }
            }
            Self::Sparse(mut old) => {
                if length < old.length {
                    old.entries.retain(|key, _| *key < length);
                }
                old.length = length;
                return Self::Sparse(old);
            }
        }
        Self::Sparse(map)
    }

    /// Replaces dense storage with a sparse map preserving entries below `length`.
    pub fn make_sparse(&mut self, length: u32) {
        let old = core::mem::replace(self, Self::Empty);
        *self = old.into_sparse(length);
    }

    fn set_i32(data: &mut Vec<i32>, index: u32, value: i32) {
        let position = index as usize;
        if position == data.len() {
            data.push(value);
        } else {
            data[position] = value;
        }
    }

    fn set_from_empty(&mut self, index: u32, value: Value) {
        if value.is_i32() && index == 0 {
            *self = Self::PackedI32(vec![value.as_i32_unchecked()]);
            return;
        }
        let mut data = Vec::new();
        insert_value_at(&mut data, index, value);
        *self = Self::PackedValues(data);
    }

    fn set_f64(data: &mut Vec<f64>, index: u32, value: f64) {
        let position = index as usize;
        if position == data.len() {
            data.push(value);
        } else {
            data[position] = value;
        }
    }

    /// Promotes `PackedI32` to `PackedF64`, reporting whether the result is `PackedF64`.
    pub fn promote_to_f64(&mut self) -> bool {
        match self {
            Self::PackedI32(data) => {
                let converted = convert_i32_to_f64(data);
                *self = Self::PackedF64(converted);
                true
            }
            Self::PackedF64(_) => true,
            _ => false,
        }
    }

    /// Promotes packed numeric storage to `PackedValues`.
    pub fn promote_to_values(&mut self) -> bool {
        match self {
            Self::PackedI32(data) => {
                let converted = convert_i32_to_values(data);
                *self = Self::PackedValues(converted);
                true
            }
            Self::PackedF64(data) => {
                let converted = convert_f64_to_values(data);
                *self = Self::PackedValues(converted);
                true
            }
            Self::Empty => {
                *self = Self::PackedValues(Vec::new());
                true
            }
            Self::PackedValues(_) => true,
            Self::Sparse(_) => false,
        }
    }
}

/// Arena of elements buffers indexed by one-based `ElementsId`.
#[derive(Clone, Debug, Default)]
pub struct ElementsArena {
    pub(super) slots: Arena<ElementsKind>,
    #[cfg(any(test, debug_assertions))]
    shared: rustc_hash::FxHashSet<u32>,
}

impl ElementsArena {
    /// Creates an empty elements arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a zero-allocation placeholder arena for the static VM swap slot.
    /// Avoids allocating sentinel slot zero before swapping the active VM in.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            slots: Arena::empty_placeholder(),
            #[cfg(any(test, debug_assertions))]
            shared: rustc_hash::FxHashSet::default(),
        }
    }

    #[cfg(any(test, debug_assertions))]
    #[inline(always)]
    fn assert_mutable(&self, id: ElementsId) {
        assert!(
            !self.shared.contains(&id.raw()),
            "mutating shared elements {id:?}"
        );
    }

    #[cfg(not(any(test, debug_assertions)))]
    #[inline(always)]
    fn assert_mutable(&self, _id: ElementsId) {}

    /// Marks an elements buffer as shared with the hidden owner array of a cached result.
    /// Cleared by the owner's free path; every other mutable access panics in checked builds.
    #[cfg(any(test, debug_assertions))]
    #[inline(always)]
    pub(crate) fn mark_shared(&mut self, id: ElementsId) {
        self.shared.insert(id.raw());
    }

    /// Release builds keep no shared-element guard state.
    #[cfg(not(any(test, debug_assertions)))]
    #[inline(always)]
    pub(crate) fn mark_shared(&mut self, _id: ElementsId) {}

    /// Allocates an elements buffer.
    #[inline]
    pub fn alloc(&mut self, kind: ElementsKind) -> ElementsId {
        ElementsId::new(self.slots.alloc_id(kind))
    }

    /// Borrows the elements buffer at `id`.
    #[inline(always)]
    pub fn get(&self, id: ElementsId) -> Option<&ElementsKind> {
        self.slots.get_raw(id.raw())
    }

    /// Mutably borrows the elements buffer at `id`.
    #[inline(always)]
    pub fn get_mut(&mut self, id: ElementsId) -> Option<super::arena::ArenaMut<'_, ElementsKind>> {
        self.assert_mutable(id);
        self.slots.get_raw_mut(id.raw())
    }

    /// As `get_mut`, for a change that stores nothing but the element at `index`, which may be
    /// the one behind the last.
    #[inline(always)]
    pub(crate) fn get_mut_at(
        &mut self,
        id: ElementsId,
        index: u32,
    ) -> Option<super::arena::ArenaMut<'_, ElementsKind>> {
        self.assert_mutable(id);
        self.slots.get_raw_mut_at(id.raw(), index as usize)
    }

    /// As `get_mut_same_bytes`, for a change that stores nothing but `value` at `index`. It can
    /// also fill a hole, which `overwrite` leaves to its caller.
    #[inline(always)]
    pub(crate) fn get_mut_storing_at(
        &mut self,
        id: ElementsId,
        index: u32,
        value: Value,
    ) -> Option<super::arena::ArenaMutFixed<'_, ElementsKind>> {
        self.assert_mutable(id);
        self.slots
            .get_raw_mut_storing_at(id.raw(), index as usize, value)
    }

    /// As `get_mut_same_bytes`, for a change that only takes the last element away.
    #[inline(always)]
    pub(crate) fn get_mut_to_pop(
        &mut self,
        id: ElementsId,
    ) -> Option<super::arena::ArenaMutFixed<'_, ElementsKind>> {
        self.assert_mutable(id);
        self.slots.get_raw_mut_storing(id.raw(), Value::UNDEFINED)
    }

    /// Mutably borrows the elements buffer at `id` without changing its buffer bytes.
    #[inline(always)]
    pub fn get_mut_same_bytes(
        &mut self,
        id: ElementsId,
    ) -> Option<super::arena::ArenaMutFixed<'_, ElementsKind>> {
        self.assert_mutable(id);
        self.slots.get_raw_mut_same_bytes(id.raw())
    }

    /// Overwrites an element that exists if `value` fits the representation. Numeric arrays hold
    /// nothing for the collector, so loops over them must not pay for telling it.
    #[inline(always)]
    pub(crate) fn overwrite(&mut self, id: ElementsId, index: u32, value: Value) -> Option<()> {
        self.assert_mutable(id);
        let position = index as usize;
        match self.slots.slot_mut(id.raw())? {
            ElementsKind::PackedF64(data) => *data.get_mut(position)? = value.as_f64()?,
            ElementsKind::PackedI32(data) => *data.get_mut(position)? = value.as_i32()?,
            ElementsKind::PackedValues(data) => {
                let slot = data.get_mut(position)?;
                if slot.is_empty() {
                    return None;
                }
                *slot = value;
                if value.is_gc_managed() {
                    self.slots.note_write_at(id.raw(), position);
                }
            }
            ElementsKind::Empty | ElementsKind::Sparse(_) => return None,
        }
        Some(())
    }

    /// Appends one dense value in place when the current buffer has spare capacity and matches its
    /// representation. Growth, promotion and `Empty` fall back to `get_mut_at` for byte accounting.
    #[inline(always)]
    pub(crate) fn push_one(&mut self, id: ElementsId, value: Value) -> Value {
        self.assert_mutable(id);
        let raw = id.raw();
        let max = MAX_DENSE_ARRAY_LEN as usize;
        let Some(slot) = self.slots.slot_mut(raw) else {
            return Value::EMPTY;
        };
        match slot {
            ElementsKind::PackedI32(data)
                if value.is_i32() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value.as_i32_unchecked());
                return Value::from_i32(data.len() as i32);
            }
            ElementsKind::PackedF64(data)
                if value.is_number() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value.as_f64().unwrap_or(f64::NAN));
                return Value::from_i32(data.len() as i32);
            }
            ElementsKind::PackedValues(data)
                if data.len() < data.capacity() && data.len() < max =>
            {
                let at = data.len();
                data.push(value);
                let len = data.len() as i32;
                if value.is_gc_managed() {
                    self.slots.note_write_at(raw, at);
                }
                return Value::from_i32(len);
            }
            ElementsKind::Sparse(_) => return Value::EMPTY,
            _ => {}
        }
        self.push_one_grow(id, value)
    }

    #[inline(never)]
    fn push_one_grow(&mut self, id: ElementsId, value: Value) -> Value {
        let len = self.len(id);
        if len >= MAX_DENSE_ARRAY_LEN {
            return Value::EMPTY;
        }
        let Some(mut kind) = self.get_mut_at(id, len) else {
            return Value::EMPTY;
        };
        match &mut *kind {
            ElementsKind::Sparse(_) => return Value::EMPTY,
            ElementsKind::Empty if value.is_i32() => {
                let mut data = Vec::with_capacity(4);
                data.push(value.as_i32_unchecked());
                *kind = ElementsKind::PackedI32(data);
            }
            ElementsKind::Empty if value.is_f64() => {
                let mut data = Vec::with_capacity(4);
                data.push(value.as_f64_unchecked());
                *kind = ElementsKind::PackedF64(data);
            }
            ElementsKind::Empty => {
                let mut data = Vec::with_capacity(4);
                data.push(value);
                *kind = ElementsKind::PackedValues(data);
            }
            other => other.set(len, value),
        }
        Value::from_i32((len + 1) as i32)
    }

    /// Fills a slot below `len` or appends at `len` without `ArenaMut` when capacity and kind
    /// already fit. Growth, promotion, and sparse writes below `len` fall back to the slow path.
    #[inline(always)]
    pub(crate) fn fill_or_append(
        &mut self,
        id: ElementsId,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        self.assert_mutable(id);
        let raw = id.raw();
        let pos = index as usize;
        let max = MAX_DENSE_ARRAY_LEN as usize;
        match self.slots.slot_mut(raw)? {
            ElementsKind::PackedValues(data) if pos < data.len() => {
                data[pos] = value;
                if value.is_gc_managed() {
                    self.slots.note_write_at(raw, pos);
                }
                return Some(true);
            }
            ElementsKind::PackedValues(data)
                if pos == data.len() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value);
                if value.is_gc_managed() {
                    self.slots.note_write_at(raw, pos);
                }
                return Some(true);
            }
            ElementsKind::PackedI32(data)
                if pos == data.len()
                    && value.is_i32()
                    && data.len() < data.capacity()
                    && data.len() < max =>
            {
                data.push(value.as_i32_unchecked());
                return Some(true);
            }
            ElementsKind::PackedF64(data)
                if pos == data.len()
                    && value.is_number()
                    && data.len() < data.capacity()
                    && data.len() < max =>
            {
                data.push(value.as_f64().unwrap_or(f64::NAN));
                return Some(true);
            }
            _ => {}
        }
        self.fill_or_append_slow(id, index, value)
    }

    #[inline(never)]
    fn fill_or_append_slow(&mut self, id: ElementsId, index: u32, value: Value) -> Option<bool> {
        let len = self.len(id);
        if index > len {
            return None;
        }
        if index == len {
            let pushed = self.push_one_grow(id, value);
            return (!pushed.is_empty()).then_some(true);
        }
        Some(self.set_elem(id, index, value))
    }

    /// Frees the elements buffer at `id`.
    #[inline]
    pub fn free(&mut self, id: ElementsId) -> Option<ElementsKind> {
        #[cfg(any(test, debug_assertions))]
        assert!(
            !self.shared.contains(&id.raw()),
            "freeing shared elements {id:?}"
        );
        self.slots.free_raw(id.raw())
    }

    /// Frees a buffer that its object owns, clearing any shared marker left by the owner.
    /// Ordinary objects and hidden owner arrays both use this path.
    #[inline(always)]
    pub fn free_owner(&mut self, id: ElementsId) -> Option<ElementsKind> {
        #[cfg(any(test, debug_assertions))]
        self.shared.remove(&id.raw());
        self.slots.free_raw(id.raw())
    }

    #[inline(always)]
    pub(crate) fn settle_raw(&mut self, raw: u32) -> Option<&ElementsKind> {
        self.slots.settle(raw)
    }

    /// Returns the number of live buffers.
    pub fn live_len(&self) -> usize {
        self.slots.live_len()
    }

    /// Returns the tracked buffer bytes of every live elements buffer.
    #[inline(always)]
    pub fn buffer_bytes(&self) -> usize {
        self.slots.buffer_bytes()
    }

    /// Returns what the live elements buffers take, with their slots.
    #[inline(always)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.slots.held_bytes()
    }

    /// Recomputes the buffer bytes by scanning live buffers. The accounting check compares
    /// them with the tracked total.
    pub fn recompute_bytes(&self) -> usize {
        self.slots.recompute_bytes()
    }

    /// Reads an element from the buffer at `id`.
    #[inline(always)]
    pub fn get_elem(&self, id: ElementsId, index: u32) -> Option<Value> {
        self.get(id)?.get(index)
    }

    /// Writes an element into the buffer at `id`.
    #[inline(always)]
    pub fn set_elem(&mut self, id: ElementsId, index: u32, value: Value) -> bool {
        let Some(mut kind) = self.get_mut_at(id, index) else {
            return false;
        };
        kind.set(index, value);
        true
    }

    /// Pushes an element at the current dense length.
    pub fn push(&mut self, id: ElementsId, value: Value) -> bool {
        let Some(len) = self.get(id).map(ElementsKind::len) else {
            return false;
        };
        self.set_elem(id, len, value)
    }

    /// Returns the length of the buffer at `id`.
    #[inline(always)]
    pub fn len(&self, id: ElementsId) -> u32 {
        self.get(id).map(ElementsKind::len).unwrap_or(0)
    }

    /// Promotes the buffer at `id` to `PackedF64` when possible.
    pub fn promote_to_f64(&mut self, id: ElementsId) -> bool {
        self.get_mut(id)
            .map(|mut kind| kind.promote_to_f64())
            .unwrap_or(false)
    }

    /// Promotes the buffer at `id` to `PackedValues` when possible.
    pub fn promote_to_values(&mut self, id: ElementsId) -> bool {
        self.get_mut(id)
            .map(|mut kind| kind.promote_to_values())
            .unwrap_or(false)
    }
}

impl super::Heap {
    /// Returns an exclusively owned `ElementsId` for `id`, copying shared storage on first write.
    /// Never allocates an object, so callers need no extra roots even under `gc_zeal`.
    #[inline]
    pub(crate) fn own_elements(&mut self, id: crate::value::ObjectId) -> Option<ElementsId> {
        let header = self.header(id);
        let elements = header.elements?;
        if header.flags & super::FLAG_SHARED_ELEMENTS != 0 {
            return Some(self.unshare_elements(id, header, elements));
        }
        Some(elements)
    }

    #[cold]
    #[inline(never)]
    fn unshare_elements(
        &mut self,
        id: crate::value::ObjectId,
        mut header: super::ObjHeader,
        shared: ElementsId,
    ) -> ElementsId {
        let copy = self
            .elements
            .get(shared)
            .cloned()
            .unwrap_or(ElementsKind::Empty);
        let owned = self.alloc_elements(copy);
        header.elements = Some(owned);
        header.flags &= !super::FLAG_SHARED_ELEMENTS;
        header.payload = 0;
        self.set_header(id, &header);
        owned
    }

    /// Allocates a 4-slot dense buffer holding `value` and attaches it to an empty array.
    /// Allocates no object cell and records the write barrier via `set_header`.
    #[cold]
    #[inline(never)]
    pub(crate) fn attach_first_element(&mut self, id: crate::value::ObjectId, value: Value) {
        let kind = if value.is_i32() {
            let mut data = Vec::with_capacity(4);
            data.push(value.as_i32_unchecked());
            ElementsKind::PackedI32(data)
        } else if value.is_f64() {
            let mut data = Vec::with_capacity(4);
            data.push(value.as_f64_unchecked());
            ElementsKind::PackedF64(data)
        } else {
            let mut data = Vec::with_capacity(4);
            data.push(value);
            ElementsKind::PackedValues(data)
        };
        let elements = self.alloc_elements(kind);
        let mut header = self.header(id);
        header.elements = Some(elements);
        self.set_header(id, &header);
    }
}

impl crate::vm::Vm {
    /// Overwrites a dense array element, or fills a `PackedValues` hole when `id` inherits from
    /// `Array.prototype` and the shape table still knows that chain to be free of index names.
    #[inline(always)]
    pub(crate) fn overwrite_or_fill_array_slot(
        &mut self,
        id: crate::value::ObjectId,
        elements: ElementsId,
        index: u32,
        value: Value,
    ) -> Option<()> {
        self.heap.elements.assert_mutable(elements);
        let position = index as usize;
        match self.heap.elements.slots.slot_mut(elements.raw())? {
            ElementsKind::PackedF64(data) => *data.get_mut(position)? = value.as_f64()?,
            ElementsKind::PackedI32(data) => *data.get_mut(position)? = value.as_i32()?,
            ElementsKind::PackedValues(data) => {
                let slot = data.get_mut(position)?;
                if slot.is_empty()
                    && !Self::plain_array_hole_clear(&self.heap.cells, &self.heap.shapes, id)
                {
                    return None;
                }
                *slot = value;
                if value.is_gc_managed() {
                    self.heap
                        .elements
                        .slots
                        .note_write_at(elements.raw(), position);
                }
            }
            ElementsKind::Empty | ElementsKind::Sparse(_) => return None,
        }
        Some(())
    }
}
