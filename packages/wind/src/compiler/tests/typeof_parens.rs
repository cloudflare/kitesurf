// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `typeof` of a parenthesized unresolvable identifier.

fn eval(source: &str) -> String {
    super::eval_both(source)
}

#[test]
fn typeof_parenthesized_identifier_rows() {
    let cases: &[(&str, &str)] = &[
        ("typeof (x)", "undefined"),
        ("typeof ((x))", "undefined"),
        ("typeof x", "undefined"),
        ("var y; typeof (y)", "undefined"),
        (r#""use strict"; typeof (x)"#, "undefined"),
        ("var o = {p: 1}; typeof (o.p)", "number"),
        ("var o = {p: 1}; delete (o.p)", "true"),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
