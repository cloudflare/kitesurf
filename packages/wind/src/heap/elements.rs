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
    /// Up to three unboxed `i32` elements stored inline inside the 16-byte arena slot.
    InlineI32 { len: u8, data: [i32; 3] },
    /// One boxed non-hole value stored inline inside the 16-byte arena slot.
    InlineValue(Value),
}

/// Read-only dense view of an `ElementsKind`, borrowing packed storage and inline slices.
#[derive(Clone, Copy)]
pub enum DenseView<'a> {
    Empty,
    I32(&'a [i32]),
    F64(&'a [f64]),
    Values(&'a [Value]),
}

impl DenseView<'_> {
    #[inline(always)]
    pub fn len(self) -> usize {
        match self {
            Self::Empty => 0,
            Self::I32(data) => data.len(),
            Self::F64(data) => data.len(),
            Self::Values(data) => data.len(),
        }
    }
    #[inline(always)]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }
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
            Self::InlineValue(_) => 1,
            _ => 0,
        }
    }

    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
        match self {
            Self::Empty | Self::InlineI32 { .. } | Self::InlineValue(_) => 0,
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
    /// Returns the valid prefix of `InlineI32`'s fixed 3-element array.
    #[inline(always)]
    pub(crate) fn inline_i32_slice(len: u8, data: &[i32; 3]) -> &[i32] {
        &data[..usize::from(len).min(3)]
    }

    /// Converts inline storage into its backing `Vec` variant for cold mutable operations.
    /// Leaves all other variants unchanged so callers handle only `Packed*` and `Sparse`.
    #[cold]
    #[inline(never)]
    pub(crate) fn materialize_vec(&mut self) {
        match *self {
            Self::InlineI32 { len, data } => {
                *self = Self::PackedI32(Self::inline_i32_slice(len, &data).to_vec());
            }
            Self::InlineValue(value) => {
                *self = Self::PackedValues(vec![value]);
            }
            _ => {}
        }
    }

    /// Out-of-line element read for inline and sparse variants, keeping `run_u32`'s
    /// `Packed*` read path free of extra branches or register pressure.
    #[inline(never)]
    pub(crate) fn get_unusual(&self, index: u32) -> Option<Value> {
        let value = match self {
            Self::InlineI32 { len, data } => {
                Value::from_i32(*Self::inline_i32_slice(*len, data).get(index as usize)?)
            }
            Self::InlineValue(value) if index == 0 => *value,
            Self::Sparse(map) => *map.get(&index)?,
            _ => return None,
        };
        if value.is_empty() { None } else { Some(value) }
    }

    /// Borrows the dense elements as a read-only view; sparse storage has none.
    #[inline(always)]
    pub fn as_dense(&self) -> Option<DenseView<'_>> {
        Some(match self {
            Self::Sparse(_) => return None,
            Self::Empty => DenseView::Empty,
            Self::PackedI32(data) => DenseView::I32(data),
            Self::InlineI32 { len, data } => DenseView::I32(Self::inline_i32_slice(*len, data)),
            Self::PackedF64(data) => DenseView::F64(data),
            Self::PackedValues(data) => DenseView::Values(data),
            Self::InlineValue(v) => DenseView::Values(core::slice::from_ref(v)),
        })
    }

    /// Returns the dense length or sparse entry count.
    #[inline(always)]
    pub fn len(&self) -> u32 {
        match self {
            Self::Empty => 0,
            Self::PackedI32(data) => data.len() as u32,
            Self::PackedF64(data) => data.len() as u32,
            Self::PackedValues(data) => data.len() as u32,
            Self::Sparse(map) => map.length(),
            Self::InlineI32 { len, .. } => u32::from(*len),
            Self::InlineValue(_) => 1,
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
            Self::InlineI32 { len, data } => {
                out.extend(
                    Self::inline_i32_slice(*len, data)
                        .iter()
                        .map(|&v| Value::from_i32(v)),
                );
            }
            Self::InlineValue(v) => out.push(*v),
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
            Self::InlineI32 { len, data } => Self::inline_i32_slice(*len, data)
                .get(index as usize)
                .map(|&v| Value::from_i32(v)),
            Self::InlineValue(v) => (index == 0).then_some(*v),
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
            Self::InlineI32 { len, data } => {
                if value.is_i32() && index < 3 && index <= u32::from(*len) {
                    data[index as usize] = value.as_i32_unchecked();
                    if index == u32::from(*len) {
                        *len += 1;
                    }
                    return;
                }
                self.materialize_vec();
                self.set_slow(index, value);
            }
            Self::InlineValue(slot) => {
                if index == 0 && !value.is_empty() {
                    *slot = value;
                    return;
                }
                if index == 1 && slot.is_number() && value.is_number() {
                    let first = slot.as_f64().unwrap_or(f64::NAN);
                    let second = value.as_f64().unwrap_or(f64::NAN);
                    *self = Self::PackedF64(vec![first, second]);
                    return;
                }
                self.materialize_vec();
                if let Self::PackedValues(data) = self {
                    insert_value_at(data, index, value);
                }
            }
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
            Self::InlineI32 { len, data } => {
                for (index, value) in Self::inline_i32_slice(len, &data).iter().enumerate() {
                    if (index as u32) < length {
                        map.entries.insert(index as u32, Value::from_i32(*value));
                    }
                }
            }
            Self::InlineValue(value) => {
                if length > 0 && !value.is_empty() {
                    map.entries.insert(0, value);
                }
            }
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
        if index == 0 && value.is_i32() {
            *self = Self::InlineI32 {
                len: 1,
                data: [value.as_i32_unchecked(), 0, 0],
            };
            return;
        }
        if index == 0 && !value.is_empty() {
            *self = Self::InlineValue(value);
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
            Self::InlineI32 { len, data } => {
                *self = Self::PackedF64(convert_i32_to_f64(Self::inline_i32_slice(*len, data)));
                true
            }
            Self::PackedF64(_) => true,
            _ => false,
        }
    }

    /// Packs parsed JSON array values into inline or dense storage.
    #[inline]
    pub(crate) fn pack_json_values(values: &[Value], all_i32: bool, all_number: bool) -> Self {
        if all_i32 && !values.is_empty() && values.len() <= 3 {
            let mut data = [0; 3];
            for (slot, value) in data.iter_mut().zip(values) {
                *slot = value.as_i32_unchecked();
            }
            return Self::InlineI32 {
                len: values.len() as u8,
                data,
            };
        }
        if all_i32 {
            return Self::PackedI32(
                values
                    .iter()
                    .map(|value| value.as_i32_unchecked())
                    .collect(),
            );
        }
        if let [value] = values
            && !value.is_empty()
        {
            return Self::InlineValue(*value);
        }
        if all_number {
            return Self::PackedF64(
                values
                    .iter()
                    .map(|value| value.as_f64().unwrap_or(f64::NAN))
                    .collect(),
            );
        }
        Self::PackedValues(values.to_vec())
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
            Self::InlineI32 { len, data } => {
                *self =
                    Self::PackedValues(convert_i32_to_values(Self::inline_i32_slice(*len, data)));
                true
            }
            Self::InlineValue(v) => {
                *self = Self::PackedValues(vec![*v]);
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
    pub(crate) slots: Arena<ElementsKind>,
    #[cfg(any(test, debug_assertions))]
    shared: rustc_hash::FxHashSet<u32>,
    pub(super) has_values: super::bits::BitSet,
    pub(super) spares: super::spare_elements::SpareElements,
    layout_epoch: u32,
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
            has_values: super::bits::BitSet::default(),
            spares: super::spare_elements::SpareElements::default(),
            layout_epoch: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn layout_epoch(&self) -> u32 {
        self.layout_epoch
    }

    #[inline(always)]
    pub(crate) fn bump_layout_epoch(&mut self) {
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
    }

    #[cfg(any(test, debug_assertions))]
    #[inline(always)]
    pub(super) fn assert_mutable(&self, id: ElementsId) {
        assert!(
            !self.shared.contains(&id.raw()),
            "mutating shared elements {id:?}"
        );
    }

    #[cfg(not(any(test, debug_assertions)))]
    #[inline(always)]
    pub(super) fn assert_mutable(&self, _id: ElementsId) {}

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
        let has_values = kind.may_hold_values();
        let id = self.slots.alloc_id(kind);
        let raw = id.get();
        if self.has_values.contains(raw) != has_values {
            self.note_has_values(raw, has_values);
        }
        ElementsId::new(id)
    }

    /// Borrows the elements buffer at `id`.
    #[inline(always)]
    pub fn get(&self, id: ElementsId) -> Option<&ElementsKind> {
        self.slots.get_raw(id.raw())
    }

    /// Borrows the dense view of the elements buffer at `id`; sparse buffers have none.
    #[inline(always)]
    pub fn get_dense(&self, id: ElementsId) -> Option<DenseView<'_>> {
        self.get(id).and_then(ElementsKind::as_dense)
    }

    /// Mutably borrows the elements buffer at `id`.
    #[inline(always)]
    pub fn get_mut(&mut self, id: ElementsId) -> Option<super::arena::ArenaMut<'_, ElementsKind>> {
        self.assert_mutable(id);
        self.bump_layout_epoch();
        let raw = id.raw();
        self.mark_has_values(raw);
        self.slots.get_raw_mut(raw)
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
        self.bump_layout_epoch();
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
        self.bump_layout_epoch();
        self.slots.get_raw_mut_storing(id.raw(), Value::UNDEFINED)
    }

    /// Mutably borrows the elements buffer at `id`, noting that entry `at` may change.
    #[inline(always)]
    pub(crate) fn get_mut_at(
        &mut self,
        id: ElementsId,
        at: u32,
    ) -> Option<super::arena::ArenaMut<'_, ElementsKind>> {
        self.assert_mutable(id);
        self.bump_layout_epoch();
        self.mark_has_values(id.raw());
        self.slots.get_raw_mut_at(id.raw(), at as usize)
    }

    /// Mutably borrows the elements buffer at `id` without changing its buffer bytes.
    #[inline(always)]
    pub fn get_mut_same_bytes(
        &mut self,
        id: ElementsId,
    ) -> Option<super::arena::ArenaMutFixed<'_, ElementsKind>> {
        self.assert_mutable(id);
        self.bump_layout_epoch();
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
            _ => return None,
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
        let pushed = match slot {
            ElementsKind::PackedI32(data)
                if value.is_i32() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value.as_i32_unchecked());
                Value::from_i32(data.len() as i32)
            }
            ElementsKind::PackedF64(data)
                if value.is_number() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value.as_f64().unwrap_or(f64::NAN));
                Value::from_i32(data.len() as i32)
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
                Value::from_i32(len)
            }
            ElementsKind::Sparse(_) => return Value::EMPTY,
            _ => return self.push_one_grow(id, value),
        };
        self.bump_layout_epoch();
        pushed
    }

    /// Appends one dense value, returning its new length or `None` when sparse.
    #[inline(always)]
    pub(crate) fn push_fast(&mut self, id: ElementsId, value: Value) -> Option<i32> {
        self.push_one(id, value).as_i32().filter(|&len| len > 0)
    }

    /// Appends two values in place when both fit without growth, else `None`.
    #[inline(always)]
    pub(crate) fn push2_fast(&mut self, id: ElementsId, v0: Value, v1: Value) -> Option<i32> {
        self.assert_mutable(id);
        let raw = id.raw();
        let max = MAX_DENSE_ARRAY_LEN as usize;
        let (len, at, managed0, managed1) = {
            let slot = self.slots.slot_mut(raw)?;
            match slot {
                ElementsKind::PackedI32(data)
                    if v0.is_i32()
                        && v1.is_i32()
                        && data.len() + 2 <= data.capacity()
                        && data.len() + 2 <= max =>
                {
                    data.push(v0.as_i32_unchecked());
                    data.push(v1.as_i32_unchecked());
                    (data.len(), 0, false, false)
                }
                ElementsKind::PackedF64(data)
                    if v0.is_number()
                        && v1.is_number()
                        && data.len() + 2 <= data.capacity()
                        && data.len() + 2 <= max =>
                {
                    data.push(v0.as_f64().unwrap_or(f64::NAN));
                    data.push(v1.as_f64().unwrap_or(f64::NAN));
                    (data.len(), 0, false, false)
                }
                ElementsKind::PackedValues(data)
                    if data.len() + 2 <= data.capacity() && data.len() + 2 <= max =>
                {
                    let at = data.len();
                    data.push(v0);
                    data.push(v1);
                    (data.len(), at, v0.is_gc_managed(), v1.is_gc_managed())
                }
                _ => return None,
            }
        };
        if managed0 {
            self.slots.note_write_at(raw, at);
        }
        if managed1 {
            self.slots.note_write_at(raw, at + 1);
        }
        self.bump_layout_epoch();
        Some(len as i32)
    }

    #[inline(never)]
    fn push_one_grow(&mut self, id: ElementsId, value: Value) -> Value {
        let len = self.len(id);
        if len >= MAX_DENSE_ARRAY_LEN {
            return Value::EMPTY;
        }
        self.with_mut_at(id, len, |kind| {
            match kind {
                ElementsKind::Sparse(_) => return Value::EMPTY,
                ElementsKind::Empty if value.is_i32() => {
                    *kind = ElementsKind::InlineI32 {
                        len: 1,
                        data: [value.as_i32_unchecked(), 0, 0],
                    };
                }
                ElementsKind::Empty if !value.is_empty() => {
                    *kind = ElementsKind::InlineValue(value);
                }
                ElementsKind::Empty => {
                    let mut data = Vec::with_capacity(4);
                    data.push(value);
                    *kind = ElementsKind::PackedValues(data);
                }
                ElementsKind::InlineI32 { len: n, data } if value.is_i32() && *n < 3 => {
                    data[usize::from(*n)] = value.as_i32_unchecked();
                    *n += 1;
                }
                ElementsKind::InlineI32 { len: n, data } if value.is_i32() => {
                    let mut converted = Vec::with_capacity(4);
                    converted.extend_from_slice(ElementsKind::inline_i32_slice(*n, data));
                    converted.push(value.as_i32_unchecked());
                    *kind = ElementsKind::PackedI32(converted);
                }
                ElementsKind::InlineValue(first) if first.is_number() && value.is_number() => {
                    let mut converted = Vec::with_capacity(4);
                    converted.push(first.as_f64().unwrap_or(f64::NAN));
                    converted.push(value.as_f64().unwrap_or(f64::NAN));
                    *kind = ElementsKind::PackedF64(converted);
                }
                ElementsKind::InlineValue(first) if !value.is_empty() => {
                    let mut converted = Vec::with_capacity(4);
                    converted.push(*first);
                    converted.push(value);
                    *kind = ElementsKind::PackedValues(converted);
                }
                ElementsKind::PackedF64(data) if value.is_number() => {
                    let cap = data.capacity();
                    let next = if cap < 16 {
                        16
                    } else if cap < 64 {
                        64
                    } else {
                        cap.saturating_mul(2)
                    };
                    let target = next.min(MAX_DENSE_ARRAY_LEN as usize);
                    data.reserve_exact(target.saturating_sub(data.len()));
                    data.push(value.as_f64().unwrap_or(f64::NAN));
                }
                other => other.set(len, value),
            }
            Value::from_i32((len + 1) as i32)
        })
        .unwrap_or(Value::EMPTY)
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
        let fast = match self.slots.slot_mut(raw)? {
            ElementsKind::PackedValues(data) if pos < data.len() => {
                data[pos] = value;
                if value.is_gc_managed() {
                    self.slots.note_write_at(raw, pos);
                }
                true
            }
            ElementsKind::PackedValues(data)
                if pos == data.len() && data.len() < data.capacity() && data.len() < max =>
            {
                data.push(value);
                if value.is_gc_managed() {
                    self.slots.note_write_at(raw, pos);
                }
                true
            }
            ElementsKind::PackedI32(data)
                if pos == data.len()
                    && value.is_i32()
                    && data.len() < data.capacity()
                    && data.len() < max =>
            {
                data.push(value.as_i32_unchecked());
                true
            }
            ElementsKind::PackedF64(data)
                if pos == data.len()
                    && value.is_number()
                    && data.len() < data.capacity()
                    && data.len() < max =>
            {
                data.push(value.as_f64().unwrap_or(f64::NAN));
                true
            }
            _ => false,
        };
        if fast {
            self.bump_layout_epoch();
            return Some(true);
        }
        self.fill_or_append_slow(id, index, value)
    }

    /// Writes into an unfilled `PackedValues` slot without `ArenaMut` or a non-GC barrier.
    /// Returns `false` if the slot is already filled, out of range, or not `PackedValues`.
    #[inline(always)]
    pub(crate) fn set_if_empty(&mut self, id: ElementsId, index: u32, value: Value) -> bool {
        self.assert_mutable(id);
        let (raw, pos) = (id.raw(), index as usize);
        {
            let Some(ElementsKind::PackedValues(data)) = self.slots.slot_mut(raw) else {
                return false;
            };
            let Some(slot) = data.get_mut(pos).filter(|slot| slot.is_empty()) else {
                return false;
            };
            *slot = value;
            if value.is_gc_managed() {
                self.slots.note_write_at(raw, pos);
            }
        }
        self.bump_layout_epoch();
        true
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
        let freed = self.slots.free_raw(id.raw());
        if freed.is_some() {
            self.bump_layout_epoch();
        }
        freed
    }

    /// Frees a buffer that its object owns, clearing any shared marker left by the owner.
    /// Ordinary objects and hidden owner arrays both use this path.
    #[inline(always)]
    pub fn free_owner(&mut self, id: ElementsId) {
        #[cfg(any(test, debug_assertions))]
        self.shared.remove(&id.raw());
        self.bump_layout_epoch();
        self.free_owner_inner(id.raw());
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
        self.with_mut_at(id, index, |kind| kind.set(index, value))
            .is_some()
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
        self.with_mut(id, ElementsKind::promote_to_f64)
            .unwrap_or(false)
    }

    /// Promotes the buffer at `id` to `PackedValues` when possible.
    pub fn promote_to_values(&mut self, id: ElementsId) -> bool {
        self.with_mut(id, ElementsKind::promote_to_values)
            .unwrap_or(false)
    }
}
