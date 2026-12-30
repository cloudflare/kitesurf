// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A condition jumps without computing a value, and must decide the same as its value does.

use super::*;
use alloc::{format, vec};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::compiler::bytecode::{Opcode, decode_op};
use crate::compiler::{deserialize_chunk, instruction_words, serialize_chunk};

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

fn eval_modes(source: &str) -> String {
    let eager = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let lazy = engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("lazy {source}: {error}"));
    assert_eq!(eager, lazy, "lazy differs: {source}");
    eager
}

fn named_body(
    chunks: &crate::compiler::bytecode::ChunkArena,
    atoms: &crate::atom::AtomTable,
    name: &str,
) -> crate::compiler::bytecode::ChunkBody {
    (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident())
        .find(|body| atoms.resolve(body.name) == Some(name))
        .unwrap_or_else(|| panic!("no function {name}"))
        .clone()
}

fn ops_of(body: &crate::compiler::bytecode::ChunkBody) -> Vec<Opcode> {
    let mut ops = Vec::new();
    let mut pc = 0;
    while pc < body.code.len() {
        ops.push(decode_op(body.code[pc]));
        pc += instruction_words(body.code[pc]);
    }
    ops
}

fn count_op(ops: &[Opcode], wanted: Opcode) -> usize {
    ops.iter().filter(|&&op| op == wanted).count()
}

