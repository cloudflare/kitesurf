// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline Float32Array elements must match the property protocol bit for bit, because a caller
//! cannot tell which of the two served an access.

use alloc::vec;

use crate::DefaultHost;
use crate::compiler::bytecode::{Opcode, VerifiedChunkBody, encode_abx};
use crate::realm::Realm;
use crate::value::{CANON_NAN, ObjectId, Value};
use crate::vm::call::push_entry_frame;
use crate::vm::dispatch_cold::{fast_get_elem, fast_set_elem};
use crate::vm::property::{typed_array_get, typed_array_set_numeric};

struct Fixture {
    realm: Realm,
    floats: ObjectId,
    words: ObjectId,
}

impl Fixture {
    fn new() -> Self {
        let mut realm = Realm::new().expect("realm");
        let mut global = |source: &str| {
            let value = realm.vm.eval_source(source, &mut DefaultHost);
            value.expect("eval").as_object().expect("object")
        };
        let floats = global("var floats = new Float32Array(2); floats");
        let words = global("var words = new Uint32Array(floats.buffer); words");
        let code = vec![encode_abx(Opcode::Return, 0, 0)];
        let chunk = realm
            .vm
            .register_chunk(VerifiedChunkBody::verified_for_test(super::body(1, code)));
        push_entry_frame(&mut realm.vm, chunk, Value::UNDEFINED, &[]).expect("frame");
        Self {
            realm,
            floats,
            words,
        }
    }

    fn fast_get(&mut self, index: i32) -> Option<Value> {
        let vm = &mut self.realm.vm;
        let target = Value::from_object(self.floats);
        fast_get_elem(vm, target, Value::from_i32(index))
    }

    fn fast_set(&mut self, index: i32, value: Value) -> bool {
        let vm = &mut self.realm.vm;
        let target = Value::from_object(self.floats);
        fast_set_elem(vm, target, Value::from_i32(index), value)
    }

    fn slow_set(&mut self, target: ObjectId, index: f64, value: Value) {
        let vm = &mut self.realm.vm;
        let set = typed_array_set_numeric(vm, &mut DefaultHost, target, index, value);
        assert!(set.expect("set"));
    }

    fn word(&mut self, index: u32) -> u32 {
        let value = typed_array_get(&mut self.realm.vm, self.words, index);
        value.and_then(Value::as_f64).expect("word") as u32
    }
}

#[test]
fn float32_inline_writes_round_like_the_property_protocol() {
    let half_ulp = 2f64.powi(-24);
    let overflow_tie = f64::from(f32::MAX) + 2f64.powi(103);
    let underflow_tie = 2f64.powi(-150);
    let below = |value: f64| f64::from_bits(value.to_bits() - 1);
    let above = |value: f64| f64::from_bits(value.to_bits() + 1);
    let cases = [
        (Value::from_i32(0), 0x0000_0000),
        (Value::from_i32(1), 0x3F80_0000),
        (Value::from_i32(-1), 0xBF80_0000),
        (Value::from_i32(16_777_217), 0x4B80_0000),
        (Value::from_i32(16_777_219), 0x4B80_0002),
        (Value::from_i32(i32::MAX), 0x4F00_0000),
        (Value::from_i32(i32::MIN), 0xCF00_0000),
        (Value::from_f64(1.0), 0x3F80_0000),
        (Value::from_f64(-0.0), 0x8000_0000),
        (Value::from_f64(0.1), 0x3DCC_CCCD),
        (Value::from_f64(16_777_217.0), 0x4B80_0000),
        (Value::from_f64(4_294_967_295.0), 0x4F80_0000),
        (Value::from_f64(1.0 + half_ulp), 0x3F80_0000),
        (Value::from_f64(above(1.0 + half_ulp)), 0x3F80_0001),
        (Value::from_f64(1.0 + 3.0 * half_ulp), 0x3F80_0002),
        (Value::from_f64(below(overflow_tie)), 0x7F7F_FFFF),
        (Value::from_f64(overflow_tie), 0x7F80_0000),
        (Value::from_f64(-1e300), 0xFF80_0000),
        (Value::from_f64(f64::INFINITY), 0x7F80_0000),
        (Value::from_f64(f64::NEG_INFINITY), 0xFF80_0000),
        (Value::from_f64(2f64.powi(-127)), 0x0040_0000),
        (Value::from_f64(underflow_tie), 0x0000_0000),
        (Value::from_f64(-underflow_tie), 0x8000_0000),
        (Value::from_f64(above(underflow_tie)), 0x0000_0001),
        (Value::from_f64(f64::NAN), 0x7FC0_0000),
    ];
    let mut fixture = Fixture::new();
    for (value, bits) in cases {
        fixture.slow_set(fixture.floats, 0.0, value);
        assert!(fixture.fast_set(1, value), "{value:?}");
        assert_eq!(fixture.word(0), bits, "protocol {value:?}");
        assert_eq!(fixture.word(1), bits, "inline {value:?}");
    }
}

