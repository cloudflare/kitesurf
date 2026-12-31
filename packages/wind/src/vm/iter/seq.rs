// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canonical dense sequence: one bounds-checked view over packed elements and dense
//! `TypedArray` bytes, so iterating, unpacking and spreading share one element reader.

use alloc::vec::Vec;

use crate::error::JsError;
use crate::heap::{DenseView, ElementsKind, ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, sign_extend_24};

/// A dense sequence of values: packed array elements or a local fixed-length value
/// `TypedArray`'s bytes. Holes and out-of-range slots read as `None`.
#[derive(Clone, Copy)]
pub(in crate::vm::iter) enum DenseSeq<'a> {
    Dense(DenseView<'a>),
    Typed { bytes: &'a [u8], kind: u8 },
}

impl<'a> DenseSeq<'a> {
    /// The dense sequence of an elements buffer. Sparse storage has none, and missing storage
    /// is an empty sequence.
    #[inline(always)]
    pub(in crate::vm::iter) fn of_elements(elements: Option<&'a ElementsKind>) -> Option<Self> {
        match elements {
            Some(ElementsKind::Sparse(_)) => None,
            Some(kind) => kind.as_dense().map(Self::Dense),
            None => Some(Self::Dense(DenseView::Empty)),
        }
    }

    /// The dense bytes of a local fixed-length value `TypedArray`. Detached, resized,
    /// external, subarray, and BigInt views have none.
    #[inline(always)]
    pub(in crate::vm::iter) fn of_typed_array(vm: &'a Vm, header: &ObjHeader) -> Option<Self> {
        let fast = (header.payload >> 32) as u32;
        let kind = (fast & 0xF) as u8;
        if fast == 0 || kind > crate::realm::TYPED_FLOAT64 {
            return None;
        }
        let bytes = vm.heap.array_buffers.full_bytes_raw(fast >> 4)?;
        Some(Self::Typed { bytes, kind })
    }

    /// Reads one slot. A hole is `None`, like a slot past the end.
    #[inline(always)]
    pub(in crate::vm::iter) fn get(self, index: usize) -> Option<Value> {
        match self {
            Self::Dense(DenseView::Empty) => None,
            Self::Dense(DenseView::I32(data)) => data.get(index).map(|&v| Value::from_i32(v)),
            Self::Dense(DenseView::F64(data)) => data.get(index).map(|&v| Value::from_f64(v)),
            Self::Dense(DenseView::Values(data)) => {
                data.get(index).copied().filter(|value| !value.is_empty())
            }
            Self::Typed { bytes, kind } => read_dense_typed_elem(bytes, kind, index),
        }
    }

    /// Whether any of the first `upto` slots is a hole. Only boxed storage has holes.
    #[inline(always)]
    pub(in crate::vm::iter) fn has_hole(self, upto: usize) -> bool {
        match self {
            Self::Dense(DenseView::Values(data)) => data[..upto.min(data.len())]
                .iter()
                .any(|value| value.is_empty()),
            _ => false,
        }
    }
}

/// Bounds-checked position in a `DenseSeq`.
#[derive(Clone, Copy)]
pub(in crate::vm::iter) struct SeqCursor {
    index: usize,
}

impl SeqCursor {
    #[inline(always)]
    pub(in crate::vm::iter) fn new() -> Self {
        Self { index: 0 }
    }

    /// Reads the value at the cursor and moves past it.
    #[inline(always)]
    pub(in crate::vm::iter) fn take(&mut self, seq: DenseSeq<'_>) -> Option<Value> {
        let value = seq.get(self.index)?;
        self.index += 1;
        Some(value)
    }
}

#[inline(always)]
pub(in crate::vm::iter) fn read_dense_typed_elem(
    bytes: &[u8],
    kind: u8,
    index: usize,
) -> Option<Value> {
    match kind {
        crate::realm::TYPED_UINT8 | crate::realm::TYPED_UINT8_CLAMPED => {
            bytes.get(index).map(|&b| Value::from_i32(i32::from(b)))
        }
        crate::realm::TYPED_INT8 => bytes
            .get(index)
            .map(|&b| Value::from_i32(i32::from(b as i8))),
        crate::realm::TYPED_INT16 => {
            let off = index.checked_mul(2)?;
            let raw: [u8; 2] = bytes.get(off..off.checked_add(2)?)?.try_into().ok()?;
            Some(Value::from_i32(i32::from(i16::from_le_bytes(raw))))
        }
        crate::realm::TYPED_UINT16 => {
            let off = index.checked_mul(2)?;
            let raw: [u8; 2] = bytes.get(off..off.checked_add(2)?)?.try_into().ok()?;
            Some(Value::from_i32(i32::from(u16::from_le_bytes(raw))))
        }
        crate::realm::TYPED_INT32 => {
            let off = index.checked_mul(4)?;
            let raw: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
            Some(Value::from_i32(i32::from_le_bytes(raw)))
        }
        crate::realm::TYPED_UINT32 => {
            let off = index.checked_mul(4)?;
            let raw: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
            Some(Value::from_u32(u32::from_le_bytes(raw)))
        }
        crate::realm::TYPED_FLOAT32 => {
            let off = index.checked_mul(4)?;
            let raw: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
            Some(Value::from_number(f64::from(f32::from_le_bytes(raw))))
        }
        crate::realm::TYPED_FLOAT64 => {
            let off = index.checked_mul(8)?;
            let raw: [u8; 8] = bytes.get(off..off.checked_add(8)?)?.try_into().ok()?;
            Some(Value::from_f64(f64::from_le_bytes(raw)))
        }
        _ => None,
    }
}

/// Steps an untouched value `ArrayIterator` over a dense local fixed-length `TypedArray`.
/// Detached, resized, external, BigInt, or non-value iterators return `-1`.
#[inline(never)]
pub(in crate::vm::iter) fn typed_array_step(
    vm: &mut Vm,
    base: usize,
    iter: usize,
    iter_id: ObjectId,
    val_reg: u8,
    payload: u32,
) -> i32 {
    if Some(vm.heap.header(iter_id).shape) != vm.intrinsics.array_iterator_shape {
        return -1;
    }
    let target = vm.heap.inline_value(iter_id, 0);
    let Some(index) = vm.heap.inline_value(iter_id, 1).as_i32() else {
        return -1;
    };
    if index < 0 || index == i32::MAX || vm.heap.inline_value(iter_id, 2).as_i32() != Some(1) {
        return -1;
    }
    let Some(source) = target.as_object() else {
        return -1;
    };
    let header = vm.heap.header(source);
    if header.kind != ObjectKind::TypedArray {
        return -1;
    }
    let fast = (header.payload >> 32) as u32;
    if fast == 0 || (fast & 0xF) as u8 > crate::realm::TYPED_FLOAT64 {
        return -1;
    }
    let Some(bytes) = vm.heap.array_buffers.full_bytes_raw(fast >> 4) else {
        return -1;
    };
    let base_delta = 2 + sign_extend_24(payload) as i32;
    let val_slot = base + usize::from(val_reg);
    if base_delta <= 0 || iter + 2 >= vm.regs.len() || val_slot >= vm.regs.len() {
        return -1;
    }
    match read_dense_typed_elem(bytes, (fast & 0xF) as u8, index as usize) {
        Some(value) => {
            let step = base_delta + ((payload >> 24) & 1) as i32;
            if step <= 0 {
                return -1;
            }
            vm.heap
                .set_inline_primitive(iter_id, 1, Value::from_i32(index + 1));
            vm.regs[val_slot] = value;
            step
        }
        None => {
            vm.heap.set_inline_primitive(iter_id, 0, Value::UNDEFINED);
            vm.regs[val_slot] = Value::UNDEFINED;
            vm.regs[iter + 2] = Value::TRUE;
            base_delta
        }
    }
}

fn typed_elem_size(kind: u8) -> usize {
    match kind {
        crate::realm::TYPED_INT8
        | crate::realm::TYPED_UINT8
        | crate::realm::TYPED_UINT8_CLAMPED => 1,
        crate::realm::TYPED_INT16 | crate::realm::TYPED_UINT16 => 2,
        crate::realm::TYPED_INT32 | crate::realm::TYPED_UINT32 | crate::realm::TYPED_FLOAT32 => 4,
        _ => 8,
    }
}

fn i32_elements_from(len: usize, mut read: impl FnMut(usize) -> i32) -> ElementsKind {
    if len <= 3 {
        let mut data = [0i32; 3];
        for (i, slot) in data.iter_mut().take(len).enumerate() {
            *slot = read(i);
        }
        return ElementsKind::InlineI32 {
            len: len as u8,
            data,
        };
    }
    ElementsKind::PackedI32((0..len).map(read).collect())
}

fn u32_typed_elements(bytes: &[u8], len: usize) -> ElementsKind {
    let mut ints = Vec::new();
    if len > 3 {
        ints.reserve_exact(len);
    }
    let mut inline = [0i32; 3];
    for (i, c) in bytes.chunks_exact(4).take(len).enumerate() {
        let value = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        if value > i32::MAX as u32 {
            let mut floats = Vec::with_capacity(len);
            if len <= 3 {
                floats.extend(inline[..i].iter().map(|&v| f64::from(v)));
            } else {
                floats.extend(ints.into_iter().map(f64::from));
            }
            floats.push(f64::from(value));
            floats.extend(
                bytes.chunks_exact(4).take(len).skip(i + 1).map(|rest| {
                    f64::from(u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]))
                }),
            );
            return ElementsKind::PackedF64(floats);
        }
        if len <= 3 {
            inline[i] = value as i32;
        } else {
            ints.push(value as i32);
        }
    }
    if len <= 3 {
        ElementsKind::InlineI32 {
            len: len as u8,
            data: inline,
        }
    } else {
        ElementsKind::PackedI32(ints)
    }
}