#[test]
fn boolean_logical_values_returns_and_discards_match_semantics() {
    let cases: &[(&str, &str)] = &[
        ("a === 1 || b === 2", "ROR(() => a === 1, () => b === 2)"),
        ("a === 1 && b === 2", "RAND(() => a === 1, () => b === 2)"),
        (
            "a === 'x' || a === 'y' || a === 'z'",
            "ROR(() => ROR(() => a === 'x', () => a === 'y'), () => a === 'z')",
        ),
        (
            "(a === 1 || b === 2) && (c === 3 || d === 4)",
            "RAND(() => ROR(() => a === 1, () => b === 2), () => ROR(() => c === 3, () => d === 4))",
        ),
        (
            "a !== 1 && !(b === 2)",
            "RAND(() => a !== 1, () => b !== 2)",
        ),
        (
            "(a < 1 ? b === 2 : c === 3) || d === 4",
            "ROR(() => (a < 1 ? b === 2 : c === 3), () => d === 4)",
        ),
        ("(a in o) && b === 1", "RAND(() => (a in o), () => b === 1)"),
        (
            "(a instanceof C) || b === 1",
            "ROR(() => (a instanceof C), () => b === 1)",
        ),
        (
            "(delete o.k) && b === 1",
            "RAND(() => (delete o.k), () => b === 1)",
        ),
        (
            "a === 1 && v('r', 42)",
            "RAND(() => a === 1, () => v('r', 42))",
        ),
        (
            "a === 1 || v('r', 'fb')",
            "ROR(() => a === 1, () => v('r', 'fb'))",
        ),
        (
            "a === 1 && b === 2 && v('r', obj)",
            "RAND(() => RAND(() => a === 1, () => b === 2), () => v('r', obj))",
        ),
        (
            "a === 1 || b === 2 || v('r', 0)",
            "ROR(() => ROR(() => a === 1, () => b === 2), () => v('r', 0))",
        ),
        (
            "a !== null && (b === 1 ? 'y' : 'n')",
            "RAND(() => a !== null, () => (b === 1 ? 'y' : 'n'))",
        ),
        (
            "v('l', 0) && (b === 1)",
            "RAND(() => v('l', 0), () => (b === 1))",
        ),
        (
            "v('l', '') || (b === 1)",
            "ROR(() => v('l', ''), () => (b === 1))",
        ),
        (
            "v('l', 42) || (b === 1)",
            "ROR(() => v('l', 42), () => (b === 1))",
        ),
        (
            "v('l', 'ok') && (b === 1)",
            "RAND(() => v('l', 'ok'), () => (b === 1))",
        ),
        (
            "v('l', null) ?? (b === 1)",
            "RNULLISH(() => v('l', null), () => (b === 1))",
        ),
        (
            "v('l', false) ?? (b === 1)",
            "RNULLISH(() => v('l', false), () => (b === 1))",
        ),
    ];
    let mut script = String::from(
        r#"
        const log = [];
        const v = (name, value) => { log.push(name); return value; };
        const obj = { tag: 'obj' };
        const C = function C() {};
        const cObj = new C();
        const mkO = () => ({ 1: true, 2: true, k: true });
        const ROR = (l, r) => { const x = l(); return x || r(); };
        const RAND = (l, r) => { const x = l(); return x && r(); };
        const RNULLISH = (l, r) => { const x = l(); return x ?? r(); };
        const enc = (r) => {
            let s = typeof r + ':';
            if (typeof r === 'number') s += Object.is(r, -0) ? '-0' : String(r);
            else if (typeof r === 'bigint') s += String(r) + 'n';
            else if (r === obj) s += 'obj';
            else if (r === cObj) s += 'cObj';
            else s += String(r);
            return s;
        };
        const inputs = [0, 1, 2, 3, 4, 'x', 'y', 'z', null, undefined, '', NaN, cObj];
    "#,
    );
    for (i, (expr, reference)) in cases.iter().enumerate() {
        script.push_str(&format!(
            r#"
            const c{i}v = (a, b, c, d, o, C) => {{ log.length = 0; const r = {expr}; return enc(r) + '|' + log.join(','); }};
            const c{i}r = (a, b, c, d, o, C) => {{ log.length = 0; const r = (function(){{ return {expr}; }})(); return enc(r) + '|' + log.join(','); }};
            const c{i}f = (a, b, c, d, o, C) => {{ log.length = 0; const r = {reference}; return enc(r) + '|' + log.join(','); }};
        "#
        ));
    }
    script.push_str("const bad = [];\nconst n = inputs.length;\n");
    for i in 0..cases.len() {
        script.push_str(&format!(
            r#"
            for (let i = 0; i < n; i++) for (let j = 0; j < n; j++) {{
                const a = inputs[i], b = inputs[j], c = inputs[(i + 2) % n], d = inputs[(j + 3) % n];
                const vals = [c{i}v(a,b,c,d,mkO(),C), c{i}r(a,b,c,d,mkO(),C), c{i}f(a,b,c,d,mkO(),C)];
                if (vals[0] !== vals[1] || vals[0] !== vals[2]) bad.push('{i}:' + i + '/' + j + ':' + vals.join(' ; '));
            }}
        "#
        ));
    }
    script.push_str("bad.slice(0, 5).join(' ')");
    assert_eq!(eval_modes(&script), "");

    let exceptions = r#"
        const log = [];
        const v = (name, value) => { log.push(name); return value; };
        const boom = (name) => { log.push(name); throw name; };
        const out = [];
        const tryRun = (f) => { try { return 'ok:' + f(); } catch (e) { return 'throw:' + e; } };
        out.push(tryRun(() => { log.length = 0; const r = boom('l') || v('r', 1); return r + log.join(','); }));
        out.push(log.join(','));
        out.push(tryRun(() => { log.length = 0; const r = v('l', 0) && boom('r'); return r + log.join(','); }));
        out.push(log.join(','));
        out.push(tryRun(() => { log.length = 0; const r = v('l', 1) || boom('r'); return r + log.join(','); }));
        out.push(log.join(','));
        out.push(tryRun(() => { log.length = 0; const r = v('l', 1) && boom('r'); return r + log.join(','); }));
        out.push(log.join(','));
        out.join('|')
    "#;
    assert_eq!(
        eval_modes(exceptions),
        "throw:l|l|ok:0l|l|ok:1l|l|throw:r|l,r"
    );

    let aliasing = r#"
        function alias1(x) { x = x === 1 || x === 2; return typeof x + ':' + x; }
        function alias2(x) { x = (x === 1) && (x = 5); return typeof x + ':' + x; }
        function discard(a, x) {
            const log = [];
            a === 1 && (log.push('a'), x++);
            a === 1 || log.push('b');
            0 && log.push('no');
            1 || log.push('no');
            return log.join(',') + ':' + x;
        }
        [alias1(1), alias1(2), alias1(3), alias2(1), alias2(2), discard(1, 0), discard(2, 0)].join('|')
    "#;
    assert_eq!(
        eval_modes(aliasing),
        "boolean:true|boolean:true|boolean:false|number:5|boolean:false|a:1|b:0"
    );

    let or_terms = (0..40)
        .map(|i| format!("a === {i}"))
        .collect::<Vec<_>>()
        .join(" || ");
    let and_terms = (0..40)
        .map(|i| format!("a !== {i}"))
        .collect::<Vec<_>>()
        .join(" && ");
    let chains = format!(
        r#"
        function orValue(a) {{ const r = {or_terms}; return r; }}
        function orReturn(a) {{ return {or_terms}; }}
        function andValue(a) {{ const r = {and_terms}; return r; }}
        function andReturn(a) {{ return {and_terms}; }}
        function discardChains(a) {{
            const log = [];
            {or_terms};
            ({and_terms}) || log.push('y');
            ({or_terms}) && log.push('x');
            return log.join(',');
        }}
        const out = [];
        for (const a of [-1, 0, 20, 39, 40]) {{
            out.push([orValue(a), orReturn(a), andValue(a), andReturn(a), discardChains(a)].join(','));
        }}
        out.join('|')
    "#
    );
    assert_eq!(
        eval_modes(&chains),
        "false,false,true,true,|true,true,false,false,y,x|true,true,false,false,y,x|true,true,false,false,y,x|false,false,true,true,"
    );
}

