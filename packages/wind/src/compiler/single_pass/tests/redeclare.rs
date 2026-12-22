// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A `var` cannot have the name of a lexical declaration in any scope between it and its
//! function. The single pass has to leave such a script to the full parser, which reports it.

use super::*;

const LEXICAL: [&str; 3] = ["let q = 1;", "const q = 1;", "class q {}"];
const FUNCTION: &str = "function q() {}";
const VARS: [&str; 14] = [
    "var q;",
    "var p = 1, q = 2;",
    "var { q } = {};",
    "var [q] = [];",
    "{ { var q; } }",
    "if (1) var q; else 2;",
    "while (0) { var q; }",
    "for (var q = 0; q < 1; q++);",
    "for (var q in {});",
    "for (var q of []);",
    "switch (1) { case 1: var q; }",
    "try { var q; } catch {}",
    "try {} catch (e) {} finally { var q; }",
    "l: { var q; }",
];

fn parse_error(source: &str) -> Option<String> {
    parse_script(source, &mut AtomTable::new(), false)
        .err()
        .map(|error| error.to_string())
}

#[track_caller]
fn assert_conflict(source: &str) {
    let error = parse_error(source).unwrap_or_else(|| panic!("accepted {source}"));
    assert!(error.contains("already been declared"), "{source}: {error}");
    assert_bails(source);
}

#[track_caller]
fn assert_valid(source: &str) {
    assert_eq!(parse_error(source), None, "{source}");
}

/// Puts two declarations into `scope` in both orders, and gives each script to `check`.
/// The later one of the two has to find the earlier one either way.
#[track_caller]
fn both_orders(scope: &str, first: &str, second: &str, check: fn(&str)) {
    for body in [format!("{first} {second}"), format!("{second} {first}")] {
        check(&scope.replace('@', &body));
    }
}

const BLOCKS: [&str; 5] = [
    "{ @ }",
    "for (;;) { @ break; }",
    "switch (0) { default: @ }",
    "try { @ } catch {}",
    "function f() { { @ } }",
];
const BODIES: [&str; 2] = ["@", "function f() { @ }"];

#[test]
fn a_var_conflicts_with_every_lexical_name_around_it() {
    for var in VARS {
        for scope in BLOCKS {
            both_orders(scope, var, FUNCTION, assert_conflict);
        }
        for scope in BLOCKS.into_iter().chain(BODIES) {
            for lexical in LEXICAL {
                both_orders(scope, var, lexical, assert_conflict);
            }
        }
        for head in [
            "for (let q = 0; q < 1; q++)",
            "for (const q of [1])",
            "for (let q in {})",
            "try {} catch ({ q })",
            "try {} catch ([, q = 1])",
        ] {
            assert_conflict(&format!("{head} {{ {var} }}"));
        }
    }
}

#[test]
fn a_var_can_share_its_name_with_functions_parameters_and_inner_blocks() {
    for var in VARS {
        for scope in BODIES.into_iter().chain(["class C { static { @ } }"]) {
            both_orders(scope, var, FUNCTION, assert_valid);
        }
        for block in [
            "{ let q = 1; }",
            "for (let q = 0; q < 1; q++);",
            "(q) => 1;",
        ] {
            both_orders("@", var, block, assert_valid);
        }
        assert_valid(&format!("function f(q) {{ {var} }}"));
        assert_valid(&format!("try {{}} catch (q) {{ {var} }}"));
        assert_valid(&format!("let q = 1; (function () {{ {var} }})();"));
    }
}

#[test]
fn a_static_block_calls_the_last_of_its_functions() {
    let source = "class C { static { var f; function f() { return 1; } \
        function f() { return 2; } this.r = f(); } } C.r";
    assert_eq!(crate::eval_fresh(source).as_deref(), Ok("2"));
    assert_conflict("class C { static { let q; function q() {} } }");
}
