// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A name cannot be used before it has its value, not even by another part of the pattern, list
//! or class that declares it. Tests fill unused registers, so a missing check returns a number.

use super::*;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::compiler::bytecode::{ExtOp, Opcode, decode_a, decode_op};
use crate::compiler::lazy_store::LazyPolicy;
use crate::realm::RealmOptions;

/// Runs each function body with all functions compiled at once, and each in its first call.
fn check(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for force in [false, true] {
        let lazy = LazyPolicy {
            min_bytes: 0,
            force,
        };
        let options = RealmOptions {
            proposals: true,
            lazy,
        };
        let mut engine = crate::Engine::with_options(options).expect("engine");
        for (body, expected) in cases {
            let source = format!(
                "(function () {{ try {{ {body} }} catch (error) {{ return error.name }}
                 return 'none' }})()"
            );
            let got = engine.eval_script(&source);
            let got = got.unwrap_or_else(|error| error.to_string());
            if got != *expected {
                failures.push(format!("late {force}: {body}: got {got}, not {expected}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Patterns that use `b` before it has its value.
/// Each works on an empty object or list, so that all defaults run.
const EARLY: [&str; 14] = [
    "{ a = b, b }",
    "{ a = b, b = 1 }",
    "{ a = a }",
    "{ x: a = b, y: b }",
    "{ x: { a } = { a: b }, b }",
    "{ x: { b } = { b: b } }",
    "{ [b]: a, b }",
    "{ a = typeof b, b }",
    "{ a = (b = 1), b }",
    "{ a = b++, b }",
    "{ a = (() => b)(), b }",
    "{ a = () => b, c = a(), b }",
    "{ a = eval('b'), b }",
    "{ a = ({ b = 1 } = {}), b }",
];
const EARLY_LISTS: [&str; 5] = [
    "[a = b, b]",
    "[a = b, ...b]",
    "[[a = b] = [], b]",
    "[a, b = c, c]",
    "[{ a = b } = {}, b]",
];
/// Patterns whose names are only used once they have their values.
/// The last name is 3 for all of them.
const FINE: [&str; 9] = [
    "{ a = 3, b = a }",
    "{ x: a = 3, y: b = a }",
    "{ a = 'k', [a]: b = 3 }",
    "{ x: [a, b = a] = [3] }",
    "{ f = () => b, b = 3 }",
    "{ a = 2, b = (a = 3) }",
    "{ a = 3, b = eval('a') }",
    "{ a = 3, b = (() => a)() }",
    "{ x: { a } = { a: 3 }, b = a }",
];

/// Every place for a pattern. `$` is the pattern, `@` what it takes apart, and `?` code that
/// runs afterwards.
const PLACES: [&str; 17] = [
    "let $ = @; ?",
    "const $ = @; ?",
    "{ let $ = @; ? }",
    "switch (1) { case 1: let $ = @; ? }",
    "for (let $ of [@]) { ? }",
    "for (const $ of [@]) { ? }",
    "for (let $ = @; ; ) { ? }",
    "try { throw @ } catch ($) { ? }",
    "return (function ($) { ? })(@)",
    "return (($) => { ? })(@)",
    "return { m($) { ? } }.m(@)",
    "return new (class { constructor($) { this.r = (() => { ? })() } })(@).r",
    "return [...(function* ($) { yield (() => { ? })() })(@)][0]",
    "return (function (...[$]) { ? })(@)",
    "return (function ($ = @) { ? })()",
    "class C { static { let $ = @; C.r = (() => { ? })() } } return C.r",
    "return eval('let $ = @; (() => { ? })()')",
];

fn place(place: &str, pattern: &str, after: &str) -> String {
    let value = if pattern.starts_with('[') {
        "[]"
    } else {
        "({})"
    };
    // The text inside of `eval` is quoted already.
    let quote = if place.contains("eval('") { "\"" } else { "'" };
    let (pattern, after) = (pattern.replace('\'', quote), after.replace('\'', quote));
    let filled = place.replace('?', &after).replace('$', &pattern);
    filled.replace('@', value)
}

fn check_places(patterns: &[&str], after: &str, expected: &str) {
    for text in PLACES {
        // One pattern assigns a name that it has just declared.
        // That is an error of its own for a constant.
        let writes = |pattern: &&&str| !text.contains("const $") || !pattern.contains("(a = 3)");
        let sources: Vec<String> = patterns
            .iter()
            .filter(writes)
            .map(|pattern| place(text, pattern, after))
            .collect();
        let cases: Vec<(&str, &str)> = sources
            .iter()
            .map(|source| (source.as_str(), expected))
            .collect();
        check(&cases);
    }
}

#[test]
fn a_pattern_cannot_use_a_name_before_it_has_its_value() {
    check_places(&EARLY, "return 'read'", "ReferenceError");
    check_places(&EARLY_LISTS, "return 'read'", "ReferenceError");
}

#[test]
fn a_pattern_can_use_the_names_before() {
    check_places(&FINE, "return b", "3");
}

#[test]
fn lists_of_declarations_run_in_order() {
    check(&[
        ("let a = b, b = 1", "ReferenceError"),
        ("const a = 1, b = a + 1; return String(b)", "2"),
        ("let a = () => b, b = 2; return String(a())", "2"),
        ("for (let a = b, b = 1; ; ) break", "ReferenceError"),
        ("for (let a = 1, b = a; ; ) return String(b)", "1"),
        ("(function (a = b, b) {})()", "ReferenceError"),
        ("return String((function (a, b = a) { return b })(4))", "4"),
        ("{ using a = b, b = null }", "ReferenceError"),
        ("{ using a = a }", "ReferenceError"),
        ("{ using a = null, b = a; return String(b) }", "null"),
        ("for (using a of [a]) ;", "ReferenceError"),
    ]);
}

#[test]
fn every_round_of_a_loop_and_every_error_starts_without_values() {
    check(&[
        (
            "const r = []; for (const o of [{ a: 1, b: 2 }, { b: 3 }]) {
             try { throw o } catch ({ a = b, b }) { r.push(a + b) } } return r.join()",
            "ReferenceError",
        ),
        (
            "let n = 0; for (let { a = b, b } of [{ a: 1, b: 2 }, { b: 3 }]) n += a + b;
             return n",
            "ReferenceError",
        ),
        (
            "const r = []; for (const { a, b = a } of [{ a: 1 }, { a: 2 }]) r.push(() => a + b);
             return r.map((f) => f()).join()",
            "2,4",
        ),
        (
            "try { throw { b: 2 } } catch ({ f = () => b, b }) { b++; return String(f()) }",
            "3",
        ),
    ]);
}

#[test]
fn an_assignment_checks_all_names_of_its_pattern() {
    check(&[
        ("({ b = 1 } = {}); let b", "ReferenceError"),
        ("[b = 1] = []; let b", "ReferenceError"),
        (
            "const c = 1; ({ c = 2 } = {}); return 'written'",
            "TypeError",
        ),
        ("for ({ b = 1 } of [{}]) ; let b", "ReferenceError"),
        (
            "let n = 0; const f = function () { ({ n = 5 } = {}) }; f(); return String(n)",
            "5",
        ),
        (
            "let n = 1; ({ n = '7' } = {}); return typeof (n | 0) + n",
            "number7",
        ),
        (
            "let i = 1; const a = [0, 0], f = () => ({ i = 0 } = {}); a[i] = (f(), 4);
             return a.join() + i",
            "0,40",
        ),
    ]);
}

#[test]
fn a_class_has_no_name_until_all_its_keys_are_known() {
    check(&[
        ("class C extends C {}", "ReferenceError"),
        ("(class C { [C.x]() {} })", "ReferenceError"),
        ("(class C { static [C.x] = 1 })", "ReferenceError"),
        ("(class C { [(() => C)()] = 1 })", "ReferenceError"),
        ("(class C { [eval('C')] = 1 })", "ReferenceError"),
        ("const D = class { [D] = 1 }", "ReferenceError"),
        (
            "let k; class C { [(k = () => C, 'm')]() { return k() === C } } return String(new C().m())",
            "true",
        ),
        (
            "class C { static a = C.name; static { this.b = C.a } n = C.b; m() { return this.n + C.a } }
             return new C().m()",
            "CC",
        ),
        ("class C { m() { C = 1 } } new C().m()", "TypeError"),
        (
            "class C { m() { return eval('C.name') } } return new C().m()",
            "C",
        ),
    ]);
}

#[test]
fn global_patterns_follow_the_same_order() {
    for (source, expected) in [
        ("var r; let { a, b = (a = 1) } = {}; [a, b].join()", "1,1"),
        (
            "var r = 'none'; try { (0, eval)('let { a = b, b } = {}') } catch (e) { r = e.name } r",
            "ReferenceError",
        ),
        (
            "let a = 1, b = a; for (let i = 0, n = b; i < n; i++) a += i + n; String(a)",
            "2",
        ),
    ] {
        assert_eq!(eval_both(source), expected, "{source}");
    }
    for source in [
        "let { a = b, b } = {}",
        "let { a = (b = 1), b } = {}",
        "let a = b, b = 1",
        "let { a } = (a = 1, {})",
        "({ b = 1 } = {}); let b",
    ] {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(
            error.kind,
            crate::error::ErrorKind::ReferenceError,
            "{source}"
        );
    }
}

/// Counts the checks in all functions of a script.
fn checks(source: &str) -> usize {
    let (chunks, ..) = compile_source(source).expect(source);
    let ids = (1..=chunks.len() as u32).filter_map(core::num::NonZeroU32::new);
    let mut found = 0;
    for body in ids.filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident()) {
        let mut pc = 0;
        while pc < body.code.len() {
            let word = body.code[pc];
            let check = decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::CheckTdz as u8;
            found += usize::from(check);
            pc += instruction_words(word);
        }
    }
    found
}

#[test]
fn a_use_that_is_known_to_be_safe_has_no_check() {
    for source in [
        "function f(x) { let { a, b = a } = x; return a + b }",
        "function f(x) { for (const [k, v = k] of x) g(k, v) }",
        "function f(x) { for (let { a, b = a } of x) { let c = a + b; g(c) } }",
        "function f({ a, b = a }) { return a + b }",
        "function f(x) { try { g(x) } catch ({ name, message = name }) { return name + message } }",
        "function f(x) { try { g(x) } catch ({ name }) { return () => name } }",
        "function f(x) { let [p, [q, r = p] = [p, 2]] = x; return () => p + q + r }",
        "class A { m() { return new A(A.n) } static n = A.name }",
        "class A { constructor() { A.count++ } get [Symbol.toStringTag]() { return A.name } }",
    ] {
        assert_eq!(checks(source), 0, "{source}");
    }
    for (source, expected) in [
        ("function f(x) { let { a = b, b } = x; return a + b }", 1),
        (
            "function f(x) { let { a, b = a + c, c } = x; return a + b + c }",
            1,
        ),
        (
            "function f(x) { try { g(x) } catch ({ a = b, b }) { return a + b } }",
            1,
        ),
        ("function f({ a = b, b }) { return a + b }", 1),
        (
            "function f(x) { for (const { a = b, b } of x) g(a + b) }",
            1,
        ),
        ("class A { [A.x]() { return A } }", 2),
    ] {
        assert_eq!(checks(source), expected, "{source}");
    }
}
