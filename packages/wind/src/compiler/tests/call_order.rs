// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A call reads its method before its arguments, and an iterator that fails is not closed.

fn check(rows: &[(&str, &str)]) {
    for (source, expected) in rows {
        let actual = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, *expected, "{source}");
    }
}

#[test]
fn arguments_cannot_replace_the_method_being_called() {
    let setup = "function swap(o){o.m=function(){return 'new'};return 3} \
                 var o={m(){return 'old'+arguments.length}};";
    // A template literal sends the function to the general compiler.
    for tail in ["", ",`d`"] {
        let count = if tail.is_empty() { 1 } else { 2 };
        for call in ["o.m(swap(o)", "(o.m)(swap(o)", "o.m(o.m=()=>'new'"] {
            let source = format!("{setup} function f(){{return {call}{tail})}} f()");
            check(&[(source.as_str(), &format!("old{count}"))]);
        }
    }
    check(&[
        (
            "var l=[];var o={get m(){l.push('get');return ()=>1}};o.m(l.push('arg'));l.join()",
            "get,arg",
        ),
        (
            "function f(){var l=[];var o={get m(){l.push('get');return ()=>1}};o.m(l.push('arg'),`d`);return l.join()} f()",
            "get,arg",
        ),
        (
            "var o={},r;try{o.m(o.m=()=>1)}catch(e){r=e.name} r",
            "TypeError",
        ),
        (
            "var r='';var o={a(){return {b(x){return r+x}}}};o.a(r+='1').b(r+='2')",
            "1212",
        ),
        (
            "var o={f:1,m(a,b,c,d){return [a,b,c(),d].join()}},k=2;o.m(k,'s',()=>k,null)",
            "2,s,2,",
        ),
    ]);
}
