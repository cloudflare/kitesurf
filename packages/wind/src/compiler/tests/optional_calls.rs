// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;

fn check(cases: &[(&str, &str)]) {
    for (body, expected) in cases {
        let source = format!(
            "(() => {{ const x = null, o = {{ a: {{ n: 0, add(k) {{ this.n += k; }} }} }};
             try {{ {body}; return String(o.a.n) }} catch (e) {{ return e.name }} }})()"
        );
        let got = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(got, *expected, "{body}");
    }
}

#[test]
fn an_unused_method_call_stops_at_an_empty_optional_link() {
    check(&[
        ("x?.a.add(1)", "0"),
        ("void x?.a.add(1)", "0"),
        ("(x?.a.add(1))", "0"),
        ("x?.a.add(1), 2", "0"),
        ("x?.a.b.c.add(1)", "0"),
        ("x?.a[0].add(1)", "0"),
        ("x?.a().b().add(1)", "0"),
        ("x?.a.add(...[1])", "0"),
        ("for (let i = 0; i < 2; i++, x?.a.add(1));", "0"),
        ("x?.a.add(o.a.n = 5)", "0"),
    ]);
}

#[test]
fn an_unused_method_call_runs_when_every_link_has_a_value() {
    check(&[
        ("o?.a.add(1)", "1"),
        ("o.a?.add(1)", "1"),
        ("o.a.add(1)", "1"),
        ("(x?.a).add(1)", "TypeError"),
        ("(x?.a.add)(1)", "TypeError"),
    ]);
}
