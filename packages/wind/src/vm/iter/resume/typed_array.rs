// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! In-loop `ArrayIterator` step for dense local fixed-length `TypedArray`s.
//! Falls back to `exec_ext` on detach, resize, external buffers, or bad iterator state.

use crate::heap::ObjectKind;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, sign_extend_24};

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
pub(super) fn step(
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
    let Some(bytes) = vm.heap.array_buffers.bytes_raw(fast >> 4) else {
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
}
