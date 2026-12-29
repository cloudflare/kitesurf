// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use super::{compare_fast, fast_add, fast_add_imm, fast_div, fast_mul, fast_mul_imm, fast_sub};
use crate::compiler::bytecode::Opcode;
use crate::value::{CANON_NAN, SymbolId, TAG_SPECIAL, Value};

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
    assert!(nan.is_f64() && nan.as_f64_unchecked().is_nan());
    #[cfg(not(all(target_arch = "x86_64", not(kani))))]
    assert_eq!(nan.to_bits(), CANON_NAN);
    #[cfg(all(target_arch = "x86_64", not(kani)))]
    assert_eq!(nan.to_bits() & 0x7FFF_FFFF_FFFF_FFFF, CANON_NAN);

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

#[test]
fn arithmetic_nan_matches_canonical_nan_everywhere() {
    let source = r#"(() => {
        const sub = (a, b) => a - b;
        const add = (a, b) => a + b;
        const mul = (a, b) => a * b;
        const n = sub(Infinity, Infinity);
        const nAdd = add(Infinity, -Infinity);
        const nMul = mul(0, Infinity);
        const sLit = new Set([NaN, n, nAdd, nMul]);
        const sBoxed = new Set(["x", NaN, n]);
        const sIter = new Set((function* () { yield NaN; yield n; yield nMul; })());
        const sAdd = new Set();
        sAdd.add(n);
        sAdd.add(NaN);
        sAdd.add(nAdd);
        const m1 = new Map([[NaN, "a"]]);
        const m2 = new Map([[n, "b"]]);
        const before = [
            sLit.size, sBoxed.size, sIter.size, sAdd.size,
            sLit.has(NaN), sLit.has(n), sAdd.has(NaN), sAdd.has(n),
            m1.get(n), m1.get(nAdd), m1.get(nMul), m2.get(NaN), m2.get(n),
        ];
        for (let i = 0; i < 16; i++) {
            m1.set(i, i);
            m2.set(i, i);
            sAdd.add(i);
        }
        sAdd.add(NaN);
        const arr = [1, n, 2];
        const boxed = ["x", n, "y"];
        return before.concat([
            sAdd.size, sAdd.has(NaN), sAdd.has(n), m1.get(n), m2.get(NaN),
            arr.includes(NaN), arr.includes(n), arr.indexOf(NaN), arr.indexOf(n),
            boxed.includes(NaN), boxed.includes(n), boxed.indexOf(NaN), boxed.indexOf(n),
            Object.is(NaN, n), Object.is(n, nAdd), Object.is(n, nMul),
            n !== n, n === n, n === NaN, n !== NaN, Number.isNaN(n),
        ]).join("|");
    })()"#;
    let expected = concat!(
        "1|2|1|1|",
        "true|true|true|true|",
        "a|a|a|b|b|",
        "17|true|true|a|b|",
        "true|true|-1|-1|",
        "true|true|-1|-1|",
        "true|true|true|",
        "true|false|false|true|true"
    );
    assert_eq!(eval(source), expected);
}

#[test]
fn from_arith_f64_preserves_tag_safety_and_edge_cases() {
    let check_nan = |label: &str, value: Value| {
        assert!(value.is_f64(), "{label}: not f64 ({value:?})");
        assert!(value.is_number(), "{label}: not number ({value:?})");
        assert!(value.to_bits() < TAG_SPECIAL, "{label}: forged tag");
        assert!(value.as_f64_unchecked().is_nan(), "{label}: not NaN");
        #[cfg(not(all(target_arch = "x86_64", not(kani))))]
        assert_eq!(value.to_bits(), CANON_NAN, "{label}: expected CANON_NAN");
        #[cfg(all(target_arch = "x86_64", not(kani)))]
        assert_eq!(
            value.to_bits() & 0x7FFF_FFFF_FFFF_FFFF,
            CANON_NAN,
            "{label}: non-zero NaN payload"
        );
    };

    let inf = Value::from_f64(f64::INFINITY);
    let neg_inf = Value::from_f64(f64::NEG_INFINITY);
    let zero = Value::from_f64(0.0);
    let neg_zero = Value::from_f64(-0.0);
    let canon_nan = Value::from_f64(f64::NAN);

    let sub_nan = fast_sub(inf, inf).expect("inf-inf");
    let add_nan = fast_add(inf, neg_inf).expect("inf+-inf");
    let mul_nan = fast_mul(zero, inf).expect("0*inf");
    let neg_mul_nan = fast_mul(neg_zero, inf).expect("-0*inf");
    for (label, val) in [
        ("inf-inf", sub_nan),
        ("inf+-inf", add_nan),
        ("0*inf", mul_nan),
        ("-0*inf", neg_mul_nan),
    ] {
        check_nan(label, val);
    }

    for (tag, seed) in [("canon", canon_nan), ("arith", sub_nan)] {
        check_nan(tag, fast_add(seed, Value::from_f64(1.5)).expect("nan+1.5"));
        check_nan(tag, fast_add(Value::from_i32(2), seed).expect("2+nan"));
        check_nan(tag, fast_sub(seed, Value::from_f64(1.5)).expect("nan-1.5"));
        check_nan(tag, fast_mul(seed, Value::from_f64(2.0)).expect("nan*2"));
        check_nan(tag, fast_add_imm(seed, 3, false).expect("nan+3"));
        check_nan(tag, fast_add_imm(seed, 0, true).expect("nan+0 keep"));
        check_nan(tag, fast_mul_imm(seed, 4).expect("nan*4"));
    }

    let nz_bits = (-0.0f64).to_bits();
    assert_eq!(
        fast_add(neg_zero, neg_zero).expect("-0+-0").to_bits(),
        nz_bits
    );
    assert_eq!(fast_sub(neg_zero, zero).expect("-0-0").to_bits(), nz_bits);
    assert_eq!(
        fast_mul(Value::from_f64(-1.0), zero)
            .expect("-1*0")
            .to_bits(),
        nz_bits
    );
    assert_eq!(fast_mul_imm(neg_zero, 1).expect("-0*1").to_bits(), nz_bits);

    assert_eq!(
        fast_add(Value::from_i32(i32::MAX), Value::from_i32(1)),
        Some(Value::from_f64(2_147_483_648.0))
    );
    assert_eq!(
        fast_sub(Value::from_i32(i32::MIN), Value::from_i32(1)),
        Some(Value::from_f64(-2_147_483_649.0))
    );
    assert_eq!(
        fast_mul(Value::from_i32(i32::MAX), Value::from_i32(2)),
        Some(Value::from_f64(4_294_967_294.0))
    );
    assert_eq!(
        fast_add_imm(Value::from_i32(i32::MAX), 1, false),
        Some(Value::from_f64(2_147_483_648.0))
    );
}
