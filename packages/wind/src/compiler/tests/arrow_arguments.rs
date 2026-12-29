// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

const PROBE: &str =
    "function probe(run) { try { return String(run()); } catch (error) { return error.name; } }";

fn eval(source: &str) -> String {
    crate::eval_fresh(&format!("{PROBE}\n{source}"))
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn arrow_eval_arguments_reads_the_enclosing_function_object() {
    let source = r#"
        function f() {
            var direct = (() => eval("arguments"))();
            var nested = (() => () => eval("arguments[1]"))()();
            return [direct === arguments, direct[0], nested].join(":");
        }
        function make() { return () => eval("arguments"); }
        function body() { return (() => { eval(""); return arguments[0]; })(); }
        function deep() { return () => eval("eval('arguments[0]')"); }
        function made() { return () => eval("() => eval('arguments[0]')"); }
        function strict() { "use strict"; return () => () => eval("arguments[0]"); }
        class C { m() { return () => eval("arguments[0]"); } }
        [
            probe(() => f(4, 5)),
            probe(() => make(1, 2)(3).length),
            probe(() => make(1, 2)(3)[0]),
            probe(() => body(6)),
            probe(() => deep(8)()),
            probe(() => strict("s")()()),
            probe(() => new C().m(7)()),
            probe(() => made(9)()()),
        ].join()
    "#;
    assert_eq!(eval(source), "true:4:5,2,1,6,8,s,7,9");
}

#[test]
fn arrow_eval_arguments_in_parameter_defaults() {
    let source = r#"
        function f() {
            var viaDefault = ((a = eval("arguments")) => a)();
            var later = ((a = () => eval("arguments[0]")) => a())();
            return [viaDefault === arguments, later].join(":");
        }
        function h(x = () => eval("arguments.length")) { return x(); }
        [probe(() => f(1, 2)), probe(() => h(undefined, 2, 3))].join()
    "#;
    assert_eq!(eval(source), "true:1,3");
}

#[test]
fn arrow_eval_arguments_shares_the_outer_binding() {
    let source = r#"
        function f() {
            var read = () => eval("arguments");
            var write = (v) => eval("arguments = v");
            var before = read();
            write("replaced");
            var seen = arguments;
            arguments = "outer";
            return [before.length, seen, read()].join(":");
        }
        function make() { return [() => eval("arguments"), (v) => eval("arguments = v")]; }
        var pair = make(1);
        [probe(() => f(1, 2)), probe(() => (pair[1]("closed"), pair[0]()))].join()
    "#;
    assert_eq!(eval(source), "2:replaced:outer,closed");
}

#[test]
fn arrow_eval_arguments_respects_explicit_shadowing() {
    let source = r#"
        function a(arguments) { return () => eval("arguments"); }
        function b() { let arguments = "let"; return () => eval("arguments"); }
        function c() { var arguments = "var"; return () => eval("arguments"); }
        var d = (arguments) => () => eval("arguments");
        function e() { return (() => { let arguments = "inner"; return eval("arguments"); })(); }
        [
            probe(() => a("param")()),
            probe(() => b()()),
            probe(() => c()()),
            probe(() => d("arrow")()),
            probe(e),
        ].join()
    "#;
    assert_eq!(eval(source), "param,let,var,arrow,inner");
}

#[test]
fn arrow_eval_arguments_at_script_scope_reads_the_global_lazily() {
    let source = r#"
        var missing = probe(() => (() => eval("arguments"))());
        var hits = 0;
        Object.defineProperty(globalThis, "arguments", {
            get() { hits++; return "global"; },
            configurable: true,
        });
        var unrelated = (() => eval("1 + 1"))();
        var after = hits;
        var read = (() => eval("arguments"))();
        [missing, unrelated, after, read, hits].join()
    "#;
    assert_eq!(eval(source), "ReferenceError,2,0,global,1");
}

#[test]
fn arrow_eval_arguments_declarations_stay_in_the_arrow() {
    let source = r#"
        function f() {
            var g = () => { eval("var arguments = 'local'"); return eval("arguments"); };
            var h = () => { eval("{ function arguments() {} }"); return typeof eval("arguments"); };
            return [g(), h(), typeof arguments, arguments[0]].join(":");
        }
        function outer() {
            var k = (p = eval("var arguments = 'param'")) => eval("arguments");
            return [k(), arguments[0]].join(":");
        }
        var top = (p = eval("var arguments = 'param'"), q = () => arguments) =>
            [arguments, q()].join(":");
        [
            probe(() => f("outer")),
            probe(() => outer("o")),
            probe(top),
            Object.prototype.hasOwnProperty.call(globalThis, "arguments"),
        ].join()
    "#;
    assert_eq!(
        eval(source),
        "local:function:object:outer,param:o,param:param,false"
    );
}

#[test]
fn arrow_eval_arguments_declared_var_is_read_by_ordinary_code() {
    let source = r#"
        function make() {
            return () => {
                eval("var arguments = 'declared'");
                var plain = arguments;
                return [plain, eval("arguments"), plain === eval("arguments")].join(":");
            };
        }
        function control() {
            var read = () => { eval(""); return arguments; };
            var declare = () => { eval("var arguments = 'inner'"); return arguments; };
            var before = read();
            var inner = declare();
            return [before === arguments, inner, read() === arguments, arguments[0]].join(":");
        }
        function writes() {
            var write = () => {
                eval("var arguments = 1");
                arguments = 2;
                return eval("arguments");
            };
            return [write(), arguments[0]].join(":");
        }
        function params() {
            var read = (p = eval("var arguments = 'param'")) => arguments;
            return [read(), arguments[0]].join(":");
        }
        [
            probe(() => make("outer")()),
            probe(() => control("outer")),
            probe(() => writes("w")),
            probe(() => params("p")),
        ].join()
    "#;
    assert_eq!(
        eval(source),
        "declared:declared:true,true:inner:true:outer,2:w,param:p"
    );
}

#[test]
fn arrow_eval_arguments_declared_var_stays_in_its_call() {
    let source = r#"
        function make() {
            var arrow = (declare) => {
                if (declare) eval("var arguments = 'declared'");
                else eval("");
                var later = () => arguments;
                return typeof later() === "string" ? later() : later()[0];
            };
            return [arrow, () => arguments[0]];
        }
        var pair = make("outer");
        [pair[0](true), pair[0](false), pair[0](true), pair[1]()].join()
    "#;
    assert_eq!(eval(source), "declared,outer,declared,outer");
}
