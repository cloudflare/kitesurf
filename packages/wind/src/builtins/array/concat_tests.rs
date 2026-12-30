// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for the dense `slice` source shortcut that lives beside `concat`.

use alloc::string::String;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn slice_reads_dense_arguments_and_leaves_other_array_likes_generic() {
    assert_eq!(
        eval("(function(){ return Array.prototype.slice.call(arguments, 1).join(); })(1,2,3)"),
        "2,3"
    );
    assert_eq!(
        eval("(function(){ return Array.prototype.slice.call(arguments).join(); })(1,2,3)"),
        "1,2,3"
    );
    assert_eq!(
        eval("Array.prototype.slice.call({0:'a',1:'b',get length(){return 2}}).join()"),
        "a,b"
    );
    assert_eq!(
        eval(
            "(function(){ arguments.length = 3; var r = Array.prototype.slice.call(arguments); return r.length + '|' + (1 in r) + '|' + r[0]; })('a')"
        ),
        "3|false|a"
    );
    assert_eq!(
        eval(
            "(function(){ delete arguments[1]; var r = Array.prototype.slice.call(arguments); return r.length + '|' + (1 in r) + '|' + r[0]; })('a','b','c')"
        ),
        "3|false|a"
    );
    assert_eq!(
        eval(
            "(function(){ Object.defineProperty(arguments, 1, {get: function(){ return 'x'; }}); return Array.prototype.slice.call(arguments).join(); })('a','b','c')"
        ),
        "a,x,c"
    );
    assert_eq!(
        eval("(function(a,b){ b = 9; return Array.prototype.slice.call(arguments).join(); })(1,2)"),
        "1,9"
    );
}

#[test]
fn concat_builds_results_up_to_the_array_result_cap() {
    let two = "var a = new Array(600000).fill(1); [].concat(a, a).length";
    assert_eq!(crate::eval_fresh(two).expect("eval"), "1200000");
    let three = "var a = new Array(600000).fill(1); [].concat(a, a, a).length";
    assert_eq!(crate::eval_fresh(three).expect("eval"), "1800000");
    assert_eq!(eval("[1, 2].concat([3, 4]).join()"), "1,2,3,4");
    assert_eq!(eval("[1].concat('a', [null, true]).join('|')"), "1|a||true");
}