/// The NaN patterns from `0xFFC8_0000` to `0xFFF8_0007` widen to bits that this engine uses as
/// tags for `undefined`, objects and integers, so a raw widening would forge those values.
#[test]
fn float32_inline_reads_match_the_property_protocol() {
    let patterns = [
        0x0000_0000_u32,
        0x8000_0000,
        0x0000_0001,
        0x8000_0001,
        0x007F_FFFF,
        0x0080_0000,
        0x3F80_0000,
        0xBF80_0000,
        0x3DCC_CCCD,
        0x4B80_0000,
        0x4B80_0001,
        0x4EFF_FFFF,
        0x4F00_0000,
        0xCF00_0000,
        0x7F7F_FFFF,
        0xFF7F_FFFF,
        0x7F80_0000,
        0xFF80_0000,
        0x7FC0_0000,
        0x7F80_0001,
        0xFF80_0001,
        0xFFC8_0000,
        0xFFE8_0001,
        0xFFF8_0007,
        0xFFFF_FFFF,
    ];
    let mut fixture = Fixture::new();
    for bits in patterns {
        let word = Value::from_number(f64::from(bits));
        fixture.slow_set(fixture.words, 1.0, word);
        let slow = typed_array_get(&mut fixture.realm.vm, fixture.floats, 1).expect("protocol");
        let fast = fixture.fast_get(1).expect("inline read");
        assert_eq!(fast.to_bits(), slow.to_bits(), "{bits:#010X}");
        let number = f32::from_bits(bits);
        if number.is_nan() {
            assert_eq!(fast.to_bits(), CANON_NAN, "{bits:#010X}");
            continue;
        }
        let read = fast.as_f64().expect("number");
        assert_eq!(read.to_bits(), f64::from(number).to_bits(), "{bits:#010X}");
    }
}

#[test]
fn float32_inline_paths_leave_conversions_to_the_property_protocol() {
    let mut fixture = Fixture::new();
    assert_eq!(fixture.fast_get(2), Some(Value::UNDEFINED));
    assert!(fixture.fast_set(2, Value::from_f64(1.5)));
    let object = Value::from_object(fixture.words);
    for value in [Value::UNDEFINED, Value::NULL, Value::TRUE, object] {
        assert!(!fixture.fast_set(0, value));
        assert!(!fixture.fast_set(2, value));
    }
    assert_eq!((fixture.word(0), fixture.word(1)), (0, 0));
}

fn check(source: &str, expected: &str) {
    let result = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(result, expected, "{source}");
}

#[test]
fn float32_hot_loops_match_string_keyed_access() {
    check(
        r#"(() => {
          const buffer = new ArrayBuffer(8);
          const floats = new Float32Array(buffer), words = new Uint32Array(buffer);
          const zero = String(0), one = String(1);
          const values = [0, -0, NaN, Infinity, -Infinity, 1, -1, 0.1, 1e-45, 5e-324, 1e-40, 3.4e38,
            3.5e38, -1e300, 16777217, 16777219, 2147483647, -2147483648, 4294967295, 2 ** 53];
          let bad = 0;
          for (let i = 0; i < 400; i++) {
            const value = values[i % values.length];
            floats[0] = value;
            floats[one] = value;
            const read = floats[0];
            if (words[0] !== words[1] || !Object.is(read, floats[zero])) bad++;
            if (!Object.is(read, Math.fround(value))) bad++;
          }
          return bad;
        })()"#,
        "0",
    );
    check(
        r#"(() => {
          const buffer = new ArrayBuffer(4), ints = new Int32Array(buffer);
          const floats = new Float32Array(buffer), words = new Uint32Array(buffer);
          const payloads = [0x7fc00000, 0x7f800001, 0xffc80000, 0xffe80001, 0xfff80007, 0xffffffff];
          let bad = 0;
          for (let i = 0; i < 300; i++) {
            const payload = payloads[i % payloads.length];
            words[0] = payload;
            const read = floats[0];
            if (words[0] !== payload || ints[0] !== (payload | 0)) bad++;
            if (typeof read !== "number" || read === read || !Object.is(read + 1, NaN)) bad++;
          }
          return bad;
        })()"#,
        "0",
    );
}

