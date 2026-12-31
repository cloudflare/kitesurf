// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode emission and semantic tests for logical lowering, Mov coalescing,
//! constant folding past directive prologues, TDZ dedup, and pure method calls.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{compile_source, eval_both};
use crate::atom::AtomTable;
use crate::compiler::bytecode::{ChunkArena, ChunkBody, ExtOp, Opcode, decode_a, decode_bx, decode_op};
use crate::compiler::instruction_words;
use crate::value::ChunkId;

fn body_named<'a>(chunks: &'a ChunkArena, atoms: &AtomTable, name: &str) -> &'a ChunkBody {
    (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident())
        .find(|body| atoms.resolve(body.name) == Some(name))
        .unwrap_or_else(|| panic!("chunk named {name} not found"))
}

fn count_op(body: &ChunkBody, target: Opcode) -> usize {
    let mut count = 0usize;
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == target {
            count += 1;
        }
        pc += instruction_words(word);
    }
    count
}

fn count_ext(body: &ChunkBody, target: ExtOp) -> usize {
    let mut count = 0usize;
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext && decode_a(word) == target as u8 {
            count += 1;
        }
        pc += instruction_words(word);
    }
    count
}

fn has_load_smi(body: &ChunkBody, imm: u16) -> bool {
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::LoadSmi && decode_bx(word) == imm {
            return true;
        }
        pc += instruction_words(word);
    }
    false
}

#[test]
fn boolean_logical_and_return_predicates_avoid_binary_const() {
    let terms_36: String = (1..=36)
        .map(|n| format!("{n} === c"))
        .collect::<Vec<_>>()
        .join(" || ");
    let source = format!(
        "function f(c) {{ return c === 32 || c === 9 || c === 11 || c === 12 || c === 160; }}
         function longOr(c) {{ return {terms_36}; }}
         function g(a) {{ let ok = a >= 65 && a <= 90; return ok; }}"
    );
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    for name in ["f", "longOr", "g"] {
        let body = body_named(&chunks, &atoms, name);
        assert_eq!(
            count_op(body, Opcode::BinaryConst),
            0,
            "{name}: {:?}",
            body.code
        );
        assert_eq!(
            count_op(body, Opcode::JmpIfTrue),
            0,
            "{name}: {:?}",
            body.code
        );
        assert_eq!(
            count_op(body, Opcode::JmpIfFalse),
            0,
            "{name}: {:?}",
            body.code
        );
    }
    let run = format!(
        "{source}
         let hits = 0;
         function bump(v) {{ hits++; return v; }}
         function sc(c) {{ return c === 32 || bump(c) === 9; }}
         [f(32), f(160), f(65), f(NaN), longOr(1), longOr(36), longOr(37), longOr(NaN),
          g(65), g(90), g(64), g(91), g(NaN), sc(32), hits, sc(9), hits].join(',')"
    );
    assert_eq!(
        eval_both(&run),
        "true,true,false,false,true,true,false,false,true,true,false,false,false,true,0,true,1"
    );
}

