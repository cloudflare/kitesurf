// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arguments past the last parameter must reach `arguments` and rest parameters, and nothing
//! else. They arrive in the registers that hold the variables of the called function.

use super::eval_both;

fn check(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(eval_both(source), *expected, "{source}");
    }
}

#[test]
fn variables_start_undefined_when_a_call_passes_extra_arguments() {
    check(&[
        (
            "(function (x) { var u; return String(u) })(1, 'extra')",
            "undefined",
        ),
        (
            "[5].map(function (x) { var u; return u }).join('|') + '.'",
            ".",
        ),
        (
            "(function () { var a, b, c; return [a, b, c].join() })(1, 2, 3)",
            ",,",
        ),
        ("(x => { var u; return String(u) })(1, 2)", "undefined"),
        (
            "({ m(x) { var u; return String(u) } }).m(1, 2)",
            "undefined",
        ),
        (
            "(function (x) { var u; return String(u) }).apply(null, [1, 2])",
            "undefined",
        ),
        (
            "(function (x) { var u; return String(u) }).call(null, 1, 2)",
            "undefined",
        ),
        (
            "(function (x) { var u; return String(u) }).bind(null, 1, 2)()",
            "undefined",
        ),
        (
            "(function (x) { var u; return String(u) })(...[1, 2, 3])",
            "undefined",
        ),
        (
            "function C(x) { var u; this.u = String(u) } new C(1, 2).u",
            "undefined",
        ),
        (
            "Reflect.construct(function C(x) { var u; this.u = String(u) }, [1, 2]).u",
            "undefined",
        ),
        (
            "class C { constructor(x) { var u; this.u = String(u) } } new C(1, 2).u",
            "undefined",
        ),
        (
            "(function* (x) { var u; yield String(u) })(1, 2).next().value",
            "undefined",
        ),
        (
            "(function* (x = 0) { var u; yield String(u) })(1, 2).next().value",
            "undefined",
        ),
        (
            "var out; (async function (x) { var u; out = String(u) })(1, 2); out",
            "undefined",
        ),
        (
            "(function (x) { if (x > 1) { var u = 1 } return String(u) })(1, 2)",
            "undefined",
        ),
        (
            "(function (x) { { function u() {} } return typeof u })(1, 2)",
            "function",
        ),
        (
            "(function (x) { var t = typeof u; { function u() {} } return t })(1, 2)",
            "undefined",
        ),
    ]);
}

#[test]
fn arguments_and_rest_still_see_every_argument() {
    check(&[
        (
            "(function (x) { var u; return [u, ...arguments].join() })(1, 2, 3)",
            ",1,2,3",
        ),
        (
            "(function (x) { 'use strict'; var u; return [u, ...arguments].join() })(1, 2)",
            ",1,2",
        ),
        (
            "(function (x, ...r) { var u; return [u, ...r].join() })(1, 2, 3)",
            ",2,3",
        ),
        (
            "(function (x, ...r) { let f = () => k, k = 5; return [f(), ...r].join() })(1, 2, 3)",
            "5,2,3",
        ),
        (
            "(function (x, ...r) { var u; return [u, r.length, arguments.length].join() })(1, 2, 3)",
            ",2,3",
        ),
        (
            "(function (x = 9, ...r) { var u; return [u, x, ...r].join() })(1, 2, 3)",
            ",1,2,3",
        ),
        (
            "(function (a = [1, 2].map(v => v * 2)) { var u, v; return [u, v, a].join() })()",
            ",,2,4",
        ),
        (
            "(function (x) { var u; return [u, eval('arguments.length')].join() })(1, 2, 3)",
            ",3",
        ),
        (
            "(function* (x, ...r) { var u; yield [u, ...r].join() })(1, 2, 3).next().value",
            ",2,3",
        ),
        (
            "(function* () { var u; yield [u, ...arguments].join() })(1, 2).next().value",
            ",1,2",
        ),
        (
            "(function (x) { var u; const f = () => arguments[2]; return [u, f()].join() })(1, 2, 3)",
            ",3",
        ),
        (
            "(function () { var u, k = typeof arguments; { function arguments() {} } \
            return [u, k].join() })(1, 2, 3)",
            ",object",
        ),
    ]);
}

#[test]
fn implicit_constructors_pass_on_every_argument() {
    check(&[
        (
            "class A { constructor(...a) { this.a = a.join() } } class B extends A {} new B(1, 2, 3).a",
            "1,2,3",
        ),
        (
            "class A { constructor(...a) { this.a = a.join() } } class B extends A { f = 7 } \
            const b = new B(1, 2, 3); b.a + b.f",
            "1,2,37",
        ),
        (
            "class L extends Array { f = 1 } new L(1, 2, 3).join()",
            "1,2,3",
        ),
    ]);
}

#[test]
fn a_variable_keeps_nothing_from_an_earlier_call() {
    let source = "function f(x) { var u; if (x) u = x; return String(u) } \
        const seen = []; for (let i = 0; i < 3; i++) { seen.push(f(i, 'extra')); seen.push(f(0)) } \
        seen.join()";
    assert_eq!(
        eval_both(source),
        "undefined,undefined,1,undefined,2,undefined"
    );
}

#[test]
fn a_captured_variable_starts_undefined() {
    check(&[
        (
            "(function (x) { const f = () => String(u); const before = f(); var u = 5; \
            return [before, f()].join() })(1, 'extra')",
            "undefined,5",
        ),
        (
            "function g(x) { const f = () => String(u); if (x) var u = x; return f() } \
            [g(3, 'a'), g(0, 'b'), g(0)].join()",
            "3,undefined,undefined",
        ),
    ]);
}
