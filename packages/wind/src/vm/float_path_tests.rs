// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use super::{compare_fast, fast_add, fast_add_imm, fast_div, fast_mul, fast_mul_imm, fast_sub};
use crate::compiler::bytecode::Opcode;
use crate::value::{CANON_NAN, SymbolId, Value};

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn double_helpers_keep_canonical_f64_and_div_packs_exact_i32() {
    let sum = fast_add(Value::from_f64(1.5), Value::from_f64(0.5)).expect("add");
    assert!(sum.is_f64() && sum.as_f64() == Some(2.0));
    assert_eq!(
        fast_add(Value::from_i32(1), Value::from_i32(2)),
        Some(Value::from_i32(3))
    );
    let diff = fast_sub(Value::from_f64(2.5), Value::from_f64(0.5)).expect("sub");
    assert!(diff.is_f64() && diff.as_f64() == Some(2.0));
    let prod = fast_mul(Value::from_f64(0.5), Value::from_i32(4)).expect("mul");
    assert!(prod.is_f64() && prod.as_f64() == Some(2.0));
    let imm_prod = fast_mul_imm(Value::from_f64(0.5), 4).expect("mul imm");
    assert!(imm_prod.is_f64() && imm_prod.as_f64() == Some(2.0));
    let nan = fast_add(
        Value::from_f64(f64::INFINITY),
        Value::from_f64(f64::NEG_INFINITY),
    )
    .expect("inf-inf");
    assert_eq!(nan.to_bits(), CANON_NAN);

    assert_eq!(
        fast_div(Value::from_i32(16), Value::from_i32(8)),
        Some(Value::from_i32(2))
    );
    let neg_zero = fast_div(Value::from_i32(0), Value::from_i32(-1)).expect("0/-1");
    assert_eq!(neg_zero.to_bits(), (-0.0f64).to_bits());
    let div_nan = fast_div(Value::from_i32(0), Value::from_i32(0)).expect("0/0");
    assert_eq!(div_nan.to_bits(), CANON_NAN);

    let keep = fast_add_imm(Value::from_f64(-0.0), 0, true).expect("update -0");
    assert_eq!(keep.to_bits(), (-0.0f64).to_bits());
    let plus = fast_add_imm(Value::from_f64(-0.0), 0, false).expect("add -0+0");
    assert_eq!(plus.to_bits(), (0.0f64).to_bits());
    let shifted = fast_add_imm(Value::from_f64(1.25), 97, false).expect("add97");
    assert!(shifted.is_f64() && shifted.as_f64() == Some(98.25));
    assert_eq!(fast_add_imm(Value::UNDEFINED, 1, false), None);
}

#[test]
fn compare_fast_answers_undefined_and_defers_coercions() {
    let sym = Value::from_symbol(SymbolId(0));
    for op in [Opcode::Lt, Opcode::Le] {
        for (left, right) in [
            (Value::from_f64(1.5), Value::UNDEFINED),
            (Value::from_i32(0), Value::UNDEFINED),
            (Value::from_f64(f64::NAN), Value::UNDEFINED),
            (Value::UNDEFINED, Value::from_f64(1.5)),
            (Value::UNDEFINED, Value::from_i32(0)),
            (Value::UNDEFINED, Value::UNDEFINED),
        ] {
            assert_eq!(
                compare_fast(op, left, right),
                Some(false),
                "{op:?} {left:?} {right:?}"
            );
        }
        for (left, right) in [
            (Value::from_i32(-1), Value::NULL),
            (Value::NULL, Value::from_i32(1)),
            (Value::UNDEFINED, Value::NULL),
            (Value::from_f64(1.0), Value::TRUE),
            (Value::UNDEFINED, sym),
            (Value::from_f64(1.0), sym),
        ] {
            assert_eq!(
                compare_fast(op, left, right),
                None,
                "{op:?} {left:?} {right:?}"
            );
        }
    }
}

