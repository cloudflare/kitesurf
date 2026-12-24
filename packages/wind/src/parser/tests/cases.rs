// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 syntax coverage, cover grammar, early errors, and depth controls.

use super::super::ast::{ExprKind, StmtKind};
use super::{parse_err, parse_module_err, parse_ok, parse_program};

#[test]
fn arrow_functions_and_cover_grammar() {
    for source in [
        "const f = x => x + 1;",
        "const f = (x, y) => x + y;",
        "const f = (a, b = 1, ...c) => c;",
        "const f = ({ a, b = 2 }, [c, ...d]) => a;",
        "const f = (a = 1, b = 2) => ({ a, b });",
        "const f = () => {};",
        "const f = async () => await 1;",
        "const f = async x => await x;",
        "const f = async (a, b = 1) => a + b;",
        "const f = (a,) => a;",
        "const f = async (a,) => a;",
        "const f = x => y => x + y;",
        "const f = ({ a = 1 }) => a;",
        "const f = ([a = 1]) => a;",
        "async function f() { const g = () => await; }",
        "function* g() { const f = () => yield; }",
        "const f = (await) => await;",
    ] {
        parse_ok(source);
    }
    for source in [
        "(a, a) => a;",
        "(a = 1) => { \"use strict\"; };",
        "async (await) => 1;",
        "function* g() { const f = (yield) => 1; }",
        "async function f() { const g = () => await 1; }",
        "function* g() { const f = () => yield 1; }",
        "x\n=> x;",
        "const f = ((a)) => a;",
        "async function f() { (x = await 1) => x; }",
    ] {
        parse_err(source);
    }
    let (program, atoms) = parse_program("async x => await x", false).expect("arrow");
    let stmt = program.statements()[0];
    let expr = match &program.arena.stmt(stmt).kind {
        StmtKind::Expr { expr } => *expr,
        _ => panic!("expected expr"),
    };
    assert!(matches!(program.arena.expr(expr).kind, ExprKind::Arrow(_)));
    let _ = atoms;
}

#[test]
fn failed_arrow_attempts_are_not_reparsed() {
    let mut plain = String::from("b.replace(/a/g,\"\")");
    let mut asyncs = String::from("b.replace(/a/g,\"\")");
    for _ in 0..60 {
        plain = format!("(b={plain})");
        asyncs = format!("async(b={asyncs})");
    }
    let mut arrows = String::new();
    for _ in 0..40 {
        arrows = format!("(c=(d)=>{{{arrows}}},/a/)");
    }
    for source in [plain, asyncs, arrows] {
        parse_ok(&source);
    }
    for source in [
        "(a=/x/)=>a",
        "async(a=/x/)=>a",
        "(a=(b=/x/)=>b)=>a",
        "((a=/x/)=>a)(1)",
        "(a=(b=/x/))=>a",
        "function* g(){ (a=(b=/x/, yield)); }",
        "async function f(){ (a=(b=/x/, await 1)); }",
    ] {
        parse_ok(source);
    }
    for source in [
        "function* g(){ (a=yield)=>1 }",
        "async function f(){ (a=await 1)=>1 }",
        "(a)\n=>a",
    ] {
        parse_err(source);
    }
}

#[test]
fn destructuring_and_assignment_targets() {
    for source in [
        "({ a, b } = obj);",
        "[a, ...b] = arr;",
        "({ a = 1, b: { c = 2 } = {} } = obj);",
        "[a = 1] = arr;",
        "({ ...rest } = obj);",
        "for ({ a = 1 } of [{}]) {}",
        "for ({ a = 1 } in obj) {}",
        "(a?.b).c = 1;",
        "(a) = 1;",
        "(a.b) = 1;",
        "([a = 1]);",
        "let { a, a: b } = obj;",
        "var { a, a } = obj;",
        "let [first = 10, second = 20, ...tail] = arr;",
        "var { a, a } = function f() { return o; }();",
    ] {
        parse_ok(source);
    }
    for source in [
        "({ a }) = o;",
        "1 = 2;",
        "a + b = 1;",
        "a?.b = 1;",
        "a?.b.c = 1;",
        "a?.() = 1;",
        "[...a, b] = c;",
        "({ a() {} } = o);",
        "({ a = 1 });",
        "let { a, a } = o;",
        "for (a + b of c) {}",
        "for (a?.b in c) {}",
        "for (var a, b of c) {}",
        "for (var a = 1 of c) {}",
        "for (const a = 1 in c) {}",
    ] {
        parse_err(source);
    }
}

#[test]
fn for_head_nested_in() {
    for source in [
        "for ([x = 'x' in {}] of [[]]) {}",
        "for ({ prop = 'x' in {} } of [{}]) {}",
        "for ({ x: prop = 'x' in {} } of [{}]) {}",
        "for ([a in b];;) break;",
        "for ({ p: a in b };;) break;",
        "for ([a = b in c];;) break;",
        "for ({ a = 1 } in obj) {}",
    ] {
        parse_ok(source);
    }
    for source in ["for (a = b in c;;) break;", "for (a in b;;) break;"] {
        parse_err(source);
    }
}

