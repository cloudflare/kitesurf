// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Each row holds a script and the message that d8 15.9 gives for it.

use alloc::format;
use alloc::string::String;

use crate::{DefaultHost, Engine};

const ROWS: &[(&str, &str)] = &[
    ("var a={};a.b()", "a.b is not a function"),
    ("var a={};a[1]()", "a[1] is not a function"),
    ("var a={},k='z';a[k]()", "a[k] is not a function"),
    ("var a={};a['x-y']()", "a.x-y is not a function"),
    ("var f=()=>1;f()()", "f(...) is not a function"),
    ("var f=()=>({});f(1,2).x()", "f(...).x is not a function"),
    (
        "(function(){})()()",
        "(intermediate value)(...) is not a function",
    ),
    ("(()=>1)()()", "(intermediate value)(...) is not a function"),
    ("({}).x()", "{}.x is not a function"),
    ("({}.x)()", "{}.x is not a function"),
    ("[1,2]()", "[1,2] is not a function"),
    ("[1,{}].x()", "[1,{}].x is not a function"),
    ("'abc'.foo()", r#""abc".foo is not a function"#),
    ("'abc'()", r#""abc" is not a function"#),
    ("(5)()", "5 is not a function"),
    ("(-5)()", "-5 is not a function"),
    ("null()", "null is not a function"),
    ("undefined()", "undefined is not a function"),
    ("true()", "true is not a function"),
    ("(a=>a)(1)()", "(intermediate value)(...) is not a function"),
    ("var a={};(a.b||a.c)()", "(a.b || a.c) is not a function"),
    ("var a={};(0,a.b)()", "(0 , a.b) is not a function"),
    (
        "var a={};(a.x?1:2)()",
        "(intermediate value)(intermediate value)(intermediate value) is not a function",
    ),
    (
        "new (class{})()()",
        "(intermediate value) is not a function",
    ),
    (
        "new Date().foo()",
        "(intermediate value).foo is not a function",
    ),
    (
        "new Date(1).foo()",
        "(intermediate value).foo is not a function",
    ),
    ("new 5", "5 is not a constructor"),
    ("new (()=>1)", "(intermediate value) is not a constructor"),
    ("new ({}).x", "{}.x is not a constructor"),
    ("var a={b:{}};new a.b.c(1,2)", "a.b.c is not a constructor"),
    ("var a={};new a[0]", "a[0] is not a constructor"),
    ("var a={};a?.b()", "a?.b is not a function"),
    ("var a={};a?.[0]()", "a?.[0] is not a function"),
    ("var a={x:1};a.x?.()", "a.x is not a function"),
    ("var a={x:1};a?.x?.()", "a?.x is not a function"),
    ("`q${1}`.z()", "1.z is not a function"),
    ("/x/()", "/x/ is not a function"),
    ("/x/.foo()", "/x/.foo is not a function"),
    ("var a={};a.f`x`", "a.f is not a function"),
    ("var g=1;g`x`", "g is not a function"),
    ("(typeof 1)()", "(typeof 1) is not a function"),
    ("(void 0)()", "(void 0) is not a function"),
    ("(1,2)()", "(1 , 2) is not a function"),
    ("this.zork()", "this.zork is not a function"),
    ("globalThis.zork()", "globalThis.zork is not a function"),
    (
        "class A{m(){super.zz()}};new A().m()",
        "(intermediate value).zz is not a function",
    ),
    (
        "class A{#p=1;m(){this.#p()}};new A().m()",
        "this[#p] is not a function",
    ),
    ("var a={};(a.b=5)()", "a.b is not a function"),
    ("var x=1;(x++)()", "(x++) is not a function"),
    ("var x=1;(++x)()", "(++x) is not a function"),
    ("var a=[[]];a[0][1]()", "a[0][1] is not a function"),
    (
        "var a=[];a[a.length-1]()",
        "a[(a.length - 1)] is not a function",
    ),
    ("var a={};a.b(...[1])", "a.b is not a function"),
    ("var g=2;g(...[1])", "g is not a function"),
    ("new (1)(...[1])", "1 is not a constructor"),
    ("var g={};new g(...[1])", "g is not a constructor"),
    ("var g=1;g(1,2,3)", "g is not a function"),
    ("var {x}={};x()", "x is not a function"),
    ("let y=null;y()", "y is not a function"),
    ("var o={get p(){return 1}};o.p()", "o.p is not a function"),
    ("new Math.max", "Math.max is not a constructor"),
    ("new Math", "Math is not a constructor"),
    ("Math()", "Math is not a function"),
    ("var p=new Proxy({},{});p()", "p is not a function"),
    ("Symbol()()", "Symbol(...) is not a function"),
    ("1n()", "(intermediate value) is not a function"),
    ("new Symbol", "Symbol is not a constructor"),
    ("new BigInt(1)", "BigInt is not a constructor"),
    (
        "new (async()=>{})",
        "(intermediate value) is not a constructor",
    ),
    (
        "new (function*(){})",
        "(intermediate value) is not a constructor",
    ),
    ("class B{static m(){}};new B.m", "B.m is not a constructor"),
    ("var o={m(){}};new o.m", "o.m is not a constructor"),
];

fn message(source: &str) -> String {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let error = vm.eval_source(source, &mut DefaultHost).expect_err(source);
    let value = crate::vm::caught_value(vm, &error);
    let atom = vm.atoms.intern("message");
    let text = crate::vm::get_property(vm, &mut DefaultHost, value, atom).expect("message");
    crate::builtins::to_text(vm, &mut DefaultHost, text).expect("text")
}

#[test]
fn the_callee_is_named_as_in_v8() {
    for &(source, expected) in ROWS {
        assert_eq!(message(source), expected, "{source}");
        let in_function = format!("(function () {{ {source} }})()");
        assert_eq!(message(&in_function), expected, "{in_function}");
    }
}

#[test]
fn a_long_callee_is_not_parsed() {
    let source = format!("({}1)()", "1,".repeat(1000));
    assert_eq!(message(&source), "(intermediate value) is not a function");
}
