// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A condition jumps without computing a value, and must decide the same as its value does.

use super::*;
use alloc::{format, vec};
use alloc::string::ToString;
use alloc::vec::Vec;

use crate::compiler::bytecode::{Opcode, decode_op};

/// Records every operand that is evaluated, so that a condition cannot skip or repeat one.
const SETUP: &str = "const log = []; const v = (name, value) => { log.push(name); return value };
    const values = [0, 1, NaN, '', 'a', null, undefined, {}, -0, 2, true, false, 1.5, 1n, '1'];";

const CONDITIONS: [&str; 63] = [
    "A && B",
    "A || B",
    "!A",
    "!!A",
    "!(A && B)",
    "!(A || B)",
    "!A && !B",
    "!A || B",
    "(A && B) || C",
    "(A || B) && C",
    "A && B && C",
    "A || B || C",
    "A ? B : C",
    "(A && B) || (!A && C)",
    "A ?? B",
    "(A ?? B) || C",
    "A === B",
    "A !== B",
    "!(A !== B) || C",
    "A < B && B <= C",
    "!(A < B) || !(B <= C)",
    "A !== 1 && !(A === 2) && !(A < 0)",
    "A == null",
    "A != null",
    "undefined == A",
    "A === undefined",
    "A !== undefined || B",
    "null !== A && void 0 !== B",
    "A === true",
    "!(A === false)",
    "A == true",
    "A == B",
    "A != B",
    "!(A == B) && C",
    "A == 1",
    "A != 0 || B == 2",
    "'a' == A",
    "A > B",
    "A >= B",
    "!(A > B)",
    "A > 1",
    "!(A >= 1) || B <= 1",
    "A < 1 || B === 1",
    "!(A === 1) && !(B < 2)",
    "A === 'a'",
    "A !== 'a' || B",
    "!('1' === A) && C",
    "A === '' || B === 'a'",
    "A === 1.5",
    "-1.5 !== A && B === 1.5",
    "A === -1 || B",
    "A !== 70000 && B",
    "A === -0",
    "A !== -0 || B === 0",
    "A === 0 / 0",
    "typeof A === 'string'",
    "'number' == typeof A || B",
    "typeof A != 'object' && typeof B !== 'undefined'",
    "!(A ? B : C)",
    "A ? B < C : B >= C",
    "A ? (B ? C : !C) : (B || C)",
    "(A ? B : C) && B",
    "(A ? B : C) || B",
];

#[test]
fn conditions_decide_as_their_values_do() {
    // Zeal collects before every allocation and is too slow for all values. Every seventh is a
    // number, an object and a string, which are the kinds that convert in different ways.
    let step = if cfg!(feature = "gc_zeal") { 7 } else { 1 };
    for condition in CONDITIONS {
        let expr = condition
            .replace('A', "v('a', a)")
            .replace('B', "v('b', b)")
            .replace('C', "v('c', c)");
        // The compiler treats plain locals as operands, and calls as code that has to run.
        for (form, a, b) in [(expr.as_str(), "a", "b"), (condition, "A", "B")] {
            let source = format!(
                "[...[]]; {SETUP} let bad = [];
                 function byValue({a}, {b}, c, C = c) {{ const r = {form}; return r ? 1 : 2 }}
                 function byIf({a}, {b}, c, C = c) {{ if ({form}) return 1; else return 2 }}
                 function byLoop({a}, {b}, c, C = c) {{ while ({form}) return 1; return 2 }}
                 function byDo({a}, {b}, c, C = c) {{ let n = 0; do {{ if (n++) return 1 }} while ({form}); return 2 }}
                 function byArm({a}, {b}, c, C = c) {{ return ({form}) ? 1 : 2 }}
                 const some = values.filter((_, i) => i % {step} === 0);
                 for (const x of some) for (const y of some) for (const z of [0, 1]) {{
                     const results = [byValue, byIf, byLoop, byDo, byArm].map((f) => {{
                         log.length = 0; const r = f(x, y, z); return r + log.join('')
                     }});
                     if (new Set(results).size !== 1) bad.push(String(x) + '/' + String(y) + '/' + z + ':' + results);
                 }}
                 bad.slice(0, 5).join(' ')"
            );
            let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
            assert_eq!(result, "", "{form}");
        }
    }
}