#[test]
fn brackets_allow_in_inside_for_heads() {
    for source in [
        "for ((a in b);;) break;",
        "for (f(a in b);;) break;",
        "for (new C(a in b);;) break;",
        "for (a[b in c];;) break;",
        "for (a?.[b in c];;) break;",
        "for (`${a in b}`;;) break;",
        "for (t`${a in b}`;;) break;",
        "for (import(a in b);;) break;",
        "for (var [x = \"x\" in {}] of [[]]) {}",
        "for (var { x = \"x\" in {} } of [{}]) {}",
        "for (let { [a in b]: x } of [{}]) {}",
        "for (class { [a in b]() {} };;) break;",
        "for (class { x = a in b };;) break;",
        "for ((x = a in b) => 0;;) break;",
    ] {
        parse_ok(source);
    }
    for source in [
        "for (var x = a in b;;) break;",
        "for (var [x] = a in b;;) break;",
        "for (a ? b : c in d;;) break;",
        "for (x => a in b;;) break;",
    ] {
        parse_err(source);
    }
}

#[test]
fn arrow_body_in_for_head() {
    for source in [
        "for (x => a;;) break;",
        "for (x => { a in b };;) break;",
        "for ((a = b in c) => 0;;) break;",
    ] {
        parse_ok(source);
    }
    for source in ["for (x => 0 in 1;;) break;", "for (x => a in b;;) break;"] {
        parse_err(source);
    }
}

#[test]
fn for_of_async_head_early_error() {
    for source in ["for (async of [1]);", "var async; for (async of [1]) {}"] {
        parse_err(source);
    }
    for source in [
        "var async; for ((async) of [1]);",
        "var async; for (async in { a: 1 });",
        r"var async; for (\u0061sync of [1]);",
        "for (async of => 1;;) break;",
        "async function fn() { for await (async of [7]); }",
    ] {
        parse_ok(source);
    }
}

#[test]
fn optional_chaining_and_member_forms() {
    parse_ok("a?.b?.[c]?.(d);");
    parse_ok("a?.b?.c;");
    parse_ok("delete a?.b;");
    parse_ok("a?.b\ng?.h;");
    parse_err("a?.b`tag`;");
    parse_err("super?.x;");
    parse_err("new a?.b();");
    parse_ok("new a.b();");
    parse_ok("new new Foo()();");
    parse_ok("function f() { new.target; }");
    parse_err("new.target;");
}

#[test]
fn long_operator_chains_parse_iteratively() {
    let unary_520 = format!("{}0", "!\n".repeat(520));
    parse_ok(&unary_520);
    parse_ok(&format!("{}0", "!".repeat(1024)));
    parse_err(&format!("{}0", "!".repeat(1025)));
    parse_ok(&format!("{}1", "2**".repeat(1024)));
    parse_err(&format!("{}1", "2**".repeat(1025)));
    parse_ok("2 ** -3");
    parse_err("-2 ** 3");
    parse_err("2 ** -3 ** 4");
}

#[test]
fn sloppy_call_assignment_targets_cover_grammar() {
    for source in [
        "function f(){} f() = 1;",
        "function f(){} f() = g();",
        "function f(){} f() += 1;",
        "function f(){} f() **= 2;",
        "function f(){} f() -= 1;",
        "function f(){} f() /= 2;",
        "function f(){} f() %= 2;",
        "function f(){} f() <<= 2;",
        "function f(){} f() |= 2;",
        "function f(){} f() ^= 2;",
        "function f(){} f()++;",
        "function f(){} ++f();",
        "function f(){} (f()) = 1;",
        "function f(){} ((f())) += 1;",
        "function f(){} (f())++;",
        "function f(){} ++((f()));",
        "function f(){} for (f() in {}) {}",
        "function f(){} for (f() in {a:1}) {}",
        "function f(){} for (f() of []) {}",
        "function f(){} for (f() of [1]) {}",
        "async function h(){ for await (f() of []) {} }",
        "function f(){} (a?.b)() = 1;",
        "function f(){} f().g = 1;",
    ] {
        parse_ok(source);
    }
    for source in [
        "function f(){} f() &&= 1;",
        "function f(){} f() ||= 1;",
        "function f(){} f() ??= 1;",
        "function f(){} f?.() = 1;",
        "function f(){} f?.()() = 1;",
        "function f(){} a?.b() = 1;",
        "function f(){} f()?.x = 1;",
        "function f(){} new f() = 1;",
        "function f(){} f`` = 1;",
        "function f(){} (0, f()) = 1;",
        "function f(){} [f()] = [1];",
        "function f(){} ({a:f()} = {a:1});",
        "function f(){} [...f()] = [[1]];",
        "function f(){} ({...f()} = {});",
        "function f(){} [f() = 1] = [1];",
    ] {
        parse_err(source);
    }
    for source in [
        "function f(){} f() = 1;",
        "function f(){} f() += 1;",
        "function f(){} f()++;",
        "function f(){} ++f();",
        "function f(){} for (f() in {}) {}",
        "function f(){} for (f() of []) {}",
        "function f(){} (f()) = 1;",
        "function f(){} (a?.b)() = 1;",
    ] {
        parse_module_err(source);
    }
}
