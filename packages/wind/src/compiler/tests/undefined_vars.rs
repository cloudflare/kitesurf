// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A `var` without an initializer starts as `undefined`, whatever its register held before.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

fn check(rows: &[(&str, &str)]) {
    for (source, expected) in rows {
        let actual = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, *expected, "{source}");
    }
}

#[test]
fn extra_arguments_do_not_reach_variables() {
    check(&[
        ("function f(e){var t;`d`;return t} f(1,7)", "undefined"),
        ("function f(e){var t;return t} f(1,7)", "undefined"),
        ("function f(e){return t;var t} f(0,7)", "undefined"),
        ("function f(e){if(e)var t=1;return t} f(0,7)", "undefined"),
        (
            "function f(e){for(;e;)var t=1;return t} f(0,7)",
            "undefined",
        ),
        (
            "function f(){var g=()=>t;var t;return g()} f(7,7,7)",
            "undefined",
        ),
        (
            "function f(){if(0){function t(){}}return t} f(7,7)",
            "undefined",
        ),
        (
            "[1].map(function(e){var t;`d`;return String(t)})[0]",
            "undefined",
        ),
        (
            "function* f(){var t;`d`;yield t} f(7,7).next().value",
            "undefined",
        ),
        (
            "class A{constructor(){var t;`d`;this.t=t}} new A(7,8).t",
            "undefined",
        ),
        (
            "function f(e){var t;`d`;return String(t)} [f.apply(null,[1,7]),f.call(null,1,7),f.bind(null,1,7)(),new Proxy(f,{})(1,7),Reflect.apply(f,null,[1,7])].join()",
            "undefined,undefined,undefined,undefined,undefined",
        ),
        (
            "var o={};((e)=>{e.B=void 0;var t;(function(e){e.D=`d`})(t||(e.B=t={}))})(o,{x:1});JSON.stringify(o)",
            r#"{"B":{"D":"d"}}"#,
        ),
    ]);
}

#[test]
fn default_parameters_leave_nothing_in_variables() {
    check(&[
        ("function f(e=1){var t;return t} f()", "undefined"),
        ("function f(e=1){var t;return t} f(1,7,8,9)", "undefined"),
        ("function f({a}={}){var t,u;return [t,u].join()} f()", ","),
        ("function f(e=1){var e;return e} f()", "1"),
        ("function f(e=1){var e;return e} f(2,3)", "2"),
    ]);
}

#[test]
fn arguments_and_rest_parameters_keep_the_extra_values() {
    check(&[
        (
            "function f(e){var t;`d`;return [t,arguments[1],arguments.length].join()} f(1,7)",
            ",7,2",
        ),
        (
            "function f(e,...r){var t;`d`;return [t,...r].join()} f(1,7,8)",
            ",7,8",
        ),
        (
            "function f(e=1,...r){var t;`d`;return [t,...r].join()} f(1,7,8)",
            ",7,8",
        ),
        (
            "function f(){`d`;var arguments;return typeof arguments+arguments.length} f(1,2)",
            "object2",
        ),
        (
            "function f(a=1){var arguments;return typeof arguments+arguments.length} f(1,2)",
            "object2",
        ),
        (
            "function f(){`d`;var g;function g(){};return typeof g} f(1,2)",
            "function",
        ),
        ("function f(e){var e;`d`;return e} f(4,7)", "4"),
    ]);
}

#[test]
fn variables_beyond_the_registers_start_undefined() {
    let names: Vec<String> = (0..300).map(|n| format!("v{n}")).collect();
    let list = names.join(",");
    let source = format!(
        "function f(e){{var {list};`d`;return [{list}].every(x=>x===undefined)}} f(...Array(250).fill(7))"
    );
    check(&[(source.as_str(), "true")]);
}

#[test]
fn variables_of_a_strict_eval_start_undefined() {
    let names: Vec<String> = (0..300).map(|n| format!("v{n}")).collect();
    let list = names.join(",");
    let many =
        format!("eval('\"use strict\"; var {list}; [{list}].every((x) => x === undefined)')");
    check(&[
        (
            "var hidden = 17, assigned = 42; \
             eval('\"use strict\"; var hidden\\u2028assigned = 5; typeof hidden') + assigned",
            "undefined5",
        ),
        (
            "(function (a, b, c) { return eval('\"use strict\"; var t; if (0) var u = 1; [t, u].map(String).join()') })(1, 2, 3)",
            "undefined,undefined",
        ),
        (
            "(function () { 'use strict'; return eval('var t; const read = () => String(t); var early = read(); t = 1; early + t') })()",
            "undefined1",
        ),
        (
            "(0, eval)('\"use strict\"; var t; for (var i = 0; i < 1; i++) var u; [t, u, i].map(String).join()')",
            "undefined,undefined,1",
        ),
        (
            "eval('\"use strict\"; var f; function f() {} typeof f')",
            "function",
        ),
        (many.as_str(), "true"),
    ]);
}

#[test]
fn variables_of_a_static_block_start_undefined() {
    check(&[(
        "var seen; class A { static { var t; if (0) { var u = 1 } function f() {} \
         seen = [t, u, typeof f].map(String).join() } } seen",
        "undefined,undefined,function",
    )]);
}