#[test]
fn comparisons_convert_objects_in_order_and_once() {
    let source = "[...[]]; const log = []; let out = [];
        const make = (name, value) => ({ valueOf() { log.push(name); return value } });
        for (const [test, value] of [
            [(a, b) => { if (a > b) return 1; return 0 }, '1ab'],
            [(a, b) => { if (!(a >= b)) return 1; return 0 }, '0ab'],
            [(a, b) => { if (a < b) return 1; return 0 }, '0ab'],
            [(a) => { if (a == 2) return 1; return 0 }, '1a'],
            [(a) => { if (a != 2) return 1; return 0 }, '0a'],
            [(a) => { if (a > 1) return 1; return 0 }, '1a'],
            [(a) => { if (a == null) return 1; return 0 }, '0'],
            [(a) => { if (a === undefined) return 1; return 0 }, '0'],
        ]) { log.length = 0; out.push(test(make('a', 2), make('b', 1)) + log.join('') === value) }
        const bad = { valueOf() { throw 'thrown' } };
        for (const test of [(a) => { if (a == 1) return 1 }, (a) => { while (a > 1) return 1 }])
            try { test(bad) } catch (e) { out.push(e === 'thrown') }
        try { if (Symbol() < 1); } catch (e) { out.push(e.name === 'TypeError') }
        out.every(Boolean) + ':' + out.length";
    assert_eq!(crate::eval_fresh(source).expect("eval"), "true:11");
}

#[test]
fn a_shadowed_undefined_is_an_ordinary_variable() {
    let source = "[...[]]; const f = (undefined) => { if (undefined === 5) return undefined; return 0 };
        const g = () => { eval('var undefined = 6'); if (undefined === 6) return undefined; return 0 };
        const h = (o) => { with (o) { if (7 === undefined) return undefined } return 0 };
        [f(5), g(), h({ undefined: 7 }), typeof undefined, ((x) => x === undefined)()].join()";
    assert_eq!(
        crate::eval_fresh(source).expect("eval"),
        "5,6,7,undefined,true"
    );
}

#[test]
fn a_test_against_a_constant_is_one_instruction() {
    let source = "[...[]]; function f(a) {
        if (a == null) return; if (a !== undefined) return; if (a === true) return; if (null != a) return;
        if (a == 3) return; if (a >= 3) return; if (!(a < 3)) return; if (a !== 3) return }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let mut ops = Vec::new();
    for index in 1..=chunks.len() {
        let id = ChunkId::new(core::num::NonZeroU32::new(index as u32).expect("nonzero"));
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident())
            && atoms.resolve(body.name) == Some("f")
        {
            let mut pc = 0;
            while pc < body.code.len() {
                ops.push(decode_op(body.code[pc]));
                pc += instruction_words(body.code[pc]);
            }
        }
    }
    ops.retain(|op| !matches!(op, Opcode::Return | Opcode::LoadPrim));
    let expected = [[Opcode::CmpPrimJmp; 4], [Opcode::CmpImmJmp; 4]].concat();
    assert_eq!(ops.len(), expected.len(), "{ops:?}");
    assert!(
        ops.iter().zip(&expected).all(|(op, want)| op == want
            || *op == Opcode::LtJmpFalseImm
            || *op == Opcode::EqJmpFalseImm),
        "{ops:?}"
    );
}

#[test]
fn a_test_against_a_text_is_one_instruction() {
    let source = "[...[]]; function f(a) {
        if (a === 'x') return; if ('y' !== a) return; if (a === 1.5) return; if (a !== -1) return;
        if (typeof a == 'string') return; if ('object' !== typeof a) return }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident())
        .find(|body| atoms.resolve(body.name) == Some("f"))
        .expect("f");
    let (mut ops, mut pc) = (Vec::new(), 0);
    while let Some(&word) = body.code.get(pc) {
        ops.push(decode_op(word));
        pc += instruction_words(word);
    }
    ops.retain(|op| !matches!(op, Opcode::Return | Opcode::LoadPrim));
    let count = |wanted: Opcode| ops.iter().filter(|&&op| op == wanted).count();
    let tests = (count(Opcode::CmpConstJmp), count(Opcode::CmpPrimJmp));
    assert_eq!((tests, ops.len()), ((4, 2), 6), "{ops:?}");
}

#[test]
fn equal_texts_are_equal_whatever_they_are_made_of() {
    let source = "const same = (v) => { if (v === 'same') return 1; return 0 };
        const other = (v) => { let n = 0; do n++; while (v !== 'same' && n < 3); return n };
        const texts = ['same', 'sa' + 'me'.slice(0), 'the same'.slice(4), ['s', 'ame'].join(''),
            String.fromCharCode(115) + 'ame', 'some', 'SAME', 'samey', 5, null, { v: 'same' }];
        texts.map(same).join('') + texts.map(other).join('')";
    for prefix in ["", "[...[]]; "] {
        let result = crate::eval_fresh(&format!("{prefix}{source}")).expect("eval");
        assert_eq!(result, "1111100000011111333333");
    }
}

