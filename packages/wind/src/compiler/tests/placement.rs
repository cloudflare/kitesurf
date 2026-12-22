// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Values are computed where they are needed: arguments in the window of their call, and results
//! in their variable. A copy is only left where something could tell the difference.

use super::*;
use crate::compiler::bytecode::{ChunkBody, ExtOp, Opcode, decode_a, decode_bx, decode_op};
use crate::compiler::lazy_store::LazyPolicy;
use crate::realm::RealmOptions;

fn body_of(chunks: &ChunkArena, atoms: &AtomTable) -> ChunkBody {
    (1..=chunks.len() as u32)
        .filter_map(|raw| chunks.get(ChunkId::new(core::num::NonZeroU32::new(raw)?)))
        .filter_map(|chunk| chunk.as_resident())
        .find(|body| atoms.resolve(body.name) == Some("f"))
        .expect("function f")
        .clone()
}

/// The function `f` as the general compiler compiles it.
fn general(source: &str) -> ChunkBody {
    let (chunks, atoms, _) = compile_source(source).expect(source);
    let body = body_of(&chunks, &atoms);
    verify_chunk(&body).expect(source);
    body
}

/// The function `f` as the single pass compiles it.
fn single_pass(source: &str) -> ChunkBody {
    let (mut heap, mut atoms) = (Heap::new(), AtomTable::new());
    let mut chunks = ChunkArena::new();
    let compiled = crate::compiler::single_pass::try_compile_script_single_pass(
        source,
        &mut heap,
        &mut atoms,
        &mut chunks,
    );
    compiled.expect(source).expect(source);
    body_of(&chunks, &atoms)
}

fn ops(body: &ChunkBody) -> Vec<Opcode> {
    let mut ops = Vec::new();
    let mut pc = 0;
    while pc < body.code.len() {
        ops.push(decode_op(body.code[pc]));
        pc += instruction_words(body.code[pc]);
    }
    ops
}

fn assert_ops(source: &str, expected: &[Opcode]) {
    assert_eq!(ops(&general(source)), expected, "{source}");
}

fn copies(source: &str) -> usize {
    let ops = ops(&general(source));
    ops.iter().filter(|&&op| op == Opcode::Mov).count()
}

#[test]
fn a_declared_variable_is_where_its_call_leaves_the_result() {
    let expected = [
        Opcode::Mov,
        Opcode::LoadSmi,
        Opcode::CallMethodIc,
        Opcode::GetGlobalIc,
        Opcode::Mov,
        Opcode::Call,
        Opcode::GetGlobalIc,
        Opcode::Mov,
        Opcode::Mov,
        Opcode::Call,
        Opcode::Return,
    ];
    for source in [
        "function f(o) { const a = o.m(1); const b = g(a); return h(a, b) }",
        "function f(o) { var a = o.m(1), b = g(a); return h(a, b) }",
    ] {
        assert_ops(source, &expected);
    }
}

#[test]
fn a_chain_of_calls_finds_each_receiver_in_place() {
    let expected = [
        Opcode::Mov,
        Opcode::CallMethodIc,
        Opcode::LoadSmi,
        Opcode::CallMethodIc,
        Opcode::CallMethodIc,
        Opcode::Return,
    ];
    assert_ops("function f(s) { return s.a().b(1).c() }", &expected);
}

#[test]
fn calls_among_arguments_leave_their_results_in_the_window() {
    let expected = [
        Opcode::Mov,
        Opcode::GetElem,
        Opcode::GetGlobalIc,
        Opcode::Mov,
        Opcode::Call,
        Opcode::LoadSmi,
        Opcode::Call,
        Opcode::Return,
    ];
    assert_ops("function f(o, k, x) { return o[k](g(x), 1) }", &expected);
    let expected = [
        Opcode::GetGlobalIc,
        Opcode::GetGlobalIc,
        Opcode::Mov,
        Opcode::Construct,
        Opcode::LoadSmi,
        Opcode::Construct,
        Opcode::Return,
    ];
    assert_ops("function f(x) { return new A(new B(x), 2) }", &expected);
}

#[test]
fn every_arm_of_a_returned_choice_returns_on_its_own() {
    let expected = [
        Opcode::JmpIfFalse,
        Opcode::Return,
        Opcode::JmpIfTrue,
        Opcode::Return,
        Opcode::GetPropIc,
        Opcode::Return,
    ];
    assert_ops("function f(a, b, c) { return a ? b : c && c.d }", &expected);
}

