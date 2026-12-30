// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tagged template object caching, freezing, cooked/raw values, receiver, and construction.

use alloc::string::String;

fn eval(source: &str) -> String {
    super::eval_both(source)
}

#[test]
fn tagged_template_rows() {
    let cases: &[(&str, &str)] = &[
        (
            r#"var p; function tag(x){ p = p || x; return p === x } function run(){ return tag`a` } run(); run()"#,
            "true",
        ),
        (
            r#"var p; function tag(x){ p = p ? p : x; return p === x } function run(){ return tag`a${1}b` } run(); run()"#,
            "true",
        ),
        (
            r#"var p; function tag(x){ p = p ? p : x; return p === x } tag`a${1}b`; tag`a${2}b`"#,
            "false",
        ),
        (
            r#"var p; function tag(x){ p = p || x; return p === x } function fac(){ return function(){ return tag`h` } } fac()(); fac()()"#,
            "true",
        ),
        (
            r#"var t; function tag(x){ t = x } tag`a${1}`; [Object.isFrozen(t), Object.isFrozen(t.raw), Object.getOwnPropertyDescriptor(t,"0").writable, Object.getOwnPropertyDescriptor(t,"length").writable, Object.getOwnPropertyDescriptor(t,"raw").configurable, Object.getOwnPropertyDescriptor(t.raw,"0").writable].join(",")"#,
            "true,true,false,false,false,false",
        ),
        (
            r#"var t; function tag(x){ t = x } tag`a`; t.p = 1; String(t.p) + ":" + String(t.raw.p)"#,
            "undefined:undefined",
        ),
        (
            r#"var t; function tag(x){ t = x } tag`a`; try { (function(){"use strict"; t.p = 1})(); "no" } catch(e){ e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"var r; function tag(x){ r = x } tag`\01`; String(r[0]) + ":" + r.raw[0]"#,
            "undefined:\\01",
        ),
        (
            r#"var ctx; var o = { f: function(){ ctx = this } }; o.f`x`; ctx === o"#,
            "true",
        ),
        (
            r#"var arg = null; function C(x){ arg = x } var t; var tag = function(x){ t = x; return C }; var inst = new tag`first`; (inst instanceof C) + ":" + t[0] + ":" + String(arg)"#,
            "true:first:undefined",
        ),
        (
            r#"var arg = null; function C(x){ arg = x } var tag = function(x){ return C }; var inst = new tag`f`("ctor"); (inst instanceof C) + ":" + arg"#,
            "true:ctor",
        ),
        (
            r#"var a, b; function tag(x){ if (!a) { a = x } else { b = x } } tag`a`; tag`b`; a === b"#,
            "false",
        ),
        (
            r#"var s; ((x) => { s = x })`\unicode`; String(s[0]) + ":" + s.raw[0]"#,
            "undefined:\\unicode",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