#[test]
fn left_constant_commutatives_and_relational_flips() {
    let source = "function f(x) { return (8 & x) + (4 | x) + (2 ^ x) + (3 * x); }
        function g(ch) { if (65 <= ch && ch <= 90) return 1; return 0; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let f = body_named(&chunks, &atoms, "f");
    assert_eq!(count_op(f, Opcode::BinaryConst), 0, "{:?}", f.code);
    assert!(count_op(f, Opcode::BitAndImm) >= 1, "{:?}", f.code);
    assert!(count_op(f, Opcode::BitOrImm) >= 1, "{:?}", f.code);
    assert!(count_op(f, Opcode::BitXorImm) >= 1, "{:?}", f.code);
    assert!(count_op(f, Opcode::MulImm) >= 1, "{:?}", f.code);
    let g = body_named(&chunks, &atoms, "g");
    assert!(
        !has_load_smi(g, 65),
        "unexpected LoadSmi 65 in {:?}",
        g.code
    );

    let run = format!(
        "{source}
         let log = '';
         const o = {{ valueOf() {{ log += 'v'; return 70; }} }};
         let err = '';
         try {{ 8 * 1n; }} catch (e) {{ err = e.name; }}
         [f(5), g(64), g(65), g(90), g(91), g(NaN), 1 + 'a', 65 <= NaN, 65 <= 65, 65 <= '70',
          65 <= o, log, err].join(',')"
    );
    assert_eq!(
        eval_both(&run),
        "27,0,1,1,0,0,1a,false,true,true,true,v,TypeError"
    );
}

#[test]
fn not_folding_preserves_nan_and_eliminates_not() {
    let source = "function f(a, b) { return !(a === b); }
        function g(a, b) { return !!(a === b); }
        function h(a) { return !(a === 1 || a === 2); }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    for name in ["f", "g", "h"] {
        let body = body_named(&chunks, &atoms, name);
        assert_eq!(count_op(body, Opcode::Not), 0, "{name}: {:?}", body.code);
    }
    let run = format!(
        "{source}
         [!(NaN < 1), !(NaN === NaN), f(1, 2), f(2, 2), g(1, 1), g(1, 2), h(1), h(2), h(3)].join(',')"
    );
    assert_eq!(
        eval_both(&run),
        "true,true,true,false,true,false,false,false,true"
    );
}

#[test]
fn non_boolean_return_logicals_and_mov_peepholes() {
    let source = "function f(a, b) { return a || b; }
        function g(a, b) { return a && b; }
        function h(a, b) { return a ?? b; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    for name in ["f", "g", "h"] {
        let body = body_named(&chunks, &atoms, name);
        assert_eq!(count_op(body, Opcode::Mov), 0, "{name}: {:?}", body.code);
    }
    let run = format!(
        "{source}
         let calls = 0;
         function rhs() {{ calls++; return 9; }}
         function fSc(a) {{ return a || rhs(); }}
         function gSc(a) {{ return a && rhs(); }}
         function hSc(a) {{ return a ?? rhs(); }}
         function alias(x) {{
             try {{ x = x === 1 || (() => {{ throw 'boom'; }})(); }} catch (e) {{}}
             return x;
         }}
         function aliasOk(x) {{ x = x === 1 || x === 2; return x; }}
         [f(0, 5), f(3, 5), g(0, 5), g(3, 5), h(0, 5), h(null, 5), h(undefined, 5), h('', 5),
          fSc(4), gSc(0), hSc(0), calls, alias(2), aliasOk(2), aliasOk(3)].join(',')"
    );
    assert_eq!(eval_both(&run), "5,3,0,5,0,5,5,,4,0,0,0,2,true,false");
}

#[test]
fn retarget_ext_allocations_eliminates_mov() {
    let source = "function f(a) { let x = [1, 2, 3, 4]; x = [a]; return x; }
        function g(a) { let x = [1, 2, 3, 4]; x = [a + 1]; return x; }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let f = body_named(&chunks, &atoms, "f");
    // Only the element-window copy for `a` remains in `f`; `NewArray` targets `x` directly,
    // and `g` avoids even that copy because `a + 1` computes straight into the window slot.
    assert_eq!(count_op(f, Opcode::Mov), 1, "{:?}", f.code);
    let g = body_named(&chunks, &atoms, "g");
    assert_eq!(count_op(g, Opcode::Mov), 0, "{:?}", g.code);
    let run = format!("{source} [f(7)[0], g(7)[0]].join(',')");
    assert_eq!(eval_both(&run), "7,8");
}

#[test]
fn scan_owner_consts_past_use_strict_and_preserves_tdz() {
    let source = r#"(() => {
        "use strict";
        const a = Object();
        const K = 42;
        return function f(x) { return x === K; };
    })()"#;
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let f = body_named(&chunks, &atoms, "f");
    assert_eq!(count_op(f, Opcode::GetUpval), 0, "{:?}", f.code);
    assert_eq!(
        eval_both(&format!("const f = {source}; [f(42), f(41)].join(',')")),
        "true,false"
    );
    let tdz = r#"(() => {
        "use strict";
        function f() { return K; }
        try { f(); return "bad"; } catch (e) { return e.name; }
        const K = 42;
    })()"#;
    assert_eq!(eval_both(tdz), "ReferenceError");
}

#[test]
fn upval_tdz_dedup_within_basic_block_and_across_labels() {
    let source = "function outer() {
        a();
        let y = 1;
        function a() { return b(); }
        function b() { return y + y + y; }
        function c(k) { if (k) return y; return y; }
        return b;
    }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let b = body_named(&chunks, &atoms, "b");
    let c = body_named(&chunks, &atoms, "c");
    assert_eq!(count_ext(b, ExtOp::CheckTdz), 1, "b: {:?}", b.code);
    assert_eq!(count_ext(c, ExtOp::CheckTdz), 2, "c: {:?}", c.code);
    let runtime = "(() => {
        let log = [];
        function f() {
            try { log.push(y); } catch (e) { log.push('t:' + e.name); }
            try { log.push(y); } catch (e) { log.push('c:' + e.name); }
        }
        f();
        let y = 7;
        return log.join(',');
    })()";
    assert_eq!(eval_both(runtime), "t:ReferenceError,c:ReferenceError");
}