#[test]
fn patterns_and_loops_write_to_their_variables() {
    let expected = [
        Opcode::Ext,
        Opcode::Ext,
        Opcode::GetPropIc,
        Opcode::GetPropIc,
        Opcode::GetPropIc,
        Opcode::Add,
        Opcode::Add,
        Opcode::Return,
    ];
    assert_ops(
        "function f(o) { const { a, b, c: d } = o; return a + b + d }",
        &expected,
    );
    // The argument of the call comes right from the register that the iterator writes to.
    let body = general("function f(x) { for (const y of x) g(y) }");
    let step =
        |word: &&u32| decode_op(**word) == Opcode::Ext && decode_a(**word) == ExtOp::IterStep as u8;
    let step = *body.code.iter().find(step).expect("step");
    let value = decode_bx(step) & 0xFF;
    let reads = |word: &&u32| decode_op(**word) == Opcode::Mov && decode_bx(**word) == value;
    let read = *body.code.iter().find(reads).expect("argument");
    assert!(u16::from(decode_a(read)) > value + 2, "{:?}", body.code);
}

#[test]
fn a_variable_that_already_has_the_value_is_not_written_again() {
    let expected = [
        Opcode::JmpIfTrue,
        Opcode::NewObject,
        Opcode::GetPropIc,
        Opcode::JmpIfFalse,
        Opcode::GetPropIc,
        Opcode::SetPropIc,
        Opcode::Return,
    ];
    let source = "function f(o) { o = o || {}; o.a = o.a && o.b; return o }";
    assert_ops(source, &expected);
}

#[test]
fn only_variables_that_an_inner_function_assigns_are_copied() {
    let expected = [
        Opcode::GetGlobalIc,
        Opcode::Mov,
        Opcode::Call,
        Opcode::SetPropIc,
        Opcode::GetPropIc,
        Opcode::GetGlobalIc,
        Opcode::Mov,
        Opcode::Call,
        Opcode::Add,
        Opcode::SetPropIc,
        Opcode::Ext,
        Opcode::Return,
    ];
    let source = |inner: &str| {
        format!("function f(o, p) {{ o.a = g(p); o.b = o.c + h(p); return () => {inner} }}")
    };
    assert_ops(&source("[o, p]"), &expected);
    assert_eq!(copies(&source("o = p")), 4);
    assert_eq!(copies(&source("{ for (o of p) ; }")), 4);
    assert_eq!(copies(&source("[o] = p")), 4);
    let fields = "function f(o, p) { o.a = g(p); return class { x = o; y = p.q } }";
    assert_eq!(copies(fields), 1);
}

#[test]
fn a_call_reads_its_method_itself_if_the_arguments_run_no_code() {
    let expected = [
        Opcode::BitOrImm,
        Opcode::Mov,
        Opcode::AddIntImm,
        Opcode::Not,
        Opcode::BinaryConst,
        Opcode::CallMethodIc,
        Opcode::Return,
    ];
    let source = "function f(o, i) { i = i | 0; o.m(i + 1, !o, i === 2) }";
    assert_ops(source, &expected);
}

#[test]
fn new_values_are_made_in_their_variable() {
    let source =
        "function f(a) { var t; t = typeof a; t = (0, () => a); t = {a, b: 1}; t = /x/; return t }";
    assert_eq!(copies(source), 0);
    // These only copy their two elements.
    assert_eq!(copies("function f(a) { var t; t = [a, a]; return t }"), 2);
}

#[test]
fn the_single_pass_computes_receivers_in_place() {
    let source = "function f(o) { var r = Math.max(o.a.b(1), 2); this.n += 1; return r }";
    let expected = [
        Opcode::GetGlobalIc,
        Opcode::GetPropIc,
        Opcode::GetPropIc,
        Opcode::LoadSmi,
        Opcode::CallMethodIc,
        Opcode::LoadSmi,
        Opcode::Call,
        Opcode::GetPropIc,
        Opcode::LoadSmi,
        Opcode::Add,
        Opcode::SetPropIc,
        Opcode::Return,
    ];
    assert_eq!(ops(&single_pass(source)), expected);
}