#[test]
fn whole_numbers_stored_as_doubles_behave_like_integers_everywhere() {
    let source = r#"(() => {
        const add = (a, b) => a + b;
        const sub = (a, b) => a - b;
        const mul = (a, b) => a * b;
        const div = (a, b) => a / b;
        const two = add(1.5, 0.5);
        const four = mul(0.5, 8);
        const zero = sub(0.5, 0.5);
        const negZero = mul(-0.5, 0);
        function sw(v) {
            switch (v) {
                case 0: return "z";
                case 1: return "one";
                case 2: return "two";
                case 3: return "three";
                case 4: return "four";
                default: return "miss";
            }
        }
        const m = new Map([[2, "m2"], [0, "m0"]]);
        const s = new Set([2, 0]);
        const arr = [10, 20, 30, 40];
        arr[two] = four;
        const i32 = new Int32Array(2);
        i32[0] = four;
        const f64 = new Float64Array(2);
        f64[0] = two;
        f64[1] = negZero;
        return [
            two === 2, two !== 2, two == 2, Object.is(two, 2),
            Object.is(zero, 0), Object.is(negZero, -0), Object.is(negZero, 0),
            typeof two, sw(two), sw(four), sw(negZero),
            m.get(two), m.get(negZero), s.has(two), s.has(negZero),
            String(four), "" + four, JSON.stringify([four, zero, negZero]),
            arr[two], i32[0], f64[0], Object.is(f64[1], -0),
            two << 3, four | 1, "abcdef".charCodeAt(div(16, 8)),
            "abcdef".charCodeAt(two),
        ].join("|");
    })()"#;
    let expected = concat!(
        "true|false|true|true|true|true|false|number|two|four|z|m2|m0|",
        "true|true|4|4|[4,0,0]|4|4|2|true|16|5|99|99"
    );
    assert_eq!(eval(source), expected);
}

#[test]
fn ordered_comparisons_with_undefined_and_coercions_match_v8() {
    let source = r#"(() => {
        const log = [];
        const probe = (tag, val) => ({ valueOf() { log.push(tag); return val; } });
        const vals = [1.5, 0, NaN, undefined];
        const cmp = [];
        for (const v of vals) {
            let b = 0;
            if (v < undefined) b |= 1;
            if (v <= undefined) b |= 2;
            if (v > undefined) b |= 4;
            if (v >= undefined) b |= 8;
            if (undefined < v) b |= 16;
            if (undefined <= v) b |= 32;
            if (undefined > v) b |= 64;
            if (undefined >= v) b |= 128;
            cmp.push(
                (v < undefined) || (v <= undefined) || (v > undefined) ||
                (v >= undefined) || b !== 0
            );
        }
        const nullCmp = [
            -1 < null, null < 1, 0 <= null, 0 >= null, 0 < null, null < 0,
        ];
        const side = [
            undefined < probe("a", 1),
            probe("b", 1) < undefined,
            1.5 < probe("c", 2),
            probe("d", 2) <= 1.5,
        ];
        const symErr = [];
        for (const fn of [
            () => 1.5 < Symbol(),
            () => undefined < Symbol(),
            () => Symbol() <= undefined,
        ]) {
            try { fn(); symErr.push("ok"); }
            catch (e) { symErr.push(e.name); }
        }
        return [
            cmp.join(","), nullCmp.join(","), side.join(","),
            log.join(","), symErr.join(","),
        ].join("|");
    })()"#;
    let expected = concat!(
        "false,false,false,false|true,true,true,true,false,false|",
        "false,false,true,false|a,b,c,d|TypeError,TypeError,TypeError"
    );
    assert_eq!(eval(source), expected);
}

#[test]
fn add_int_imm_and_update_numeric_on_doubles_preserve_signs_and_nan() {
    let source = r#"(() => {
        function add97(x) { return x + 97; }
        function add0(x) { return x + 0; }
        function postInc(x) { const old = x++; return [old, x]; }
        function postDec(x) { const old = x--; return [old, x]; }
        function preInc(x) { const now = ++x; return [now, x]; }
        const p0 = postInc(-0);
        const d0 = postDec(-0);
        const p1 = postInc(1.5);
        const pm1 = postInc(-1.0);
        const d1 = postDec(1.0);
        const pn = postInc(NaN);
        const pi = postInc(Infinity);
        const pb = postDec(2147483648);
        const sumLoop = [];
        for (let d = 0.5; d < 3.5; d++) sumLoop.push(d);
        return [
            add97(12.5), Object.is(add0(-0), 0), Object.is(add0(-0), -0),
            Object.is(p0[0], -0), p0[1], Object.is(d0[0], -0), d0[1],
            p1[0], p1[1], Object.is(pm1[1], 0), Object.is(d1[1], 0),
            Number.isNaN(pn[0]) && Number.isNaN(pn[1]),
            pi[0] === Infinity && pi[1] === Infinity,
            pb[0], pb[1], preInc(-0)[0], sumLoop.join(","),
        ].join("|");
    })()"#;
    let expected = concat!(
        "109.5|true|false|true|1|true|-1|1.5|2.5|true|true|true|true|",
        "2147483648|2147483647|1|0.5,1.5,2.5"
    );
    assert_eq!(eval(source), expected);
}