#[test]
fn widened_pure_args_keep_call_method_ic_and_preserve_order() {
    let source = "function f(o, x, c) {
        o.m(undefined);
        o.m({ a: x });
        o.m(c ? 1 : 2);
        o.m(typeof x);
    }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let f = body_named(&chunks, &atoms, "f");
    assert_eq!(count_op(f, Opcode::CallMethodIc), 4, "{:?}", f.code);
    assert_eq!(count_op(f, Opcode::Call), 0, "{:?}", f.code);
    let order = "(() => {
        let o1 = { m() { return 1; } };
        let r1 = o1.m((o1.m = () => 2, 1));
        let o2 = { m() { return 1; } };
        let r2 = o2.m({ [(() => { o2.m = () => 2; return 'a'; })()]: 1 });
        let o3 = { m() { return 1; } };
        Object.defineProperty(globalThis, '__getter', {
            configurable: true,
            get() { o3.m = () => 2; return 0; }
        });
        let r3 = o3.m(typeof __getter);
        delete globalThis.__getter;
        return [r1, r2, r3].join(',');
    })()";
    assert_eq!(eval_both(order), "1,1,1");
}

#[test]
fn array_literal_method_args_emit_get_prop_and_call() {
    let source = r#"function f(a, i) { return a.concat([i]); }
        function g(r) { return JSON.stringify(r, ["id", "name"]); }
        function h(r) { return JSON.stringify(r, ["a", "b", "c", "d"]); }"#;
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    for name in ["f", "g", "h"] {
        let body = body_named(&chunks, &atoms, name);
        assert_eq!(
            count_op(body, Opcode::CallMethodIc),
            0,
            "{name}: {:?}",
            body.code
        );
        assert!(
            count_op(body, Opcode::GetPropIc) >= 1,
            "{name}: {:?}",
            body.code
        );
        assert!(count_op(body, Opcode::Call) >= 1, "{name}: {:?}", body.code);
    }
    let run = format!(
        "{source}
         let o = {{ m(a) {{ return a[0]; }} }};
         let order = o.m([(o.m = () => 99, 7)]);
         [
             f([1, 2], 3).join(','),
             g({{ id: 7, name: 'Ann', extra: 1 }}),
             h({{ a: 1, b: 2, c: 3, d: 4, e: 5 }}),
             order,
         ].join('|')"
    );
    assert_eq!(
        eval_both(&run),
        r#"1,2,3|{"id":7,"name":"Ann"}|{"a":1,"b":2,"c":3,"d":4}|7"#
    );
}

#[test]
fn non_binary_assign_method_calls_emit_get_prop_and_call() {
    let source = "function two(a) { return Object.assign({}, a); }
        function three(a, b) { return Object.assign({}, a, b); }
        function one(a) { return Object.assign(a); }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let two = body_named(&chunks, &atoms, "two");
    assert_eq!(count_op(two, Opcode::CallMethodIc), 1, "{:?}", two.code);
    assert_eq!(count_op(two, Opcode::Call), 0, "{:?}", two.code);
    for name in ["three", "one"] {
        let body = body_named(&chunks, &atoms, name);
        assert_eq!(
            count_op(body, Opcode::CallMethodIc),
            0,
            "{name}: {:?}",
            body.code
        );
        assert!(
            count_op(body, Opcode::GetPropIc) >= 1,
            "{name}: {:?}",
            body.code
        );
        assert!(count_op(body, Opcode::Call) >= 1, "{name}: {:?}", body.code);
    }
    let run = format!(
        "{source}
         let o = {{ assign(a, b, c) {{ return a + b + c; }} }};
         let order = o.assign(1, (o.assign = () => 99, 2), 3);
         [
             JSON.stringify(two({{ a: 1 }})),
             JSON.stringify(three({{ a: 1 }}, {{ b: 2 }})),
             JSON.stringify(one({{ c: 3 }})),
             order,
         ].join('|')"
    );
    assert_eq!(eval_both(&run), r#"{"a":1}|{"a":1,"b":2}|{"c":3}|6"#);
}

#[test]
fn deep_logical_chain_over_512_compiles_and_runs() {
    let chain: String = (0..600)
        .map(|n| format!("x === {n}"))
        .collect::<Vec<_>>()
        .join(" || ");
    let source = format!(
        "function big(x) {{ return {chain}; }}
         [big(599), big(600)].join(',')"
    );
    assert_eq!(eval_both(&source), "true,false");
}