/// Runs each function body with both compilers, with all functions compiled at once and each in
/// its first call.
fn check(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for force in [false, true] {
        let lazy = LazyPolicy {
            min_bytes: 0,
            force,
        };
        let options = RealmOptions {
            lazy,
            ..RealmOptions::default()
        };
        let mut engine = crate::Engine::with_options(options).expect("engine");
        for (body, expected) in cases {
            for prefix in ["", "[...[]]; "] {
                let source = format!("{prefix}(function () {{ {body} }})()");
                let got = engine.eval_script(&source);
                let got = got.unwrap_or_else(|error| error.to_string());
                if got != *expected {
                    failures.push(format!("late {force}: {source}: got {got}, not {expected}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_variable_keeps_its_value_until_the_new_one_is_there() {
    check(&[
        (
            "var x = 1, f = () => { throw 2 }; try { x = f() } catch (e) { return x + e }",
            "3",
        ),
        (
            "var x = 1, f = () => { throw 2 }; try { x = { a: f() } } catch (e) { return x + e }",
            "3",
        ),
        (
            "let x = 1; const h = (g) => g() + 1, g = () => x; x = h(g); return x",
            "2",
        ),
        (
            "let x = { n: 1 }; x = { n: x.n + 1, m: x }; return x.n + x.m.n",
            "3",
        ),
        (
            "let x = { n: 1 }; const get = () => x; x = { a: get().n }; return x.a",
            "1",
        ),
        (
            "let x = 0, y = 5; const get = () => x; x = y && get() + 1; return x",
            "1",
        ),
        ("let x = 0, y = 5; x = y && x + 1; return x", "1"),
        ("let x = 0; x = x || (x = 4, x + 1); return x", "5"),
        ("var a = 1; var { a = a + 1 } = {}; return a", "2"),
        ("var a = 1; var [a = a + 1] = []; return a", "2"),
        (
            "var o = { o: 1, p: 2 }; var { o, p } = o; return o + p",
            "3",
        ),
        ("for (var x of [1, 2]) ; return x", "2"),
        ("for (var x in { a: 1, b: 2 }) ; return x", "b"),
        (
            "try { throw 1 } catch (e) { for (var e of [2]) ; return e }",
            "2",
        ),
        (
            "try { throw 1 } catch (e) { for (var e of []) ; return e }",
            "1",
        ),
        (
            "try { throw 1 } catch (e) { var e = (() => e + 1)(); return e }",
            "2",
        ),
        ("return ((x) => { for (var x of [2]) ; return x })(1)", "2"),
        (
            "const r = []; for (const x of [1, 2]) r.push(() => x);
             for (const k in { a: 1 }) r.push(() => k); return r.map((f) => f()).join()",
            "1,2,a",
        ),
    ]);
}

#[test]
fn a_variable_without_a_register_is_never_needed() {
    let id = "const id = (v) => v;";
    let cases: Vec<(String, &str)> = [
        (
            "var r = [x, typeof x]; var x = id(1); return r.join() + x",
            ",undefined1",
        ),
        ("var x = id(typeof x); return x", "undefined"),
        (
            "var g = () => x, b = g(); var x = id(1); return b + '' + g()",
            "undefined1",
        ),
        (
            "var x = id(1); function get() { return x } return get()",
            "1",
        ),
        (
            "var y = get(); var x = id(1); function get() { return typeof x } return y + get()",
            "undefinednumber",
        ),
        (
            "{ let x = id(1); function get() { return x } return get() }",
            "1",
        ),
        ("if (0) { var x = 1 } var x = id(2); return x", "2"),
        (
            "for (var x = 0; x < 3; x++) ; var y = x, x = id(9); return y + x",
            "12",
        ),
        ("var x = id(1); var x = id(x + 1); return x", "2"),
        ("var x = id(1); return eval('x')", "1"),
        ("eval('var x = 4'); var y = id(x); return y", "4"),
        (
            "const r = []; for (let i = 0; i < 3; i++) { if (i === 1) continue;
             const v = id(i); r.push(() => v + i) } return r.map((g) => g()).join()",
            "0,4",
        ),
        (
            "switch (1) { case 0: let x = id(1); case 1: try { x } catch (e) { return e.name } }",
            "ReferenceError",
        ),
        (
            "function* g() { var a = id(yield 1); const b = id(a); yield a + b }
             const it = g(); it.next(); return it.next(4).value",
            "8",
        ),
        (
            "const fib = (n) => { if (n < 2) return n; const a = fib(n - 1), b = fib(n - 2);
             return a + b }; return fib(10)",
            "55",
        ),
        (
            "const f = (o) => { const { a, b = a } = o, [c, d = b] = id([a]); var e = id(c);
             return [a, b, c, d, e].join() }; return f({ a: 1 }) + ';' + f({ a: 2, b: 3 })",
            "1,1,1,1,1;2,3,2,3,2",
        ),
        (
            "const c = (a) => { const x = a ? id(a) : id(5), y = a || id(6), z = id({ q: 7 }).q;
             return x + y + z }; return c(0) + ',' + c(1)",
            "18,9",
        ),
    ]
    .iter()
    .map(|&(body, expected)| (format!("{id} {body}"), expected))
    .collect();
    let cases: Vec<(&str, &str)> = cases
        .iter()
        .map(|(body, want)| (body.as_str(), *want))
        .collect();
    check(&cases);
}

#[test]
fn operands_that_other_code_changes_are_read_first() {
    check(&[
        (
            "let o = { n: 1 }; const first = o, p = { get v() { o = { n: 5 }; return 2 } };
             o.n = p.v + 1; return first.n + ',' + o.n",
            "3,5",
        ),
        (
            "let o = { n: 1 }; const first = o, p = { get v() { [o] = [{ n: 5 }]; return 2 } };
             o.n += p.v; return first.n + ',' + o.n",
            "3,5",
        ),
        (
            "let i = 1; const step = () => { for (i of [5]) ; return 1 };
             return i + step() + i",
            "7",
        ),
        (
            "let o = { n: 1 }; const first = o; class C { x = (o = { n: 5 }) }
             o.n = new C().x.n + 1; return first.n + ',' + o.n",
            "6,5",
        ),
        (
            "let n = 1; const r = []; for (let i = 0; i < 2; i++) { r.push(n + { get v() {
             return n += 1 } }.v) } return r.join()",
            "3,5",
        ),
        (
            "const o = { m: () => 'old' }, a = { valueOf() { o.m = () => 'new'; return 1 } };
             return o.m(a + 1) + o.m(-a)",
            "oldnew",
        ),
        (
            "let x = 1; { function x2() {} } return x + typeof x2",
            "1function",
        ),
        (
            "var x = 1; { function x() {} } return typeof (x | 0)",
            "number",
        ),
        (
            "const f = function () { var o = {}; o[this] = 1; o[this] += 1; o[this]++;
             return typeof this + o[String(this)] }; return f.call({})",
            "object3",
        ),
        (
            "var k = { toString() { n++; return 'p' } }, n = 0, o = { p: 1 }; o[k] += 1; o[k]++;
             return typeof k + n + o.p",
            "object23",
        ),
    ]);
}

