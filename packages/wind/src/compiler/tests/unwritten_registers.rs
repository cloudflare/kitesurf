// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A frame starts with what earlier calls left in its registers, and tests fill those with a
//! number that nobody expects. Shorter code must not let any of it reach a variable.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Runs each function body with private variables and next to an inner function, by both
/// compilers, and with every function compiled at once or in its first call.
fn check(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for (body, expected) in cases {
        for variant in 0..8 {
            let chosen = |bit: u32, text: &'static str| if variant & bit != 0 { text } else { "" };
            let (compiler, shared) = (chosen(1, "[...[]]; "), chosen(2, "const no = () => 0; "));
            let source = format!("{compiler}(function () {{ {shared}{body} }})()");
            let mut engine = crate::Engine::new().expect("engine");
            if variant & 4 != 0 {
                engine.realm_mut().vm.enable_lazy_compilation_forced();
            }
            let got = engine.eval_script(&source);
            let got = got.unwrap_or_else(|error| error.to_string());
            if got != *expected {
                failures.push(format!(
                    "{variant}: {source}: got {got:?}, not {expected:?}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn names(prefix: &str, count: usize) -> String {
    let names: Vec<String> = (0..count).map(|n| format!("{prefix}{n}")).collect();
    names.join(",")
}

#[test]
fn variables_start_as_undefined_in_every_kind_of_slot() {
    let (vars, lets, params) = (names("v", 300), names("l", 200), names("p", 150));
    let objects: Vec<String> = (0..200).map(|n| format!("v{n} = {{ n: {n} }}")).collect();
    let objects = objects.join(",");
    check(&[
        (
            &format!("var {vars}; return [v0,v63,v64,v159,v160,v255,v256,v299].join()"),
            ",,,,,,,",
        ),
        (
            &format!(
                "var {vars}; for (var i = 0; i < 3; i++) {{ v299 = (v299 | 0) + 1; v298 += '' }}
                 return [v299,v298,v0,v159,v160].join()"
            ),
            "3,undefined,,,",
        ),
        (
            &format!(
                "let s = ''; for (let i = 0; i < 2; i++) {{ let {lets};
                 s += [l0,l63,l64,l159,l199].join(); l0 = l64 = l159 = l199 = i }} return s"
            ),
            ",,,,,,,,",
        ),
        (
            &format!(
                "function f({params}) {{ var {vars}; return [p0,p1,p149,v0,v9,v299].join() }}
                 return f(1) + f(1, 2)"
            ),
            "1,,,,,1,2,,,,",
        ),
        (
            &format!(
                "var {objects}; for (let i = 0; i < 9; i++) ({{ i }});
                 return v63.n + v64.n + v159.n + v199.n"
            ),
            "485",
        ),
    ]);
}

#[test]
fn a_conversion_stays_where_a_variable_may_have_no_value_yet() {
    check(&[
        (
            "var s = 0; for (var i = 0; i < 3; i++) { s = s + (x | 0) | 0; var x = 5 } return s",
            "10",
        ),
        (
            "if (typeof Math === 'x') var q = 1; return (q | 0) + typeof q",
            "0undefined",
        ),
        (
            "var r = []; for (var i = 0; i < 3; i++) { if (i === 1) var y = i + 1 | 0;
             r.push(y | 0, typeof y) } return r.join()",
            "0,undefined,2,number,2,number",
        ),
        (
            "try { null.x; var z = 1 } catch (e) { } return (z | 0) + typeof z",
            "0undefined",
        ),
        (
            "switch (arguments.length) { case 1: var k = 1; case 0: return (k | 0) + typeof k }",
            "0undefined",
        ),
        (
            "var a = [7, 8], i; i = i | 0; return a[i] + a[i + 1] + typeof i",
            "15number",
        ),
        (
            "var o = {}, n; o[n + 1] = 1; return Object.keys(o) + typeof n",
            "NaNundefined",
        ),
        (
            "var o = {}, n; o[n++] = 1; return Object.keys(o) + String(n)",
            "NaNNaN",
        ),
        (
            "var a = [0], x; try { x = a[0] = null.y } catch (e) { } return typeof x + a",
            "undefined0",
        ),
    ]);
}

#[test]
fn a_loop_body_may_run_before_the_code_that_sets_its_variables() {
    check(&[
        (
            "var r = []; do { r.push(typeof t); if (r.length > 2) break }
             while ((t = r.length) < 5); var t; return r.join() + t",
            "undefined,number,number2",
        ),
        (
            "var n = 0, r = ''; while (true) { if (n++ > 1) break; var late; r += late;
             if (n === 1) late = 'x' } return r + n",
            "undefinedx3",
        ),
        (
            "var r = []; for (let i = 0, j; i < 3; i = i + 1 | 0) { r.push(j); j = i }
             return r.join()",
            ",0,1",
        ),
        (
            "var r = []; for (var i = 0; i < 4; i = i + 1 | 0) {
             if (i % 2) { let q = i; r.push(q) } else { let q; r.push(q); q = 9 } }
             return r.join()",
            ",1,,3",
        ),
        (
            "var r = []; for (var i = 0; i < 3; i++) switch (i) {
             case 0: let v = 4; r.push(v); break;
             case 1: try { r.push(v) } catch (e) { r.push(e.name) } break;
             default: r.push('end') } return r.join()",
            "4,ReferenceError,end",
        ),
        (
            "var r = [], i = 0; while (i < 3) { if (i++ === 1) continue; r.push(typeof w); var w = i }
             return r.join() + w",
            "undefined,number3",
        ),
    ]);
}

