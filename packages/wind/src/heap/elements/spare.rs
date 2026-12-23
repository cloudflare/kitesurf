// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Size-bucketed spare element buffers refilled on sweep and reused by dense array builders.
//! Buffers stay small and bounded so caching garbage does not hold more memory than needed.

use super::super::arena::BufferBytes;
use super::super::{FLAG_EXTENSIBLE, Heap, ObjectKind, SlabClass};
use super::{ElementsArena, ElementsKind};
use crate::builtins::MAX_DENSE_ARRAY_LEN;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

const MAX_SPARE_CAP: usize = 8;
const MAX_SPARE_BYTES: usize = 256 * 1024;
const DENSE_ARRAY_WORD3: u64 =
    (FLAG_EXTENSIBLE as u64) | ((ObjectKind::Array.as_u8() as u64) << 16);
static EMPTY_ELEMENTS: ElementsKind = ElementsKind::Empty;

const fn entry_bytes<T>(cap: usize) -> usize {
    size_of::<Vec<T>>() + cap * size_of::<T>()
}

#[derive(Debug, Default)]
pub(crate) struct SparePool(Option<Box<SpareElements>>);

/// Cloning drops cached buffers on purpose: `Vec::clone` on empty vectors keeps no capacity,
/// and realm snapshots should start empty without allocating spare storage upfront.
impl Clone for SparePool {
    fn clone(&self) -> Self {
        Self(None)
    }
}

#[derive(Debug, Default)]
struct SpareElements {
    ints: [Vec<Vec<i32>>; MAX_SPARE_CAP],
    floats: [Vec<Vec<f64>>; MAX_SPARE_CAP],
    values: [Vec<Vec<Value>>; MAX_SPARE_CAP],
    bytes: usize,
    used: u32,
}

#[cold]
#[inline(never)]
fn alloc_spare() -> Box<SpareElements> {
    Box::default()
}

#[cold]
#[inline(never)]
fn alloc_vec<T>(len: usize) -> Vec<T> {
    Vec::with_capacity(len)
}

#[cold]
#[inline(never)]
fn grow_bucket<T>(bucket: &mut Vec<Vec<T>>, current_bytes: usize, entry: usize) {
    let room = (MAX_SPARE_BYTES - current_bytes) / entry;
    let add = bucket.len().clamp(64, 4096).min(room.max(1));
    bucket.reserve_exact(add);
}

#[inline(always)]
fn take_typed<T>(
    buckets: &mut [Vec<Vec<T>>; MAX_SPARE_CAP],
    bytes: &mut usize,
    used: &mut u32,
    base_bit: u32,
    len: usize,
) -> Vec<T> {
    if let Some((index, bucket)) = len
        .checked_sub(1)
        .and_then(|index| buckets.get_mut(index).map(|bucket| (index, bucket)))
        && let Some(buf) = bucket.pop()
    {
        debug_assert_eq!(buf.capacity(), len);
        debug_assert!(buf.is_empty());
        *bytes -= entry_bytes::<T>(len);
        *used |= 1 << (base_bit + index as u32);
        return buf;
    }
    alloc_vec(len)
}

fn clear_typed<T>(bucket: &mut Vec<Vec<T>>, bytes: &mut usize, entry: usize) {
    let len = bucket.len();
    bucket.clear();
    bucket.shrink_to_fit();
    *bytes -= len * entry;
}

#[inline]
fn copy_values_into(out: &mut Vec<Value>, values: &[Value]) {
    if values.len() > 8 {
        out.extend_from_slice(values);
        return;
    }
    for &value in values {
        out.push(value);
    }
}

fn join_i32(spare: &mut SparePool, left: &[i32], right: &[i32], len: usize) -> ElementsKind {
    let mut out = spare.take_i32(len);
    out.extend_from_slice(left);
    out.extend_from_slice(right);
    ElementsKind::PackedI32(out)
}

fn join_f64(spare: &mut SparePool, left: &[f64], right: &[f64], len: usize) -> ElementsKind {
    let mut out = spare.take_f64(len);
    out.extend_from_slice(left);
    out.extend_from_slice(right);
    ElementsKind::PackedF64(out)
}

fn join_values(
    spare: &mut SparePool,
    left: &[Value],
    right: &[Value],
    len: usize,
) -> Option<ElementsKind> {
    if left
        .iter()
        .chain(right.iter())
        .any(|value| value.is_empty())
    {
        return None;
    }
    let mut out = spare.take_values(len);
    out.extend_from_slice(left);
    out.extend_from_slice(right);
    Some(ElementsKind::PackedValues(out))
}

impl SpareElements {
    #[inline(always)]
    fn take_i32(&mut self, len: usize) -> Vec<i32> {
        take_typed(&mut self.ints, &mut self.bytes, &mut self.used, 0, len)
    }

