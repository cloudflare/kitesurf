// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `typeof` of a parenthesized unresolvable identifier, and tests of a type.

use alloc::string::String;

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

#[test]
fn a_test_of_a_type_needs_no_string() {
    let source = "function f(v) {
            var out = '';
            if (typeof v === 'object') out += 'o'; if (typeof v !== 'object') out += 'O';
            if (typeof v == 'function') out += 'f'; if (typeof v != 'function') out += 'F';
            if (typeof v === 'number') out += 'n'; if (typeof v === 'undefined') out += 'u';
            out += typeof v === 'string' ? 's' : 'S';
            while (typeof v === 'boolean') { out += 'b'; v = 1 }
            if (typeof v === 'nothing') out += '?';
            if (typeof missing === 'undefined') out += 'm';
            switch (typeof v) { case 'object': out += 1; break; case 'number': out += 2; break; default: out += 3 }
            return out;
        }
        [f({}), f(null), f(f), f(1.5), f(), f('a'), f(true), f(Symbol()), f(new Proxy(f, {}))].join()";
    let expected = "oFSm1,oFSm1,OfSm3,OFnSm2,OFuSm3,OFsm3,OFSbm2,OFSm3,OfSm3";
    assert_eq!(eval(source), expected);
    let in_block = "let g = (v) => { let n = 0; for (const x of v) if (typeof x === 'object' && x) n++; return n }; g([{}, null, 1, []])";
    assert_eq!(eval(in_block), "2");
}