#[test]
fn float32_hot_loops_see_detached_and_resized_buffers() {
    check(
        r#"(() => {
          const buffer = new ArrayBuffer(16), floats = new Float32Array(buffer);
          let kept = 0, gone = 0;
          for (let i = 0; i < 300; i++) {
            if (i === 150) buffer.transfer();
            floats[1] = i + 0.5;
            if (floats[1] === i + 0.5) kept++;
            if (floats[1] === undefined) gone++;
          }
          return [kept, gone, floats.length].join();
        })()"#,
        "150,150,0",
    );
    check(
        r#"(() => {
          const buffer = new ArrayBuffer(16, { maxByteLength: 32 });
          const fixed = new Float32Array(buffer, 4, 3), tracking = new Float32Array(buffer, 4);
          tracking[0] = 2.5;
          const probe = (size) => {
            buffer.resize(size);
            let seen = "";
            for (let i = 0; i < 200; i++) {
              if (size < 16) fixed[0] = 9;
              const reads = [fixed[0], fixed[2], tracking[0], tracking[2], tracking[6]];
              seen = reads.map(String).join() + "," + tracking.length;
            }
            return seen;
          };
          return [16, 12, 32, 2, 32].map(probe).join("|");
        })()"#,
        "2.5,0,2.5,0,undefined,3|undefined,undefined,2.5,undefined,undefined,2|2.5,0,2.5,0,0,7|\
         undefined,undefined,undefined,undefined,undefined,0|0,0,0,0,0,7",
    );
}

#[test]
fn float32_hot_loops_keep_conversion_order_and_view_bounds() {
    check(
        r#"(() => {
          const buffer = new ArrayBuffer(8), floats = new Float32Array(buffer), log = [];
          let calls = 0;
          const nested = { valueOf() { calls++; floats[0] = 7; return 0.5; } };
          for (let i = 0; i < 100; i++) {
            floats[0] = nested;
            if (floats[0] !== 0.5) log.push("lost");
            floats[5] = nested;
          }
          log.push(calls, floats[0]);
          for (const value of ["2.5", null, undefined, true]) {
            floats[0] = value;
            log.push(floats[0]);
          }
          for (const value of [1n, Symbol()]) {
            try { floats[0] = value; } catch (error) { log.push(error.name); }
          }
          log.push(floats[0]);
          floats[0] = { valueOf() { buffer.transfer(); return 3; } };
          log.push(String(floats[0]), floats.length);
          return log.join();
        })()"#,
        "200,7,2.5,0,NaN,1,TypeError,TypeError,1,undefined,0",
    );
    check(
        r#"(() => {
          const bytes = new Uint8Array(16).fill(255), floats = new Float32Array(bytes.buffer, 4, 2);
          for (let i = 0; i < 200; i++) {
            floats[0] = i;
            floats[1] = -i;
            floats[2] = floats[-1] = 5;
            floats[0] += 0.5;
            floats[1]--;
          }
          const guard = [...bytes.slice(0, 4), ...bytes.slice(12)].every((byte) => byte === 255);
          return [floats[0], floats[1], String(floats[2]), String(floats[-1]), guard].join();
        })()"#,
        "199.5,-200,undefined,undefined,true",
    );
}