#[test]
fn conditions_leave_no_value_in_a_register() {
    let source = "[...[]]; function f(a, b, c) {
        if (a && b) return 1; if (!a || (b && !c)) return 2; if (a !== b) return 3; while (a) return 4 }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let mut words = Vec::new();
    for index in 1..=chunks.len() {
        let id = ChunkId::new(core::num::NonZeroU32::new(index as u32).expect("nonzero"));
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident())
            && atoms.resolve(body.name) == Some("f")
        {
            words.clear();
            words.extend_from_slice(&body.code);
        }
    }
    let mut pc = 0;
    while pc < words.len() {
        let op = decode_op(words[pc]);
        assert!(
            !matches!(op, Opcode::Mov | Opcode::Not | Opcode::Ext),
            "{op:?} at {pc}"
        );
        pc += instruction_words(words[pc]);
    }
}

#[test]
fn long_and_nested_conditions_compile() {
    let ands = vec!["a"; 400].join(" && ");
    let nots = "!".repeat(200);
    let nested = "(".repeat(100) + "a" + &" && b) || c".repeat(50) + &")".repeat(50);
    let ternary_true = "a ? 1 : ".repeat(200) + "0";
    let ternary_false = "b ? 1 : ".repeat(200) + "0";
    for (condition, expected) in [
        (ands, "yes"),
        (format!("{nots}a"), "yes"),
        (nested, "yes"),
        (ternary_true, "yes"),
        (ternary_false, "no"),
    ] {
        let source =
            format!("[...[]]; const a = 1, b = 0, c = 1; if ({condition}) 'yes'; else 'no'");
        assert_eq!(crate::eval_fresh(&source).expect("eval"), expected);
    }
}

#[test]
fn ternary_condition_jumps_from_arms_without_materializing_boolean() {
    let source = "[...[]]; function f(s, i, e, d) { let n = 0; while (s < e ? i <= e : i >= e) { n = n + 1; i = i + d; } return n; } [f(1, 1, 5, 1), f(5, 5, 1, -1), f(1, 6, 5, 1), f(5, 0, 1, -1), f(3, 3, 3, -1)].join(',')";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident())
        .find(|body| atoms.resolve(body.name) == Some("f"))
        .expect("f");
    verify_chunk(body).expect("verify");
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        let op = decode_op(word);
        assert!(
            !matches!(op, Opcode::Le | Opcode::JmpIfTrue | Opcode::Ext),
            "{op:?} at {pc}"
        );
        pc += instruction_words(word);
    }
    assert_eq!(crate::eval_fresh(source).expect("eval"), "5,5,0,0,1");
}

#[test]
fn generator_threads_body_jumps_and_preserves_parameter_prologue() {
    let source = "[...[]]; function* filter(it, pred) { let i = 0; for (const x of it) { if (pred(x, i++)) yield x; } }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident())
        .find(|body| atoms.resolve(body.name) == Some("filter"))
        .expect("filter");
    verify_chunk(body).expect("verify");
    let mut pc = body.body_start() as usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Jmp {
            let target = crate::compiler::bytecode::decode::jump_target(&body.code, pc, word)
                .expect("jump target");
            assert_ne!(
                decode_op(body.code[target as usize]),
                Opcode::Jmp,
                "threaded jmp at {pc}"
            );
        }
        pc += instruction_words(word);
    }
    let sync_source = r#"const log = [];
        function* g(a = (log.push('a'), 2), b = (log.push('b'), a + 3)) {
            log.push('body');
            for (let i = 0; i < b; i++) { if (i % 2 === 0) yield i; }
        }
        const it = g();
        const before = log.join(',');
        const vals = [...it].join(',');
        function* h(n) {
            function ok(x) { return x > 1; }
            for (let i = 0; i < n; i++) { if (ok(i)) yield i; }
        }
        [before, log.join(','), vals, [...h(4)].join(',')].join('|')"#;
    assert_eq!(
        crate::eval_fresh(sync_source).expect("eval"),
        "a,b|a,b,body|0,2,4|2,3"
    );
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var out = []; \
             async function* ag(k = 10) { \
                 for (let i = 0; i < 4; i++) { if (i % 2 === 0) yield i + k; } \
             } \
             (async () => { for await (const v of ag()) out.push(v); })();",
        )
        .expect("eval");
    assert_eq!(engine.eval_script("out.join(',')").expect("out"), "10,12");
}
