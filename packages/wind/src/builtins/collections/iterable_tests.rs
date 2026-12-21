// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests for iterable protocol use and collection iterator prototypes.

fn eval_fresh_text(src: &str) -> String {
    crate::eval_fresh(src).unwrap_or_else(|error| panic!("eval failed for {src}: {error}"))
}

#[test]
fn iterable_protocol_uses_iterator_method_for_collection_consumers() {
    let cases: &[(&str, &str)] = &[
        (
            r#"(function(){var o=Array.prototype[Symbol.iterator],n=0;Array.prototype[Symbol.iterator]=function(){n++;return o.call(this)};try{new Map([[1,2]]);new Set([1]);new WeakMap([[{},1]]);new WeakSet([{}]);Object.fromEntries([['a',1]]);Object.groupBy([1],function(){return 'x'});Map.groupBy([1],function(){return 'x'});return n}finally{Array.prototype[Symbol.iterator]=o}})()"#,
            "7",
        ),
        (
            r#"(function(){var o=String.prototype[Symbol.iterator],n=0;String.prototype[Symbol.iterator]=function(){n++;return o.call(this)};try{new Set('ab');Object.groupBy('a',function(){return 'k'});return n}finally{String.prototype[Symbol.iterator]=o}})()"#,
            "2",
        ),
        (
            r#"(function(){var o=Map.prototype[Symbol.iterator],n=0;Map.prototype[Symbol.iterator]=function(){n++;return o.call(this)};try{new Set(new Map([[1,2]]));Object.fromEntries(new Map([['a',1]]));return n}finally{Map.prototype[Symbol.iterator]=o}})()"#,
            "2",
        ),
        (
            r#"(function(){var t;Object.defineProperty(Number.prototype,Symbol.iterator,{value:function(){'use strict';t=typeof this;return {next:function(){return {done:true}}}},configurable:true});try{new Map(0);new Set(1);return t}finally{delete Number.prototype[Symbol.iterator]}})()"#,
            "number",
        ),
        (
            r#"(function(){var closed=0,o=Array.prototype[Symbol.iterator];Array.prototype[Symbol.iterator]=function(){return {next:function(){return {value:1,done:false}},return:function(){closed++;return {}}}};var A=Set.prototype.add;Set.prototype.add=function(){throw 'x'};try{try{new Set([1])}catch(e){if(e!=='x')return 'threw:'+e}return 'closed:'+closed}finally{Array.prototype[Symbol.iterator]=o;Set.prototype.add=A}})()"#,
            "closed:1",
        ),
        (
            r#"(function(){var closed=0,o=Array.prototype[Symbol.iterator];Array.prototype[Symbol.iterator]=function(){return {next:function(){return {value:[{},1],done:false}},return:function(){closed++;return {}}}};var S=Map.prototype.set;Map.prototype.set=function(){throw 'x'};try{try{new Map([[1,2]])}catch(e){if(e!=='x')return 'threw:'+e}return 'closed:'+closed}finally{Array.prototype[Symbol.iterator]=o;Map.prototype.set=S}})()"#,
            "closed:1",
        ),
        (
            r#"[new Set([1,2,1]).size, new Map([[1,2]]).get(1), Object.fromEntries(new Map([['a',1]])).a, [...new Set('aba')].join(''), Object.groupBy([1,2,3],function(x){return x%2?'odd':'even'}).odd.join(',')].join('|')"#,
            "2|2|1|ab|1,3",
        ),
        (
            r#"(function(){try{new Map(0);return 'none'}catch(e){return e.name}})()"#,
            "TypeError",
        ),
    ];
    for (script, expected) in cases {
        assert_eq!(&eval_fresh_text(script), expected, "{script}");
    }
}
