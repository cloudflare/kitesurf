// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `break` and `continue` out of blocks whose variables a function has captured. The jump skips
//! the end of the block, where the variables would get separate from the next iteration.

use super::root::assert_single;

const CALL_ALL: &str = "r.map((f) => f()).join()";

fn check(cases: &[(&str, &str)]) {
    for (code, expected) in cases {
        let expected = format!("s{expected}");
        let script = format!("var r = [], i; {code} {CALL_ALL}");
        let body = format!("(function () {{ var r = [], i = 0; {code} return {CALL_ALL}; }})()");
        assert_single(&[(&script, &expected), (&body, &expected)]);
    }
}

#[test]
fn every_iteration_that_jumps_keeps_its_own_variables() {
    check(&[
        (
            "for (i = 0; i < 3; i++) { let x = i; r.push(() => x); if (x < 9) continue; }",
            "0,1,2",
        ),
        (
            "for (let j = 0; j < 3; j++) { let x = j; r.push(() => x); if (x < 9) continue; }",
            "0,1,2",
        ),
        (
            "for (i = 0; i < 3; i++) { while (true) { let x = i; r.push(() => x); break; } }",
            "0,1,2",
        ),
        (
            "i = 0; do { let x = i; r.push(() => x); if (x < 9) continue; } while (++i < 3);",
            "0,1,2",
        ),
        (
            "for (i = 0; i < 3; i++) { switch (i) { \
             default: { let x = i; r.push(() => x); break; } } }",
            "0,1,2",
        ),
        (
            "for (i = 0; i < 3; i++) { switch (i) { \
             default: { let x = i; r.push(() => x); continue; } } }",
            "0,1,2",
        ),
        (
            "for (i = 0; i < 3; i++) { let x = i; { let y = x * 2; r.push(() => x + y); \
             if (y < 9) continue; } }",
            "0,3,6",
        ),
    ]);
}

#[test]
fn functions_of_one_iteration_still_share_its_variables() {
    check(&[(
        "for (i = 0; i < 2; i++) { let x = i; r.push(() => x++); r.push(() => x); x += 10; \
         if (x < 99) continue; }",
        "10,11,11,12",
    )]);
}