#[test]
fn left_constants_preserve_order_nan_neg_zero_bigint_and_coercion() {
    let ops: &[(&str, &str)] = &[
        ("8 & x", "c(8) & x"),
        ("8 | x", "c(8) | x"),
        ("8 ^ x", "c(8) ^ x"),
        ("2 * x", "c(2) * x"),
        ("0 * x", "c(0) * x"),
        ("255 & x", "c(255) & x"),
        ("0 | x", "c(0) | x"),
        ("0 ^ x", "c(0) ^ x"),
        ("1 + x", "c(1) + x"),
        ("0 + x", "c(0) + x"),
        ("1 << x", "c(1) << x"),
        ("8 >> x", "c(8) >> x"),
        ("8 >>> x", "c(8) >>> x"),
        ("10 - x", "c(10) - x"),
        ("10 / x", "c(10) / x"),
        ("10 % x", "c(10) % x"),
    ];
    let mut script = String::from(
        r#"
        const log = [];
        const c = (v) => v;
        const makeTP = (value, name) => ({ [Symbol.toPrimitive](hint) { log.push(name + ':' + hint); return value; } });
        const makeVO = (value, name) => ({ valueOf() { log.push(name + ':valueOf'); return value; } });
        const makeThrow = (name) => ({ [Symbol.toPrimitive](hint) { log.push(name + ':' + hint + ':throw'); throw new RangeError('boom'); } });
        const values = [
            () => 0, () => -0, () => -1, () => 1, () => 1.5, () => NaN,
            () => Infinity, () => -Infinity, () => '2', () => 'abc', () => 1n,
            () => makeTP(3, 'tp3'), () => makeTP('2', 'tp2'), () => makeTP(1n, 'tp1n'),
            () => makeTP(-1, 'tpneg'), () => makeVO(3, 'vo3'), () => makeVO('2', 'vo2'),
            () => makeThrow('tperr'),
        ];
        const enc = (r) => {
            if (typeof r === 'number') return Object.is(r, -0) ? 'number:-0' : 'number:' + String(r);
            if (typeof r === 'bigint') return 'bigint:' + String(r) + 'n';
            return typeof r + ':' + String(r);
        };
        const evalf = (fn, make) => {
            log.length = 0;
            try { return enc(fn(make())) + '|' + log.join(','); }
            catch (e) { return 'throw:' + e.name + '|' + log.join(','); }
        };
    "#,
    );
    for (i, (opt, reference)) in ops.iter().enumerate() {
        script.push_str(&format!(
            r#"
            const o{i} = (x) => ({opt});
            const r{i} = (x) => ({reference});
        "#
        ));
    }
    script.push_str("const bad = [];\n");
    for i in 0..ops.len() {
        script.push_str(&format!(
            r#"
            for (const make of values) {{
                const a = evalf(o{i}, make);
                const b = evalf(r{i}, make);
                if (a !== b) bad.push('{i}:' + a + ' vs ' + b);
            }}
        "#
        ));
    }
    script.push_str(
        r#"
        if (!Object.is(0 * (-1), -0)) bad.push('zero-neg');
        if (!Object.is(2 * (-0), -0)) bad.push('two-negzero');
        if (1 + '2' !== '12') bad.push('add-string-left');
        if ('2' + 1 !== '21') bad.push('add-string-right');
        bad.slice(0, 5).join(' ');
    "#,
    );
    assert_eq!(eval_modes(&script), "");

    let comparisons: &[(&str, &str)] = &[
        ("0 < x", "c(0) < x"),
        ("0 <= x", "c(0) <= x"),
        ("0 > x", "c(0) > x"),
        ("0 >= x", "c(0) >= x"),
        ("3 == x", "c(3) == x"),
        ("3 != x", "c(3) != x"),
        ("!(0 < x)", "!(c(0) < x)"),
        ("!(0 <= x)", "!(c(0) <= x)"),
        ("!(0 > x)", "!(c(0) > x)"),
        ("!(0 >= x)", "!(c(0) >= x)"),
        ("0 / 0 < x", "c(0 / 0) < x"),
        ("-0 < x", "c(-0) < x"),
        ("-0 <= x", "c(-0) <= x"),
        ("-1 < x", "c(-1) < x"),
        ("70000 < x", "c(70000) < x"),
    ];
    let form = |expr: &str, kind: usize| -> String {
        match kind {
            0 => format!("(x) => {{ if ({expr}) return 1; return 0; }}"),
            1 => format!("(x) => {{ while ({expr}) return 1; return 0; }}"),
            2 => format!(
                "(x) => {{ let n = 0; do {{ if (n++) return 1; }} while ({expr}); return 2; }}"
            ),
            3 => format!("(x) => ({expr}) ? 1 : 2"),
            _ => format!("(x) => {{ const r = {expr}; return typeof r + ':' + String(r); }}"),
        }
    };
    let mut script = String::from(
        r#"
        const log = [];
        const c = (v) => v;
        const makeTP = (value, name) => ({ [Symbol.toPrimitive](hint) { log.push(name + ':' + hint); return value; } });
        const makeVO = (value, name) => ({ valueOf() { log.push(name + ':valueOf'); return value; } });
        const makeThrow = (name) => ({ [Symbol.toPrimitive](hint) { log.push(name + ':' + hint + ':throw'); throw new RangeError('boom'); } });
        const inputs = [
            () => NaN, () => undefined, () => -0, () => 0, () => 1, () => -1, () => 3, () => 3.5,
            () => Infinity, () => -Infinity, () => '', () => '0', () => '3', () => 'abc',
            () => true, () => false, () => null, () => -1n, () => 0n, () => 1n, () => 3n, () => 4n,
            () => Symbol('s'),
            () => makeTP(3, 'tp3'), () => makeTP('3', 'tp3s'), () => makeTP('abc', 'tpabc'),
            () => makeTP(3n, 'tp3n'), () => makeTP(NaN, 'tpnan'), () => makeVO(3, 'vo3'),
            () => makeThrow('tperr'),
        ];
        const evalf = (fn, make) => {
            log.length = 0;
            try { const r = fn(make()); return typeof r + ':' + String(r) + '|' + log.join(','); }
            catch (e) { return 'throw:' + e.name + '|' + log.join(','); }
        };
        const bad = [];
    "#,
    );
    for (ci, (opt, reference)) in comparisons.iter().enumerate() {
        for fi in 0..5 {
            script.push_str(&format!(
                "const o{ci}_{fi} = {};\nconst r{ci}_{fi} = {};\n",
                form(opt, fi),
                form(reference, fi)
            ));
        }
    }
    for ci in 0..comparisons.len() {
        for fi in 0..5 {
            script.push_str(&format!(
                r#"
                for (const make of inputs) {{
                    const a = evalf(o{ci}_{fi}, make);
                    const b = evalf(r{ci}_{fi}, make);
                    if (a !== b) bad.push('{ci}_{fi}:' + a + ' vs ' + b);
                }}
            "#
            ));
        }
    }
    script.push_str("bad.slice(0, 5).join(' ')");
    assert_eq!(eval_modes(&script), "");
}