fn dense_typed_elements(bytes: &[u8], kind: u8, len: usize) -> ElementsKind {
    if len == 0 {
        return ElementsKind::Empty;
    }
    match kind {
        crate::realm::TYPED_UINT8 | crate::realm::TYPED_UINT8_CLAMPED => {
            i32_elements_from(len, |i| i32::from(bytes[i]))
        }
        crate::realm::TYPED_INT8 => i32_elements_from(len, |i| i32::from(bytes[i] as i8)),
        crate::realm::TYPED_INT16 => i32_elements_from(len, |i| {
            let off = i * 2;
            i32::from(i16::from_le_bytes([bytes[off], bytes[off + 1]]))
        }),
        crate::realm::TYPED_UINT16 => i32_elements_from(len, |i| {
            let off = i * 2;
            i32::from(u16::from_le_bytes([bytes[off], bytes[off + 1]]))
        }),
        crate::realm::TYPED_INT32 => i32_elements_from(len, |i| {
            let off = i * 4;
            i32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
        }),
        crate::realm::TYPED_UINT32 => u32_typed_elements(bytes, len),
        crate::realm::TYPED_FLOAT32 => {
            let data = bytes
                .chunks_exact(4)
                .take(len)
                .map(|c| f64::from(f32::from_le_bytes([c[0], c[1], c[2], c[3]])))
                .collect();
            ElementsKind::PackedF64(data)
        }
        crate::realm::TYPED_FLOAT64 => {
            let data = bytes
                .chunks_exact(8)
                .take(len)
                .map(|c| f64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))
                .collect();
            ElementsKind::PackedF64(data)
        }
        _ => ElementsKind::Empty,
    }
}