#[test]
fn constructors_with_many_variables_keep_their_arguments_for_their_fields() {
    let (vars, more) = (names("v", 200), names("w", 200));
    let base = format!(
        "class A {{ f = 7; g = [this.f]; constructor(...a) {{ var {vars};
         this.s = [a.length, a[8], v0, v63, v64, v159, v199].join() }} }}"
    );
    check(&[
        (
            &format!(
                "{base} const o = new A(1, 2, 3, 4, 5, 6, 7, 8, 9); return o.f + o.g[0] + o.s"
            ),
            "149,9,,,,,",
        ),
        (
            &format!(
                "{base} class B extends A {{ h = 1; constructor(p, q) {{ var {more};
                 super(p, q, 3, 4, 5, 6, 7, 8, 'last'); w199 = w199 + 1 | 0;
                 this.t = [this.h, q, w0, w63, w64, w159, w199].join() }} }}
                 const b = new B('x'); return b.s + ';' + b.t"
            ),
            "9,last,,,,,;1,,,,,,0",
        ),
    ]);
}

/// Whether a variable is private depends on the source, not on the functions compiled so far.
#[test]
fn a_function_that_is_not_compiled_yet_can_change_a_variable() {
    check(&[
        (
            "let i = 0; const a = [0, 0, 0, 0], bump = function () { i += 2; return 9 };
             a[i + 1] = bump(); a[i++] = bump(); return a.join() + i",
            "0,9,9,05",
        ),
        (
            "let n = 1; const set = () => { n = '7' }; const before = n | 0; set();
             return before + typeof (n | 0) + (n | 0) + typeof n",
            "1number7string",
        ),
        (
            "let n = 1, m = 2; class C { set() { n = 5 } } const c = new C();
             return n + (c.set(), m) + n",
            "8",
        ),
        (
            "let a = [1, 2], i = 0; const swap = () => { a = [8, 9]; return 1 };
             return a[i + 1] + swap() + a[i + 1]",
            "12",
        ),
        (
            "let t = 3, s = ''; while (t > 0) { const step = () => { t = t - 1 }; step(); s += t }
             return s",
            "210",
        ),
        (
            "let x = 1; const f = () => () => { x = 'deep' }; f()(); return typeof (x | 0) + x",
            "numberdeep",
        ),
        (
            "const f = function (h, p, n) { p = p | 0; let s = 0;
             do { s = s + (h[p >> 2] | 0) | 0; p = p + 4 | 0; n = n - 1 | 0 } while ((n | 0) != 0);
             return s }; return f([1, 2, 3], 0, 3) + f([4, 5], '0', 2)",
            "15",
        ),
    ]);
}