    #[inline(always)]
    fn take_f64(&mut self, len: usize) -> Vec<f64> {
        take_typed(&mut self.floats, &mut self.bytes, &mut self.used, 8, len)
    }

    #[inline(always)]
    fn take_values(&mut self, len: usize) -> Vec<Value> {
        take_typed(&mut self.values, &mut self.bytes, &mut self.used, 16, len)
    }

    fn bucket_bytes(&self, bit: u32) -> usize {
        match bit {
            0..8 => {
                let index = bit as usize;
                self.ints[index].len() * entry_bytes::<i32>(index + 1)
            }
            8..16 => {
                let index = bit as usize - 8;
                self.floats[index].len() * entry_bytes::<f64>(index + 1)
            }
            16..24 => {
                let index = bit as usize - 16;
                self.values[index].len() * entry_bytes::<Value>(index + 1)
            }
            _ => 0,
        }
    }

    fn clear_bucket(&mut self, bit: u32) {
        let Self {
            ints,
            floats,
            values,
            bytes,
            ..
        } = self;
        match bit {
            0..8 => {
                let index = bit as usize;
                clear_typed(&mut ints[index], bytes, entry_bytes::<i32>(index + 1));
            }
            8..16 => {
                let index = bit as usize - 8;
                clear_typed(&mut floats[index], bytes, entry_bytes::<f64>(index + 1));
            }
            16..24 => {
                let index = bit as usize - 16;
                clear_typed(&mut values[index], bytes, entry_bytes::<Value>(index + 1));
            }
            _ => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn make_room(&mut self, keep_bit: u32, entry: usize) -> bool {
        for bit in 0..(3 * MAX_SPARE_CAP as u32) {
            if bit != keep_bit && self.used & (1 << bit) == 0 {
                self.clear_bucket(bit);
            }
        }
        if self.bytes + entry <= MAX_SPARE_BYTES {
            return true;
        }
        if self.bucket_bytes(keep_bit) >= MAX_SPARE_BYTES / 2 {
            return false;
        }
        self.used = 1 << keep_bit;
        let mut best_bit = keep_bit;
        let mut best_bytes = 0;
        for bit in 0..(3 * MAX_SPARE_CAP as u32) {
            if bit != keep_bit {
                let held = self.bucket_bytes(bit);
                if held > best_bytes {
                    best_bytes = held;
                    best_bit = bit;
                }
            }
        }
        if best_bytes == 0 {
            return false;
        }
        self.clear_bucket(best_bit);
        self.bytes + entry <= MAX_SPARE_BYTES
    }

    fn keep_i32(&mut self, mut buf: Vec<i32>) {
        let cap = buf.capacity();
        let bit = (cap - 1) as u32;
        let entry = entry_bytes::<i32>(cap);
        if self.bytes + entry > MAX_SPARE_BYTES && !self.make_room(bit, entry) {
            return;
        }
        buf.clear();
        let bucket = &mut self.ints[cap - 1];
        if bucket.len() == bucket.capacity() {
            grow_bucket(bucket, self.bytes, entry);
        }
        self.bytes += entry;
        bucket.push(buf);
    }

    fn keep_f64(&mut self, mut buf: Vec<f64>) {
        let cap = buf.capacity();
        let bit = 8 + (cap - 1) as u32;
        let entry = entry_bytes::<f64>(cap);
        if self.bytes + entry > MAX_SPARE_BYTES && !self.make_room(bit, entry) {
            return;
        }
        buf.clear();
        let bucket = &mut self.floats[cap - 1];
        if bucket.len() == bucket.capacity() {
            grow_bucket(bucket, self.bytes, entry);
        }
        self.bytes += entry;
        bucket.push(buf);
    }

    fn keep_values(&mut self, mut buf: Vec<Value>) {
        let cap = buf.capacity();
        let bit = 16 + (cap - 1) as u32;
        let entry = entry_bytes::<Value>(cap);
        if self.bytes + entry > MAX_SPARE_BYTES && !self.make_room(bit, entry) {
            return;
        }
        buf.clear();
        let bucket = &mut self.values[cap - 1];
        if bucket.len() == bucket.capacity() {
            grow_bucket(bucket, self.bytes, entry);
        }
        self.bytes += entry;
        bucket.push(buf);
    }

    #[cfg(test)]
    pub(crate) fn capacity_bytes(&self) -> usize {
        fn buckets_bytes<T>(buckets: &[Vec<Vec<T>>; MAX_SPARE_CAP]) -> usize {
            buckets
                .iter()
                .enumerate()
                .map(|(index, bucket)| {
                    bucket.capacity() * size_of::<Vec<T>>()
                        + bucket.len() * (index + 1) * size_of::<T>()
                })
                .sum()
        }
        buckets_bytes(&self.ints) + buckets_bytes(&self.floats) + buckets_bytes(&self.values)
    }
}

impl SparePool {
    #[inline(always)]
    fn ensure(&mut self) -> &mut SpareElements {
        if self.0.is_none() {
            self.0 = Some(alloc_spare());
        }
        self.0.as_deref_mut().expect("spare pool initialized")
    }

    #[inline(always)]
    pub(crate) fn take_i32(&mut self, len: usize) -> Vec<i32> {
        if let Some(pool) = self.0.as_deref_mut() {
            pool.take_i32(len)
        } else {
            alloc_vec(len)
        }
    }

    #[inline(always)]
    pub(crate) fn take_f64(&mut self, len: usize) -> Vec<f64> {
        if let Some(pool) = self.0.as_deref_mut() {
            pool.take_f64(len)
        } else {
            alloc_vec(len)
        }
    }

    #[inline(always)]
    pub(crate) fn take_values(&mut self, len: usize) -> Vec<Value> {
        if let Some(pool) = self.0.as_deref_mut() {
            pool.take_values(len)
        } else {
            alloc_vec(len)
        }
    }

    #[inline(always)]
    pub(crate) fn keep(&mut self, kind: ElementsKind) {
        match kind {
            ElementsKind::PackedI32(buf) if buf.capacity().wrapping_sub(1) < MAX_SPARE_CAP => {
                self.ensure().keep_i32(buf);
            }
            ElementsKind::PackedF64(buf) if buf.capacity().wrapping_sub(1) < MAX_SPARE_CAP => {
                self.ensure().keep_f64(buf);
            }
            ElementsKind::PackedValues(buf) if buf.capacity().wrapping_sub(1) < MAX_SPARE_CAP => {
                self.ensure().keep_values(buf);
            }
            _ => {}
        }
    }

    pub(crate) fn trim(&mut self) {
        if self.0.is_some() {
            self.drop_pool();
        }
    }

    #[cold]
    #[inline(never)]
    fn drop_pool(&mut self) {
        self.0 = None;
    }

    #[cfg(test)]
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.0.as_deref().map_or(0, SpareElements::capacity_bytes)
    }

    #[inline(always)]
    pub(crate) fn build_from_values(&mut self, values: &[Value]) -> (ElementsKind, usize) {
        let Some((&first, _)) = values.split_first() else {
            return (ElementsKind::Empty, 0);
        };
        if first.is_i32() {
            let mut ints = self.take_i32(values.len());
            for (index, &value) in values.iter().enumerate() {
                if !value.is_i32() {
                    return self.widen_from_i32(ints, values, index);
                }
                ints.push(value.as_i32_unchecked());
            }
            let bytes = ints.capacity() * size_of::<i32>();
            return (ElementsKind::PackedI32(ints), bytes);
        }
        if first.is_f64() {
            return self.build_from_f64(values);
        }
        self.build_values(values)
    }

    #[cold]
    #[inline(never)]
    fn widen_from_i32(
        &mut self,
        ints: Vec<i32>,
        values: &[Value],
        mismatch: usize,
    ) -> (ElementsKind, usize) {
        self.keep(ElementsKind::PackedI32(ints));
        if values[mismatch].is_f64() {
            self.build_from_f64(values)
        } else {
            self.build_values(values)
        }
    }

    #[inline(never)]
    fn build_from_f64(&mut self, values: &[Value]) -> (ElementsKind, usize) {
        let mut floats = self.take_f64(values.len());
        for &value in values {
            if value.is_f64() {
                floats.push(value.as_f64_unchecked());
            } else if value.is_i32() {
                floats.push(f64::from(value.as_i32_unchecked()));
            } else {
                self.keep(ElementsKind::PackedF64(floats));
                return self.build_values(values);
            }
        }
        let bytes = floats.capacity() * size_of::<f64>();
        (ElementsKind::PackedF64(floats), bytes)
    }

    #[inline(never)]
    fn build_values(&mut self, values: &[Value]) -> (ElementsKind, usize) {
        let mut out = self.take_values(values.len());
        copy_values_into(&mut out, values);
        let bytes = out.capacity() * size_of::<Value>();
        (ElementsKind::PackedValues(out), bytes)
    }
}

impl ElementsArena {
    pub(crate) fn slice_dense(
        &mut self,
        id: ElementsId,
        lo: usize,
        hi: usize,
    ) -> Option<ElementsKind> {
        let Self { slots, spare } = self;
        let kind = slots.get_raw(id.raw())?;
        if lo == hi {
            return (!matches!(kind, ElementsKind::Sparse(_))).then_some(ElementsKind::Empty);
        }
        match kind {
            ElementsKind::Empty => Some(ElementsKind::Empty),
            ElementsKind::Sparse(_) => None,
            ElementsKind::PackedI32(data) => {
                let mut out = spare.take_i32(hi - lo);
                out.extend_from_slice(&data[lo..hi]);
                Some(ElementsKind::PackedI32(out))
            }
            ElementsKind::PackedF64(data) => {
                let mut out = spare.take_f64(hi - lo);
                out.extend_from_slice(&data[lo..hi]);
                Some(ElementsKind::PackedF64(out))
            }
            ElementsKind::PackedValues(data) => {
                if data[lo..hi].iter().any(|value| value.is_empty()) {
                    return None;
                }
                let mut out = spare.take_values(hi - lo);
                out.extend_from_slice(&data[lo..hi]);
                Some(ElementsKind::PackedValues(out))
            }
        }
    }