#[test]
fn not_folding_preserves_boolean_coercion_and_nan() {
    let cases: &[(&str, &str)] = &[
        ("!!(a === b)", "not(not(a === b))"),
        ("!!(a !== b)", "not(not(a !== b))"),
        ("!!(a < b)", "not(not(a < b))"),
        (
            "!!(a === 1 || b === 2)",
            "not(not(ROR(() => a === 1, () => b === 2)))",
        ),
        ("!!(a && b)", "not(not(RAND(() => a, () => b)))"),
        ("!(a && b)", "not(RAND(() => a, () => b))"),
        ("!(a || b)", "not(ROR(() => a, () => b))"),
        ("!!!a", "not(not(not(a)))"),
        ("!!!!a", "not(not(not(not(a))))"),
        ("!!a", "not(not(a))"),
        ("!(a === b)", "not(a === b)"),
        ("!(a !== b)", "not(a !== b)"),
        ("!(a == b)", "not(a == b)"),
        ("!(a != b)", "not(a != b)"),
        ("!(a < b)", "not(a < b)"),
        ("!(a <= b)", "not(a <= b)"),
        ("!(a > b)", "not(a > b)"),
        ("!(a >= b)", "not(a >= b)"),
    ];
    let mut script = String::from(
        r#"
        const log = [];
        const v = (name, value) => { log.push(name); return value; };
        const not = (value) => !value;
        const ROR = (l, r) => { const x = l(); return x || r(); };
        const RAND = (l, r) => { const x = l(); return x && r(); };
        const makeVO = (value, name) => ({ valueOf() { log.push(name + ':valueOf'); return value; } });
        const makeThrow = (name) => ({ valueOf() { log.push(name + ':throw'); throw new RangeError('boom'); } });
        const inputs = [
            () => 0, () => 1, () => -0, () => NaN, () => undefined, () => null,
            () => '', () => 'a', () => '1', () => ({}), () => 1n, () => true, () => false,
            () => makeVO(1, 'vo1'), () => makeVO('', 'voempty'), () => makeThrow('voerr'),
        ];
        const run = (fn, ma, mb) => {
            log.length = 0;
            try {
                const r = fn(ma(), mb());
                if (typeof r !== 'boolean') return 'notbool:' + typeof r + ':' + String(r) + '|' + log.join(',');
                return 'boolean:' + String(r) + '|' + log.join(',');
            } catch (e) {
                return 'throw:' + e.name + '|' + log.join(',');
            }
        };
        const bad = [];
        const n = inputs.length;
    "#,
    );
    let mut idx = 0;
    for wrapped in [false, true] {
        for (opt, reference) in cases {
            let (opt, reference) = if wrapped {
                (
                    opt.replace('a', "v('a', a)").replace('b', "v('b', b)"),
                    reference
                        .replace('a', "v('a', a)")
                        .replace('b', "v('b', b)"),
                )
            } else {
                ((*opt).to_string(), (*reference).to_string())
            };
            script.push_str(&format!(
                r#"
                const r_{idx} = (a, b) => {{ const r = {reference}; return r; }};
                const v_{idx} = (a, b) => {{ const r = {opt}; return r; }};
                const t_{idx} = (a, b) => {{ return {opt}; }};
            "#
            ));
            for i in 0..16 {
                for off in [0usize, 1, 5] {
                    let j = (i + off) % 16;
                    script.push_str(&format!(
                        r#"
                        {{
                            const ma = inputs[{i}], mb = inputs[{j}];
                            const a = run(r_{idx}, ma, mb), b = run(v_{idx}, ma, mb), c = run(t_{idx}, ma, mb);
                            if (a !== b || a !== c) bad.push('{idx}:{i}/{j}:' + a + ' ; ' + b + ' ; ' + c);
                        }}
                    "#
                    ));
                }
            }
            idx += 1;
        }
    }
    script.push_str("bad.slice(0, 5).join(' ')");
    assert_eq!(eval_modes(&script), "");
}