/// Copies a dense plain typed array up to `max_len` into a new array without charging fuel.
/// Callers cap `max_len` below `DENSE_SPREAD_CHUNK` so small direct copies stay zero-charge.
#[inline(never)]
pub(in crate::vm::iter) fn copy_plain_typed(
    vm: &mut Vm,
    header: ObjHeader,
    max_len: usize,
) -> Option<Value> {
    let plain = header.shape == ShapeId::EMPTY
        && vm.intrinsics.typed_array_protos.contains(&header.proto)
        && super::builtin::typed_array_is_intact(vm);
    let fast = (header.payload >> 32) as u32;
    if !plain || fast == 0 {
        return None;
    }
    let kind = (fast & 0xF) as u8;
    if kind > crate::realm::TYPED_FLOAT64 {
        return None;
    }
    let bytes = vm.heap.array_buffers.full_bytes_raw(fast >> 4)?;
    let len = bytes.len() / typed_elem_size(kind);
    if len > max_len {
        return None;
    }
    let elem_kind = dense_typed_elements(bytes, kind, len);
    Some(super::new_array(vm, elem_kind))
}

/// Copies a dense plain typed array into a new array without per-element property reads.
/// Returns `None` for detached, subarray, resizable, external, or BigInt views.
pub(in crate::vm::iter) fn clone_plain_typed(
    vm: &mut Vm,
    header: ObjHeader,
) -> Result<Option<Value>, JsError> {
    let plain = header.shape == ShapeId::EMPTY
        && vm.intrinsics.typed_array_protos.contains(&header.proto)
        && super::builtin::typed_array_is_intact(vm);
    let fast = (header.payload >> 32) as u32;
    if !plain || fast == 0 {
        return Ok(None);
    }
    let kind = (fast & 0xF) as u8;
    if kind > crate::realm::TYPED_FLOAT64 {
        return Ok(None);
    }
    let elem_size = typed_elem_size(kind);
    let Some(bytes) = vm.heap.array_buffers.full_bytes_raw(fast >> 4) else {
        return Ok(None);
    };
    let len = bytes.len() / elem_size;
    if len >= 16_384 {
        return Ok(None);
    }
    super::charge_dense_spread(vm, len)?;
    let Some(bytes) = vm.heap.array_buffers.full_bytes_raw(fast >> 4) else {
        return Ok(None);
    };
    let elem_kind = dense_typed_elements(bytes, kind, len);
    Ok(Some(super::new_array(vm, elem_kind)))
}