    pub(crate) fn concat_two(
        &mut self,
        left: Option<ElementsId>,
        right: Option<ElementsId>,
    ) -> Option<(ElementsKind, usize)> {
        let Self { slots, spare } = self;
        let lk = match left {
            Some(id) => slots.get_raw(id.raw())?,
            None => &EMPTY_ELEMENTS,
        };
        let rk = match right {
            Some(id) => slots.get_raw(id.raw())?,
            None => &EMPTY_ELEMENTS,
        };
        let len = u64::from(lk.len()) + u64::from(rk.len());
        if len > u64::from(MAX_DENSE_ARRAY_LEN) {
            return None;
        }
        let len = len as usize;
        let kind = match (lk, rk) {
            (ElementsKind::Empty, ElementsKind::Empty) => ElementsKind::Empty,
            (ElementsKind::PackedI32(a), ElementsKind::PackedI32(b)) => join_i32(spare, a, b, len),
            (ElementsKind::PackedI32(a), ElementsKind::Empty) => join_i32(spare, a, &[], len),
            (ElementsKind::Empty, ElementsKind::PackedI32(b)) => join_i32(spare, &[], b, len),
            (ElementsKind::PackedF64(a), ElementsKind::PackedF64(b)) => join_f64(spare, a, b, len),
            (ElementsKind::PackedF64(a), ElementsKind::Empty) => join_f64(spare, a, &[], len),
            (ElementsKind::Empty, ElementsKind::PackedF64(b)) => join_f64(spare, &[], b, len),
            (ElementsKind::PackedValues(a), ElementsKind::PackedValues(b)) => {
                join_values(spare, a, b, len)?
            }
            (ElementsKind::PackedValues(a), ElementsKind::Empty) => {
                join_values(spare, a, &[], len)?
            }
            (ElementsKind::Empty, ElementsKind::PackedValues(b)) => {
                join_values(spare, &[], b, len)?
            }
            _ => return None,
        };
        Some((kind, len))
    }
}

impl Heap {
    #[inline(always)]
    fn finish_dense_array(
        &mut self,
        proto: Option<ObjectId>,
        kind: ElementsKind,
        buf_bytes: usize,
    ) -> ObjectId {
        debug_assert_eq!(buf_bytes, kind.buffer_bytes());
        let raw_elements = self.elements.slots.alloc_raw_with_bytes(kind, buf_bytes);
        debug_assert_ne!(raw_elements, 0);
        if self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        let granule = self.take_granule(SlabClass::Class0);
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let word0 = u64::from(ShapeId::DENSE_ARRAY.0) | (u64::from(proto_raw) << 32);
        let word1 = u64::from(raw_elements);
        let start = granule as usize;
        let cells = &mut self.cells[start..start + 2];
        cells[0] = [word0, word1];
        cells[1] = [0, DENSE_ARRAY_WORD3];
        self.live_bytes += SlabClass::Class0.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[SlabClass::Class0.index()] =
            self.allocs_since_gc[SlabClass::Class0.index()].saturating_add(1);
        ObjectId::from_raw(granule).expect("granted slab granule is nonzero")
    }

    #[inline]
    pub(crate) fn alloc_dense_array(
        &mut self,
        proto: Option<ObjectId>,
        kind: ElementsKind,
    ) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
        crate::gc::collect_before_allocation(self);
        let buf_bytes = kind.buffer_bytes();
        self.finish_dense_array(proto, kind, buf_bytes)
    }

    #[inline(always)]
    pub(crate) fn alloc_dense_array_from_values(
        &mut self,
        proto: Option<ObjectId>,
        values: &[Value],
    ) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
        crate::gc::collect_before_allocation(self);
        let (kind, buf_bytes) = self.elements.spare.build_from_values(values);
        self.finish_dense_array(proto, kind, buf_bytes)
    }
}