#[test]
fn folded_left_constants_respect_tdz_loops_direct_eval_and_with() {
    let script = r#"
        const out = [];
        out.push((() => { try { const r = C < 5; const C = 0; return 'no'; } catch (e) { return e.name; } })());
        out.push((() => { try { const r = M & 5; const M = 8; return 'no'; } catch (e) { return e.name; } })());
        out.push((() => { try { const f = () => C < 5; f(); const C = 0; return 'no'; } catch (e) { return e.name; } })());
        out.push((() => { try { const f = () => M & 5; f(); const M = 8; return 'no'; } catch (e) { return e.name; } })());
        out.push((() => { const ZERO = 0, MASK = 8; let s = 0; for (let i = 5; ZERO < i; i--) if (MASK & (i * 4)) s += i; return String(s); })());
        out.push((() => { const C = 0, M = 8; let r; with ({ C: 10, M: 1 }) { r = [C < 5, M & 3].join(','); } return r; })());
        out.push((() => { const C = 0, M = 8; return (function() { return eval("var C = 10, M = 1; [C < 5, M & 3].join(',')"); })(); })());
        out.join('|')
    "#;
    assert_eq!(
        eval_modes(script),
        "ReferenceError|ReferenceError|ReferenceError|ReferenceError|5|false,1|false,1"
    );
}

