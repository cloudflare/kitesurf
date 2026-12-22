// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Code that the single pass has to leave to the full compiler.

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn a_declaration_after_the_use_of_its_name_is_the_one_used() {
    let cases = [
        (
            "var x = 'o'; function f() { const g = function () { return x; }; const r = g(); var x = 1; return [r, g()].join(); } f()",
            ",1",
        ),
        (
            "let q = 'o'; let r; try { { const g = function () { return q; }; r = g(); let q = 'i'; } } catch (e) { r = e.name; } r",
            "ReferenceError",
        ),
        (
            "let q = 'o'; let r = 'none'; const t = (f) => f(); { const g = () => q; let q = 'i'; r = g(); } r",
            "i",
        ),
        (
            "function a(x) { return function () { const g = () => x; var x = 2; return g(); }; } a(1)()",
            "2",
        ),
        (
            "let q = 'o'; let r; { r = q; } { let q = 'i'; r += q; } r",
            "oi",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn invalid_expressions_are_errors() {
    for source in [
        "0 && 0 ?? 1",
        "0 || 0 ?? 1",
        "0 ?? 0 && 1",
        "0 ?? 0 || 1",
        "0 ?? 1 == 1 || 1",
        "var a; a = 0 && 0 ?? 1",
        "0 || 0 && 0 ?? 1",
        "({0})",
        "({this})",
        "({false})",
        "({'a'})",
    ] {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, crate::error::ErrorKind::SyntaxError, "{source}");
    }
    let valid =
        "[(0 && 0) ?? 1, 0 ?? (0 || 1), null ?? 1 == 1, null ?? null ?? 3, 0 || 2 && 3].join()";
    assert_eq!(eval(valid), "0,0,true,3,3");
}

#[test]
fn a_class_keeps_its_name_and_its_prototype() {
    let source = "class C { m() { return C; } } const own = C; C = null; \
        const d = Object.getOwnPropertyDescriptor(own, 'prototype'); \
        [own.prototype.m() === own, d.writable, d.enumerable, d.configurable].join()";
    assert_eq!(eval(source), "true,false,false,false");
}

#[test]
fn class_methods_are_non_enumerable() {
    let source = r#"(() => {
      class A { m() {} static s() {} }
      const m = Object.getOwnPropertyDescriptor(A.prototype, "m");
      const s = Object.getOwnPropertyDescriptor(A, "s");
      const o = Object.getOwnPropertyDescriptor({ m() {} }, "m");
      return [m.enumerable, m.writable, m.configurable, s.enumerable, s.writable, s.configurable, o.enumerable].join();
    })()"#;
    assert_eq!(eval(source), "false,true,true,false,true,true,true");
    let field = r#"(() => {
      class A { static x = 1 }
      const d = Object.getOwnPropertyDescriptor(A, "x");
      return [d.enumerable, d.writable, d.configurable].join();
    })()"#;
    assert_eq!(eval(field), "true,true,true");
}

#[test]
fn computed_method_calls_pass_the_receiver() {
    assert_eq!(
        eval(
            r#"const sym = Symbol(); const o = { x: 7, [sym]() { return this.x; } }; o[sym]() === 7"#
        ),
        "true"
    );
    assert_eq!(eval(r#"(/a/)[Symbol.match]("ba")[0] === "a""#), "true");
    let source = r#"(() => {
      const o = { x: 9, m() { return this.x; } };
      const key = "m";
      const p = { x: 4, [Symbol.toPrimitive]() { return this.x; } };
      return [o[key](), o["m"](), p[Symbol.toPrimitive]()].join();
    })()"#;
    assert_eq!(eval(source), "9,9,4");
}
