// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval variable bindings survive across calls, suspensions, and frames.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const PRELUDE: &str = r#"
    function check(label, expected, run) {
        var bad = [];
        for (var i = 0; i < 40; i++) {
            var got;
            try { got = String(run(i)); } catch (error) { got = error.name + " " + error.message; }
            if (got !== String(expected(i))) bad.push(i + "=" + got);
        }
        return bad.length ? label + ":" + bad.length + ":" + bad.slice(0, 2).join(";") : label;
    }
    function f(n) { eval("var x = " + n); return x; }
"#;

fn eval(source: &str) -> String {
    crate::eval_fresh(&format!("{PRELUDE}\n{source}"))
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn eval_slots_survive_repeated_calls() {
    let source = r#"
        var g = (n) => { eval("var x = " + n); return x; };
        function outer() {
            return [(n) => { eval("var arguments = " + n); return arguments; }, () => arguments[0]];
        }
        var pair = outer("o");
        [
            check("function", (i) => i, f),
            check("arrow", (i) => i, g),
            check("arguments", (i) => i, pair[0]),
            pair[1](),
        ].join()
    "#;
    assert_eq!(eval(source), "function,arrow,arguments,o");
}

#[test]
fn eval_slots_survive_generator_suspension() {
    let source = r#"
        function* body(n) { eval("var x = " + n); yield 0; f(-1); yield x; x += 1; yield x; }
        function* params(n, read = (eval("var x = n"), () => x)) { yield 0; f(-1); yield read(); }
        function start(make) {
            var all = [];
            for (var i = 0; i < 40; i++) {
                var it = make(i);
                it.next();
                f(100 + i);
                all.push(it);
            }
            return all;
        }
        var bodies = start(body), defaults = start(params);
        [
            check("body", (i) => i, (i) => bodies[i].next().value),
            check("update", (i) => i + 1, (i) => bodies[i].next().value),
            check("params", (i) => i, (i) => defaults[i].next().value),
        ].join()
    "#;
    assert_eq!(eval(source), "body,update,params");
}

#[test]
fn eval_slots_survive_await() {
    let source = r#"
        async function one(n) { eval("var x = " + n); await 0; f(-1); await 0; return x; }
        async function* many(n) { eval("var x = " + n); yield 0; f(-1); yield x; }
        var out = { plain: [], generated: [] };
        out.toString = () => out.plain + "|" + out.generated;
        for (var i = 0; i < 20; i++) {
            one(i).then((value) => out.plain.push(value));
            let it = many(i);
            it.next().then(() => it.next()).then((step) => out.generated.push(step.value));
        }
        out
    "#;
    let expected: Vec<String> = (0..20).map(|index| index.to_string()).collect();
    let expected = expected.join(",");
    assert_eq!(eval(source), format!("{expected}|{expected}"));
}

#[test]
fn eval_slots_stay_per_frame_across_calls() {
    let source = r#"
        function r(depth) {
            eval("var x = " + depth);
            var inner = depth > 0 ? "," + r(depth - 1) : "";
            return x + inner;
        }
        function C(n) { eval("var x = " + n); this.x = f(-1); this.own = x; }
        function method(n) {
            eval("var x = " + n);
            return [new C(-2).own, [1].map(f)[0], x].join(":");
        }
        [
            check("recursion", () => "3,2,1,0", () => r(3)),
            check("construct", (i) => i, (i) => new C(i).own),
            check("mixed", (i) => "-2:1:" + i, method),
        ].join()
    "#;
    assert_eq!(eval(source), "recursion,construct,mixed");
}

#[test]
fn eval_slots_hold_several_names_per_call() {
    let source = r#"
        function many(n) {
            eval("var a = " + n);
            eval("var b = a + 1");
            eval("var c = b + 1");
            return [a, b, c].join(":");
        }
        function fifteen(n) {
            for (var k = 0; k < 15; k++) eval("var v" + k + " = n + k");
            return v0 + v14;
        }
        function over(n) {
            for (var k = 0; k < 20; k++) eval("var w" + k + " = n + k");
            return [w0, w14, typeof w15].join(":");
        }
        [
            check("names", (i) => i + ":" + (i + 1) + ":" + (i + 2), many),
            check("fifteen", (i) => 2 * i + 14, fifteen),
            check("over", (i) => i + ":" + (i + 14) + ":number", over),
        ].join()
    "#;
    assert_eq!(eval(source), "names,fifteen,over");
}

#[test]
fn eval_slots_leave_with_scratch_registers_alone() {
    let source = r#"
        function inside(n) {
            var seen;
            eval("var z = " + n);
            with ({ y: 1 }) { seen = y; }
            return seen + z;
        }
        function closure(n) {
            var g;
            with ({ y: 1 }) { g = () => { eval("var z = " + n); y += 1; return y + eval("z"); }; }
            return g();
        }
        [check("inside", (i) => i + 1, inside), check("closure", (i) => i + 2, closure)].join()
    "#;
    assert_eq!(eval(source), "inside,closure");
}