#[test]
fn lowered_logicals_left_constants_and_nots_emit_short_verified_bytecode() {
    let source = r#"
        function f(ch) { return ch === 32 || ch === 9 || ch === 10 || ch === 13 }
        function g(a, b) { const x = a === 'foo' || b === 'bar'; return x }
        function h(x) { return (8 & x) + (1 | x) + (3 ^ x) + (2 * x) }
        function k(x) { if (0 < x) return 1; if (10 > x) return 2; if (3 == x) return 3; return 0 }
        function m(a, b) { const p = !!(a === b); const q = !(a !== b); const r = !(a === 1 || b === 2); return [p, q, r] }
    "#;
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    for name in ["f", "g", "h", "k", "m"] {
        let body = named_body(&chunks, &atoms, name);
        verify_chunk(&body).unwrap_or_else(|error| panic!("{name}: {error}"));
        let bytes = serialize_chunk(&body);
        let decoded = deserialize_chunk(&bytes).expect("decode");
        verify_chunk(&decoded).expect("decoded verifies");
        assert_eq!(decoded.code, body.code, "{name}");
        assert_eq!(decoded.consts, body.consts, "{name}");
    }
    let f = ops_of(&named_body(&chunks, &atoms, "f"));
    assert_eq!(count_op(&f, Opcode::BinaryConst), 0, "{f:?}");
    assert_eq!(count_op(&f, Opcode::JmpIfTrue), 0, "{f:?}");
    assert_eq!(count_op(&f, Opcode::JmpIfFalse), 0, "{f:?}");
    assert_eq!(count_op(&f, Opcode::CmpImmJmp), 4, "{f:?}");
    let g = ops_of(&named_body(&chunks, &atoms, "g"));
    assert_eq!(count_op(&g, Opcode::BinaryConst), 0, "{g:?}");
    assert_eq!(count_op(&g, Opcode::JmpIfTrue), 0, "{g:?}");
    assert_eq!(count_op(&g, Opcode::CmpConstJmp), 2, "{g:?}");
    let h = ops_of(&named_body(&chunks, &atoms, "h"));
    assert_eq!(count_op(&h, Opcode::BinaryConst), 0, "{h:?}");
    for op in [
        Opcode::BitAndImm,
        Opcode::BitOrImm,
        Opcode::BitXorImm,
        Opcode::MulImm,
    ] {
        assert_eq!(count_op(&h, op), 1, "{op:?}: {h:?}");
    }
    let k = ops_of(&named_body(&chunks, &atoms, "k"));
    assert_eq!(count_op(&k, Opcode::CmpJmp), 0, "{k:?}");
    assert_eq!(count_op(&k, Opcode::LtJmpFalse), 0, "{k:?}");
    assert_eq!(count_op(&k, Opcode::CmpImmJmp), 2, "{k:?}");
    assert_eq!(count_op(&k, Opcode::LtJmpFalseImm), 1, "{k:?}");
    let m = ops_of(&named_body(&chunks, &atoms, "m"));
    assert_eq!(count_op(&m, Opcode::Not), 0, "{m:?}");
    assert_eq!(count_op(&m, Opcode::BinaryConst), 0, "{m:?}");
    assert_eq!(count_op(&m, Opcode::JmpIfTrue), 0, "{m:?}");
    assert_eq!(count_op(&m, Opcode::JmpIfFalse), 0, "{m:?}");
    assert_eq!(count_op(&m, Opcode::StrictEq), 2, "{m:?}");
    assert_eq!(count_op(&m, Opcode::CmpImmJmp), 2, "{m:?}");
}