fn try_flatten_dense_typed(vm: &mut Vm, fast: u32, out: &mut Vec<Value>) -> Result<bool, JsError> {
    let kind = (fast & 0xF) as u8;
    let Some(bytes) = vm.heap.array_buffers.full_bytes_raw(fast >> 4) else {
        return Ok(false);
    };
    let len = bytes.len() / typed_elem_size(kind);
    super::iter_gen::reserve_spread(out, len)?;
    super::charge_dense_spread(vm, len)?;
    let Some(bytes) = vm.heap.array_buffers.full_bytes_raw(fast >> 4) else {
        return Ok(false);
    };
    for i in 0..len {
        if let Some(value) = read_dense_typed_elem(bytes, kind, i) {
            out.push(value);
        }
    }
    Ok(true)
}

/// Appends a plain typed array's elements directly without per-element property reads.
/// Falls back to the slow get loop for views that need detached or subarray checks.
pub(in crate::vm::iter) fn flatten_plain_typed(
    vm: &mut Vm,
    id: ObjectId,
    out: &mut Vec<Value>,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    let plain = header.shape == ShapeId::EMPTY
        && vm.intrinsics.typed_array_protos.contains(&header.proto)
        && super::builtin::typed_array_is_intact(vm);
    let fast = (header.payload >> 32) as u32;
    if plain
        && fast != 0
        && (fast & 0xF) as u8 <= crate::realm::TYPED_FLOAT64
        && try_flatten_dense_typed(vm, fast, out)?
    {
        return Ok(true);
    }
    let Some(len) = super::iter_gen::plain_typed_len(vm, id) else {
        return Ok(false);
    };
    super::iter_gen::reserve_spread(out, len as usize)?;
    super::charge_dense_spread(vm, len as usize)?;
    for i in 0..len {
        let item = crate::vm::typed_array_get(vm, id, i).unwrap_or(Value::UNDEFINED);
        super::iter_gen::push_rooted(vm, out, item);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    #[test]
    fn dense_typed_array_iterators_match_v8_including_direct_detach_resize_and_replaced() {
        let script = r#"(() => {
            function collect(it) {
                const r = [];
                for (const v of it) r.push(Object.is(v, -0) ? "-0" : String(v));
                return r.join(",");
            }
            const cases = [];
            for (const ta of [
                new Uint8Array([0, 1, 255]),
                new Uint8ClampedArray([0, 128, 255]),
                new Int8Array([-128, 0, 127]),
                new Int16Array([-32768, 0, 32767]),
                new Uint16Array([0, 65535]),
                new Int32Array([-2147483648, 0, 2147483647]),
                new Uint32Array([0, 4294967295]),
                new Float32Array([-0, 1.5, NaN, Infinity]),
                new Float64Array([-0, -1.25, NaN, -Infinity]),
                new Uint8Array(0),
                new BigInt64Array([-2n, 3n]),
                new Uint8Array([10, 20, 30, 40]).subarray(1, 3),
                (() => {
                    const v = new Uint8Array(new ArrayBuffer(8), 0, 4);
                    v.set([1, 2, 3, 4]);
                    return v;
                })(),
                new Uint8Array([10, 20, 30, 40]).subarray(0, 2),
            ]) {
                const direct = collect(ta);
                const vals = collect(ta.values());
                if (direct !== vals) throw new Error("mismatch " + direct + " vs " + vals);
                cases.push(direct);
            }
            cases.push(collect(new Uint8Array([7, 8]).keys()));
            cases.push(new Array(...new Uint8Array([7, 8]).entries())
                .map(p => p.join(":")).join(","));
            let detOut = [];
            try {
                const b = new ArrayBuffer(4);
                const a = new Uint8Array(b);
                a.set([11, 22, 33, 44]);
                for (const v of a) {
                    detOut.push(v);
                    if (v === 22) b.transfer();
                }
            } catch (e) { detOut.push(e.name); }
            cases.push(detOut.join(","));
            let resFixed = [];
            try {
                const b = new ArrayBuffer(8, { maxByteLength: 16 });
                const a = new Uint8Array(b, 0, 4);
                a.set([1, 2, 3, 4]);
                for (const v of a.values()) {
                    resFixed.push(v);
                    if (v === 2) b.resize(2);
                }
            } catch (e) { resFixed.push(e.name); }
            cases.push(resFixed.join(","));
            let resTrack = [];
            {
                const b = new ArrayBuffer(4, { maxByteLength: 8 });
                const a = new Uint8Array(b);
                a.set([5, 6, 7, 8]);
                for (const v of a) {
                    resTrack.push(v);
                    if (v === 6) b.resize(2);
                }
            }
            cases.push(resTrack.join(","));
            let mutShape = [];
            {
                const a = new Uint8Array([3, 4, 5]);
                const it = a.values();
                for (const v of it) {
                    mutShape.push(v);
                    if (v === 3) it.extra = 99;
                }
            }
            cases.push(mutShape.join(","));
            let repOwn = [];
            {
                const a = new Uint8Array([9, 8]);
                const it = a.values();
                let c = 0;
                it.next = () => c < 2
                    ? { value: 100 + c++, done: false }
                    : { value: undefined, done: true };
                for (const v of it) repOwn.push(v);
            }
            cases.push(repOwn.join(","));
            const a = new Uint8Array([10, 20, 30, 40]);
            const proto = Object.getPrototypeOf(a.values());
            const origNext = proto.next;
            const during = [];
            for (const v of a) {
                during.push(v);
                if (v === 20) proto.next = function() { return { value: 999, done: false }; };
            }
            const after = [];
            let n = 0;
            proto.next = function() {
                return n < 2
                    ? { value: 700 + n++, done: false }
                    : { value: undefined, done: true };
            };
            for (const v of a) after.push(v);
            proto.next = origNext;
            const taProto = Object.getPrototypeOf(Uint8Array.prototype);
            const origIter = taProto[Symbol.iterator];
            taProto[Symbol.iterator] = function() {
                let i = 0;
                return {
                    next() {
                        return i < 2
                            ? { value: 500 + i++, done: false }
                            : { value: undefined, done: true };
                    },
                };
            };
            const repIter = [];
            for (const v of a) repIter.push(v);
            taProto[Symbol.iterator] = origIter;
            cases.push(during.join(","), after.join(","), repIter.join(","));
            return cases.join(" | ");
        })()"#;
        assert_eq!(
            eval_fresh(script).expect("typed array iterators"),
            "0,1,255 | 0,128,255 | -128,0,127 | -32768,0,32767 | 0,65535 | \
             -2147483648,0,2147483647 | 0,4294967295 | -0,1.5,NaN,Infinity | \
             -0,-1.25,NaN,-Infinity |  | -2,3 | 20,30 | 1,2,3,4 | 10,20 | 0,1 | 0:7,1:8 | \
             11,22,TypeError | 1,2,TypeError | 5,6 | 3,4,5 | 100,101 | \
             10,20,30,40 | 700,701 | 500,501"
        );
    }

    #[test]
    fn dense_typed_array_break_then_detach_throws_on_resume() {
        let script = r#"(() => {
            const a = new Uint8Array(64);
            for (let i = 0; i < 64; i++) a[i] = i;
            let s = 0;
            for (const v of a.values()) s += v;
            for (const v of a) s += v;
            const b = new ArrayBuffer(4);
            const u = new Uint8Array(b);
            u.set([1, 2, 3, 4]);
            const it = u.values();
            const got = [];
            for (const v of it) { got.push(v); if (v === 2) break; }
            b.transfer();
            try { for (const v of it) got.push(v); } catch (e) { got.push(e.name); }
            return s + "|" + got.join(",");
        })()"#;
        assert_eq!(
            eval_fresh(script).expect("break detach"),
            "4032|1,2,TypeError"
        );
    }

    #[test]
    fn dense_typed_array_spread_and_from_match_v8() {
        let script = r#"(() => {
  function show(v) {
    return Object.is(v, -0) ? "-0" : String(v);
  }
  function shape(ta) {
    const a = [...ta].map(show);
    const b = Array.from(ta).map(show);
    const c = [9, ...ta, 8].map(show);
    if (a.join(",") !== b.join(",")) throw new Error("spread/from mismatch");
    if (c.join(",") !== ["9", ...a, "8"].join(",")) throw new Error("prefix mismatch");
    return a.join(",");
  }
  const out = [];
  out.push(shape(new Uint8Array(0)));
  out.push(shape(new Uint8Array([7])));
  out.push(shape(new Uint8Array([1, 2, 255])));
  out.push(shape(new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 255])));
  out.push(shape(new Uint8ClampedArray([0, 128, 255, 4])));
  out.push(shape(new Int8Array([-128, -1, 0, 127])));
  out.push(shape(new Int16Array([-32768, 0, 32767, 5])));
  out.push(shape(new Uint16Array([0, 65535, 1, 2])));
  out.push(shape(new Int32Array([-2147483648, 0, 2147483647, -7])));
  out.push(shape(new Uint32Array([0, 1, 2, 3])));
  out.push(shape(new Uint32Array([0, 2147483647, 2147483648, 4294967295])));
  out.push(shape(new Float32Array([-0, 1.5, NaN, Infinity])));
  out.push(shape(new Float64Array([-0, -1.25, NaN, -Infinity])));
  out.push(shape(new BigInt64Array([-2n, 3n])));
  out.push(shape(new Uint16Array([10, 20, 30, 40]).subarray(1, 3)));

  out.push(String(Math.max(...new Uint8Array([4, 9, 2]))));

  const extra = new Uint8Array([4, 5, 6, 7]);
  extra.extra = 99;
  out.push([...extra].join(","));

  const own = new Uint8Array([1, 2]);
  own[Symbol.iterator] = function* () { yield 77; };
  out.push([...own].join(",") + "/" + Array.from(own).join(","));

  const detached = new Uint8Array(new ArrayBuffer(4));
  detached.buffer.transfer();
  let det;
  try {
    det = [...detached].join(",");
  } catch (e) {
    det = e.name;
  }
  out.push(det);

  const rb = new ArrayBuffer(4, { maxByteLength: 8 });
  const rv = new Uint8Array(rb);
  rv.set([1, 2, 3, 4]);
  rb.resize(2);
  out.push([...rv].join(","));

  const taProto = Object.getPrototypeOf(Uint8Array.prototype);
  const origIter = taProto[Symbol.iterator];
  let patched;
  try {
    taProto[Symbol.iterator] = function* () { yield 88; };
    const pa = [...new Uint8Array([1, 2])].join(",");
    const pb = Array.from(new Uint8Array([1, 2])).join(",");
    if (pa !== pb) throw new Error("patched mismatch");
    patched = pa;
  } finally {
    taProto[Symbol.iterator] = origIter;
  }
  out.push(patched);

  return out.join(" | ");
})()
"#;
        assert_eq!(
            eval_fresh(script).expect("dense typed array spread and from"),
            concat!(
                " | 7 | 1,2,255 | 0,1,2,3,4,5,6,7,8,9,10,255 | 0,128,255,4 | ",
                "-128,-1,0,127 | -32768,0,32767,5 | 0,65535,1,2 | ",
                "-2147483648,0,2147483647,-7 | 0,1,2,3 | ",
                "0,2147483647,2147483648,4294967295 | -0,1.5,NaN,Infinity | ",
                "-0,-1.25,NaN,-Infinity | -2,3 | 20,30 | 9 | 4,5,6,7 | ",
                "77/77 | TypeError | 1,2 | 88"
            )
        );
    }

    #[test]
    fn copy_plain_typed_respects_max_len_and_direct_boundaries() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var a1023 = new Uint8Array(1023); a1023[0] = 7; a1023[1022] = 99; \
                 var a1024 = new Uint8Array(1024); \
                 var sub = a1023.subarray(1, 5); \
                 var bi = new BigInt64Array([1n, 2n]); \
                 var extra = new Uint8Array([1, 2]); extra.x = 3;",
            )
            .expect("setup");
        {
            let vm = &mut engine.realm_mut().vm;
            let header_of = |vm: &mut crate::vm::Vm, name: &str| {
                let atom = vm.atoms.intern(name);
                let id = vm
                    .global_binding(atom)
                    .expect(name)
                    .value
                    .as_object()
                    .expect("object");
                vm.heap.header(id)
            };
            let h1023 = header_of(vm, "a1023");
            let h1024 = header_of(vm, "a1024");
            let hsub = header_of(vm, "sub");
            let hbi = header_of(vm, "bi");
            let hextra = header_of(vm, "extra");

            let copied = super::copy_plain_typed(vm, h1023, 1023);
            let copied_id = copied.and_then(|v| v.as_object()).expect("direct 1023");
            let eid = vm.heap.elements_of(copied_id).expect("elements");
            assert_eq!(vm.heap.elements.len(eid), 1023);
            assert!(super::copy_plain_typed(vm, h1024, 1023).is_none());
            assert!(super::copy_plain_typed(vm, hsub, 1023).is_none());
            assert!(super::copy_plain_typed(vm, hbi, 1023).is_none());
            assert!(super::copy_plain_typed(vm, hextra, 1023).is_none());
        }

        let script = r#"(() => {
  const out = [];
  for (const n of [0, 1, 3, 4, 1023, 1024, 16384]) {
    const ta = new Uint16Array(n);
    for (let i = 0; i < n; i++) ta[i] = (i * 3 + 1) & 0xffff;
    const s = [...ta];
    const f = Array.from(ta);
    if (!Array.isArray(s) || !Array.isArray(f)) throw new Error("not array " + n);
    if (s.length !== n || f.length !== n) throw new Error("len " + n);
    if (n > 0 && (s[0] !== ta[0] || f[0] !== ta[0] || s[n - 1] !== ta[n - 1] || f[n - 1] !== ta[n - 1])) {
      throw new Error("edge " + n);
    }
    out.push(n + ":" + (n ? s[0] + "," + s[n - 1] : "empty"));
  }
  const small = new Uint8Array([2, 4, 6]);
  out.push(Array.from(small, (x) => x + 1).join(","));
  out.push(Array.from(small, undefined).join(","));
  function Sub(len) { this.len = len; }
  const subInst = Array.from.call(Sub, small);
  out.push((subInst instanceof Sub) + ":" + subInst[0] + "," + subInst[2]);
  const detached = new Uint8Array(new ArrayBuffer(4));
  detached.buffer.transfer();
  let detErr = "none";
  try { Array.from(detached); } catch (e) { detErr = e.name; }
  out.push(detErr);
  return out.join(" | ");
})()"#;
        assert_eq!(
            eval_fresh(script).expect("typed array direct boundaries"),
            "0:empty | 1:1,1 | 3:1,7 | 4:1,10 | 1023:1,3067 | 1024:1,3070 | 16384:1,49150 | 3,5,7 | 2,4,6 | true:2,6 | TypeError"
        );
    }
}
