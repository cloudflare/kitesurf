// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Source that needs more than 255 registers.

use alloc::{format, vec};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::eval_fresh;

fn run(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source:.200}: {error}"))
}

/// `count` times `open`, then `inner`, then `count` times `close`. `#` is the level.
fn nested(count: usize, open: &str, inner: &str, close: &str) -> String {
    let level = |text: &str, i: usize| text.replace('#', &i.to_string());
    let mut source: String = (0..count).map(|i| level(open, i)).collect();
    source.push_str(inner);
    source.extend((0..count).rev().map(|i| level(close, i)));
    source
}

fn vars(count: usize) -> String {
    let names: Vec<_> = (0..count).map(|i| format!("v{i}")).collect();
    names.join(",")
}

#[test]
fn assignments_nested_in_method_calls() {
    let calls = nested(60, "id(0, 0, 0, (v#=", "it", ").next().value)");
    let source = format!(
        "(function () {{ var n = 0, id = (a, b, c, d) => d, it = {{ next() {{ n++; return {{ value: it }}; }} }}, {}; \
         {calls}; return [n, v0 === it, v59 === it].join(); }})()",
        vars(60)
    );
    assert_eq!(run(&source), "60,true,true");
}

#[test]
fn values_before_a_deep_expression_survive_it() {
    let deep = nested(150, "add(#, 1, ", "g()", ")");
    let source = |head: &str, inner: &str| {
        format!(
            "{head} {{ var g = () => 7, add = (a, b, c) => a * b + c; \
             var o = {{ m(...list) {{ return list.join(); }} }}; \
             {inner} }}"
        )
    };
    let body = format!("return o.m('a', g(), {deep}, 'b', [g(), {deep}, 3].length);");
    let plain = format!("({})()", source("function ()", &body));
    assert_eq!(run(&plain), "a,7,11182,b,3");

    let body = format!(
        "return o.m('a', yield 1, {}, yield 3);",
        deep.replace("g()", "yield 2")
    );
    let generator = format!(
        "var it = ({})(); [it.next().value, it.next(5).value, it.next(7).value, \
         it.next(9).value].join('|')",
        source("function* ()", &body)
    );
    assert_eq!(run(&generator), "1|2|3|a,5,11182,9");
}

#[test]
fn a_throw_inside_a_deep_expression_reaches_the_catch() {
    let deep = nested(150, "id(id, ", "boom()", ", 1)");
    let source = format!(
        "(function () {{ var keep = 'k', id = (a, b) => b, boom = () => {{ throw 'x'; }}; \
         try {{ return {deep}; }} catch (e) {{ return keep + e; }} }})()"
    );
    assert_eq!(run(&source), "kx");
}

#[test]
fn optional_calls_and_closures_inside_a_deep_expression() {
    let deep = nested(
        150,
        "id(#, ",
        "none?.a.b(id(1, 2)) ?? [1].map(x => x + top)[0]",
        ")",
    );
    let source = format!(
        "(function () {{ var top = 40, none, id = (a, b) => b; return {deep} + ',' + top; }})()"
    );
    assert_eq!(run(&source), "41,40");
}

#[test]
fn deep_expressions_compile_in_eval_and_new_function() {
    let deep = nested(150, "id(#, ", "1", ")");
    assert_eq!(
        run(&format!("var id = (a, b) => b; (0, eval)('{deep}')")),
        "1"
    );
    let direct = format!("(function (id) {{ return eval('{deep}'); }})((a, b) => b)");
    assert_eq!(run(&direct), "1");
    let function = format!("new Function('id', 'return {deep}')((a, b) => b)");
    assert_eq!(run(&function), "1");
}

#[test]
fn long_argument_lists_stay_small_while_spilling() {
    let args = vec!["id(0, 1)"; 250].join(", ");
    let deep = nested(150, "id(#, ", "count(ARGS)", ")").replace("ARGS", &args);
    let source = format!(
        "(function () {{ var id = (a, b) => b; \
         function count() {{ return arguments.length; }} return {deep}; }})()"
    );
    assert_eq!(run(&source), "250");
}
