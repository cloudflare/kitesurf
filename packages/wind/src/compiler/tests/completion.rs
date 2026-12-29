// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Completion values of script and direct eval code, which `eval` and `Runtime.evaluate` return,
//! cross-checked against the Test262 `cptn-*` cases for each statement kind.

use alloc::format;
use alloc::string::ToString;

use crate::eval_fresh;

#[track_caller]
fn assert_completions(cases: &[(&str, &str)]) {
    for &(source, expected) in cases {
        let script = eval_fresh(source).map_err(|error| error.to_string());
        assert_eq!(script.as_deref(), Ok(expected), "script {source}");
        let wrapped = format!("eval({source:?})");
        let direct = eval_fresh(&wrapped).map_err(|error| error.to_string());
        assert_eq!(direct.as_deref(), Ok(expected), "direct eval {source}");
    }
}

#[test]
fn switch_clauses_update_the_completion_value() {
    assert_completions(&[
        ("1; switch (null) {}", "undefined"),
        ("2; switch ('a') { default: case 'a': 3; }", "3"),
        (
            "1; switch ('a') { case 'a': 2; case 'b': 3; break; default: }",
            "3",
        ),
        (
            "6; switch ('a') { case 'a': 7; case 'b': break; default: }",
            "7",
        ),
        ("7; switch ('b') { case 'a': 8; default: }", "undefined"),
        (
            "9; switch ('b') { default: case 'a': 10; case 'b': 11; }",
            "11",
        ),
        ("2; switch ('a') { case null: 3; }", "undefined"),
        ("2; switch ('a') { case 'a': { 3; break; } }", "3"),
        (
            "4; do { switch ('a') { case 'a': continue; } } while (false)",
            "undefined",
        ),
        (
            "5; do { switch ('a') { case 'a': { 6; continue; } } } while (false)",
            "6",
        ),
        (
            "13; do { switch ('a') { case 'a': 14; case 'b': continue; } } while (false)",
            "14",
        ),
    ]);
}

#[test]
fn enclosing_statements_keep_their_completion_values() {
    assert_completions(&[
        ("1; if (true) {}", "undefined"),
        ("1; if (true) { 2; }", "2"),
        ("1; var x = 2;", "1"),
        ("1; {}", "1"),
        ("l: { 1; break l; }", "1"),
        ("1; l: while (true) { break l; }", "undefined"),
        ("1; try { 2; throw 0; } catch (e) {}", "undefined"),
        ("6; try { 7; } finally { 8; }", "7"),
        ("4; try {} finally { 5; }", "undefined"),
        (
            "99; do { try { 39; } finally { break; } } while (false)",
            "undefined",
        ),
        (
            "99; do { try { 39; } finally { 42; break; } } while (false)",
            "42",
        ),
    ]);
}
