// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::eval_fresh;

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn dictionary_array_length_ignores_element_store_cache() {
    let script = "var out=[]; for (var k=0;k<3;k++){ var a=[]; a.length=100000; out.push(a.length); } out.join(',')";
    assert_eq!(eval(script), "100000,100000,100000");

    let script = "var out=[]; for (var k=0;k<3;k++){ var a=[1,2]; Reflect.set(a,'length',100000); out.push(a.length); } out.join(',')";
    assert_eq!(eval(script), "100000,100000,100000");

    let script = "var out=[]; for (var k=0;k<5;k++){ out.push((function(){ var a=[]; a.length=100000; return a.length; })()); } out.join(',')";
    assert_eq!(eval(script), "100000,100000,100000,100000,100000");

    let script = "var out=[]; for (var k=0;k<5;k++){ var a = k%2 ? [1,2] : []; if (k%2) { a.length=100000; } out.push(a.length); } out.join(',')";
    assert_eq!(eval(script), "0,100000,0,100000,0");
}

#[test]
fn ordinary_array_length_control() {
    assert_eq!(
        eval(
            "var a=[1,2,3]; var out=[]; for (var k=0;k<5;k++){ out.push(a.length); } out.join(',')"
        ),
        "3,3,3,3,3"
    );
    assert_eq!(eval("var a=[1,2]; a.length=0; a.length"), "0");
}