/// Every kind has its own way in the interpreter loop. The last value of each row is the byte
/// behind the view, which a write past its end must not reach.
#[test]
fn every_kind_of_view_reads_what_it_stores() {
    let source = "[Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array,
            Uint32Array, Float32Array, Float64Array].map((View) => {
        const a = new View(new ArrayBuffer(32), 8, 2);
        a[0] = -1; a[1] = 300; a[2] = 7;
        const end = 8 + 2 * View.BYTES_PER_ELEMENT;
        return [a[0], a[1], a[2], new Uint8Array(a.buffer)[end]].join('/') }).join()";
    assert_eq!(
        crate::eval_fresh(source).expect("eval"),
        "-1/44//0,255/44//0,0/255//0,-1/300//0,65535/300//0,-1/300//0,4294967295/300//0,-1/300//0,-1/300//0"
    );
}

#[test]
fn zero_offset_typed_arrays_cover_every_kind_subrange_detach_resizable_and_immutable() {
    check(
        r#"[Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array,
            Uint32Array, Float32Array, Float64Array].map((View) => {
            const a = new View(new ArrayBuffer(32), 0, 2);
            a[0] = -1; a[1] = 300; a[2] = 7;
            const end = 2 * View.BYTES_PER_ELEMENT;
            return [a[0], a[1], a[2], new Uint8Array(a.buffer)[end]].join('/');
        }).join()"#,
        concat!(
            "-1/44//0,255/44//0,0/255//0,-1/300//0,65535/300//0,-1/300//0,",
            "4294967295/300//0,-1/300//0,-1/300//0"
        ),
    );
    check(
        r#"(() => {
            const buf = new ArrayBuffer(16), ta = new Int32Array(buf);
            ta[1] = 46;
            for (let i = 0; i < 200; i++) ta[0] = i;
            const before = ta[1];
            buf.transfer();
            let valueOfCalls = 0;
            ta[0] = { valueOf() { valueOfCalls++; return 9; } };
            const afterWrite = ta[0];
            return [before, String(ta[0]), String(ta[1]), String(afterWrite), valueOfCalls].join();
        })()"#,
        "46,undefined,undefined,undefined,1",
    );
    check(
        r#"(() => {
            const buf = new ArrayBuffer(16, { maxByteLength: 32 }), rt = new Int32Array(buf);
            rt[1] = 12;
            for (let i = 0; i < 200; i++) rt[0] = 77;
            const before = rt[0];
            buf.resize(8);
            const shrunk = rt[3];
            buf.resize(32);
            rt[3] = 88;
            return [before, String(shrunk), rt[1], rt[3]].join();
        })()"#,
        "77,undefined,12,88",
    );
    let immutable = r#"(() => {
        const buf = new ArrayBuffer(4);
        new Int32Array(buf)[0] = 5;
        const ta = new Int32Array(buf.transferToImmutable());
        const read = ta[0];
        let strictErr = '';
        (function() { "use strict"; try { ta[0] = 7; } catch (e) { strictErr = e.name; } })();
        return [read, strictErr, ta[0]].join();
    })()"#;
    assert_eq!(
        crate::eval_fresh_with_options(immutable, crate::RealmOptions::with_proposals())
            .expect("eval"),
        "5,TypeError,5",
    );
}

#[test]
fn externalizing_a_buffer_clears_its_views_fast_payload_tag() {
    let mut fixture = Fixture::new();
    let (floats, words) = (fixture.floats, fixture.words);
    assert_ne!(fixture.realm.vm.heap.header(floats).payload >> 32, 0);
    assert_ne!(fixture.realm.vm.heap.header(words).payload >> 32, 0);
    let buf = {
        let vm = &mut fixture.realm.vm;
        let raw = vm.heap.header(floats).payload as u32;
        vm.heap
            .typed_arrays
            .get_raw(raw)
            .and_then(|view| view.buffer)
            .expect("buffer")
    };
    crate::builtins::typed_array::view::externalize_buffer(
        &mut fixture.realm.vm,
        buf,
        crate::host::HostHandle::new(1),
        8,
    );
    assert_eq!(fixture.realm.vm.heap.header(floats).payload >> 32, 0);
    assert_eq!(fixture.realm.vm.heap.header(words).payload >> 32, 0);
    assert_eq!(fixture.fast_get(0), None);
}