#[test]
fn windows_stay_together_whatever_their_values_need() {
    check(&[
        (
            "let a; const add = (p, q) => p + q;
             return [add(([a] = [4], a), 5), add(1, ([a] = [2], a)), a].join()",
            "9,3,2",
        ),
        (
            "let a; const o = { m(p, q) { return this === o && p + q } };
             return [([a] = [o], a).m(([a] = [4], a), 6), o[([a] = ['m'], a)](1, 2)].join()",
            "10,3",
        ),
        (
            "let a; function P(p, q) { this.s = p + q } const o = { m: (p, q) => p + q };
             return [new P(([a] = [4], a), 6).s, o?.m(([a] = [4], a), 6)].join()",
            "10,10",
        ),
        (
            "class A { m(p, q) { return p + q } #p(p, q) { return p * q }
             t(o) { return this.#p(this.#p(2, 3), 4) + this.m(this.m(1, 2), 3) } }
             class B extends A { m(p, q) { return super.m(super.m(p, q), 1) } }
             return new A().t() + ',' + new B().m(5, 6)",
            "30,12",
        ),
        (
            "const o = { n: 0, m(x) { this.n += x; return this } };
             return o.m(1).m(o.m(2).n).m(3).m(4).m(5).m(6).m(7).m(8).m(9).m(10).n
                 + o?.m(1)?.m(2).m?.(3).n",
            "122",
        ),
    ]);
}

#[test]
fn returned_choices_have_the_value_of_the_arm_that_was_taken() {
    check(&[
        (
            "const r = [(a, b) => a && b, (a, b) => a || b, (a, b) => a ?? b, (a, b) => a ? b : a,
                 (a, b) => (a && b, a ? b ? 1 : 2 : 3), function (a, b) { return a && b && a + b }];
             const values = [[0, 1], [1, 2], [null, ''], ['', undefined], ['x', 0]];
             return values.map((v) => r.map((f) => String(f(...v))).join()).join(';')",
            "0,1,0,0,3,0;2,1,1,2,1,3;null,,,null,3,null;,undefined,,,3,;0,x,x,0,2,0",
        ),
        (
            "const log = [], f = (a) => { try { return a ? a && 1 : 2 } finally { log.push(a) } };
             return [f(1), f(0), ...log].join()",
            "1,2,1,0",
        ),
        (
            "function* g(a) { return a ? yield a : a || 3 } const it = g(0);
             return it.next().value",
            "3",
        ),
    ]);
}
