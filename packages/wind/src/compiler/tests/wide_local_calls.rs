// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests for calls made from frames with wide locals above slot 256.

use alloc::format;
use alloc::string::String;

fn locals(prefix: &str, count: usize) -> String {
    let mut source = String::new();
    for index in 0..count {
        source.push_str(&format!("let {prefix}{index} = {index};"));
    }
    source
}

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("wide-local call case: {error}"))
}

#[test]
fn wide_local_captured_by_arrow_survives_nested_call_and_construct() {
    let mut source = String::from("(() => {");
    source.push_str(&locals("v", 368));
    source.push_str("let I; const getI = () => I; function work(n) {");
    source.push_str(&locals("a", 150));
    source.push_str(
        "return a149 + n; } const w = work(7); \
         I = class { constructor(x) { this.x = x; } }; \
         const inst = new (getI())(42); \
         return [inst.x, w, v367].join('|'); })()",
    );
    assert_eq!(eval(&source), "42|156|367");
}

#[test]
fn wide_local_and_upvalue_survive_nested_call_clobber() {
    let mut source = String::from("(() => {");
    source.push_str(&locals("v", 300));
    source.push_str("let x = 1; let w = 7; const f = () => x; function other(n) {");
    source.push_str(&locals("a", 150));
    source.push_str(
        "return a149 + n; } const r = other(5); x = 2; \
         return [f(), x, w, v299, r, other(1)].join('|'); })()",
    );
    assert_eq!(eval(&source), "2|2|7|299|154|150");
}

#[test]
fn wide_local_caller_supports_call_construct_method_and_spread() {
    let mut source = String::from("(() => {");
    source.push_str(&locals("v", 300));
    source.push_str(
        "let base = 10; \
         function add(a, b) { return a + b + base; } \
         class C { constructor(x) { this.x = x; } get v() { return this.x + base; } } \
         const obj = { m(a) { return a * 2 + base; } }; \
         const a = add(1, 2); \
         const c = new C(5); \
         const before = c.v; \
         const m = obj.m(6); \
         const s = add(...[3, 4]); \
         const c2 = new C(...[7]); \
         base = 20; \
         return [a, c.x, before, m, s, c2.x, add(1, 2), c.v, v299, base].join('|'); })()",
    );
    assert_eq!(eval(&source), "13|5|15|22|17|7|23|25|299|20");
}

#[test]
fn wide_local_caller_keeps_locals_across_callee_throw() {
    let mut source = String::from("(() => {");
    source.push_str(&locals("v", 300));
    source.push_str(
        "let caught = 0; let wide = 7; \
         function boom() { throw 9; } \
         try { boom(); } catch (e) { caught = e + wide; } \
         return [caught, wide, v299].join('|'); })()",
    );
    assert_eq!(eval(&source), "16|7|299");
}

#[test]
fn narrow_caller_call_forms_are_unchanged() {
    let mut source = String::from("(() => {");
    source.push_str(&locals("v", 100));
    source.push_str(
        "let base = 10; let x = 1; const f = () => x; \
         function add(a, b) { return a + b + base; } \
         class C { constructor(x) { this.x = x; } get v() { return this.x + base; } } \
         const obj = { m(a) { return a * 2 + base; } }; \
         const a = add(1, 2); const c = new C(5); const m = obj.m(6); \
         const s = add(...[3, 4]); x = 2; base = 20; \
         return [a, c.x, m, s, f(), x, add(1, 2), c.v, v99].join('|'); })()",
    );
    assert_eq!(eval(&source), "13|5|22|17|2|2|23|25|99");
}

#[test]
fn rest_params_preserves_arguments_beyond_255() {
    let source = "(() => { \
        function sum(...xs) { let s = 0; for (let i = 0; i < xs.length; i++) s += xs[i]; return s; } \
        const args = []; for (let i = 1; i <= 1000; i++) args.push(i); \
        return String(sum(...args)); })()";
    assert_eq!(eval(source), "500500");
}

#[test]
fn promise_internal_fields_are_non_enumerable() {
    let source = "(() => { \
        const p = Promise.resolve(1); \
        return [Object.keys(p).length, JSON.stringify(p)].join('|'); })()";
    assert_eq!(eval(source), "0|{}");
}