#[test]
fn packed_full_buffer_views_guard_partial_zero_oob_detach_and_dataview() {
    let mut realm = Realm::new().expect("realm");
    let (full, part, zero, dv) = {
        let mut eval = |source: &str| {
            realm
                .vm
                .eval_source(source, &mut DefaultHost)
                .expect("eval")
                .as_object()
                .expect("object")
        };
        eval("var buf = new ArrayBuffer(16); buf");
        let full = eval("var full = new Uint32Array(buf); full");
        let part = eval("var part = new Uint32Array(buf, 0, 2); part");
        let zero = eval("var zero = new Uint8Array(new ArrayBuffer(0)); zero");
        let dv = eval("var dv = new DataView(buf); dv");
        (full, part, zero, dv)
    };
    let vm = &mut realm.vm;
    assert_ne!(vm.heap.header(full).payload >> 32, 0);
    assert_eq!(vm.heap.header(part).payload >> 32, 0);
    assert_ne!(vm.heap.header(zero).payload >> 32, 0);
    assert_eq!(
        ((vm.heap.header(dv).payload >> 32) as u32 & 0xF),
        crate::builtins::typed_array::view::FAST_DATA_VIEW
    );
    assert_eq!(
        fast_get_elem(vm, Value::from_object(dv), Value::from_i32(0)),
        None
    );
    assert!(!fast_set_elem(
        vm,
        Value::from_object(dv),
        Value::from_i32(0),
        Value::from_i32(42),
    ));

    check(
        r#"(() => {
          const buf = new ArrayBuffer(16);
          const full = new Uint32Array(buf);
          full.set([10, 20, 30, 40]);
          const part = new Uint32Array(buf, 0, 2);
          let sum = 0;
          for (let i = 0; i < 4; i++) {
            const v = part[i];
            if (v !== undefined) sum += v;
            part[i] = 99 + i;
          }
          return [sum, part[0], part[1], String(part[2]), full[2], full[3]].join(",");
        })()"#,
        "30,99,100,undefined,30,40",
    );
    check(
        r#"(() => {
          "use strict";
          const z = new Uint8Array(0);
          z[0] = 7;
          return [String(z[0]), z.length].join(",");
        })()"#,
        "undefined,0",
    );
    check(
        r#"(() => {
          const i8 = new Int8Array(2);
          const u8 = new Uint8Array(2);
          const u8c = new Uint8ClampedArray(3);
          const i16 = new Int16Array(2);
          const u16 = new Uint16Array(2);
          const i32 = new Int32Array(2);
          const u32 = new Uint32Array(2);
          const f32 = new Float32Array(2);
          const f64 = new Float64Array(2);
          for (let i = 0; i < 3; i++) {
            i8[i] = -5 + i;
            u8[i] = 250 + i;
            u8c[i] = i === 0 ? -10 : i === 1 ? 300 : 42;
            i16[i] = -1000 + i;
            u16[i] = 65000 + i;
            i32[i] = -100000 + i;
            u32[i] = -1 + i;
            f32[i] = 1.5 + i;
            f64[i] = 2.25 + i;
          }
          u8c[2] = 1.7;
          i32[1] = 1.9;
          const buf = new ArrayBuffer(8);
          const det = new Int32Array(buf);
          det[0] = 11;
          det[0] = { valueOf() { buf.transfer(); return 99; } };
          return [
            i8[0], String(i8[2]),
            u8[0], String(u8[2]),
            u8c[0], u8c[1], u8c[2], String(u8c[3]),
            i16[0], String(i16[2]),
            u16[0], String(u16[2]),
            i32[0], i32[1], String(i32[2]),
            u32[0], String(u32[2]),
            f32[0], String(f32[2]),
            f64[0], String(f64[2]),
            String(det[0]), det.length
          ].join(",");
        })()"#,
        concat!(
            "-5,undefined,250,undefined,0,255,2,undefined,-1000,undefined,65000,undefined,",
            "-100000,1,undefined,4294967295,undefined,1.5,undefined,2.25,undefined,",
            "undefined,0"
        ),
    );
    check(
        r#"(() => {
          const buf = new ArrayBuffer(16);
          const dv = new DataView(buf);
          const before = String(dv[0]);
          dv[0] = 42;
          const prop = dv[0];
          const byte0 = new Uint8Array(buf)[0];
          dv.setFloat64(0, 3.5, true);
          const got = dv.getFloat64(0, true);
          return [before, prop, byte0, got].join(",");
        })()"#,
        "undefined,42,0,3.5",
    );
}
