// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::promise::drain_microtasks;
use crate::realm::Realm;
use crate::DefaultHost;

fn run_settled(setup: &str, expr: &str) -> String {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    realm
        .vm
        .eval_source(setup, &mut host)
        .unwrap_or_else(|e| panic!("{setup}: {e}"));
    drain_microtasks(&mut realm.vm, &mut host, 4096).expect("drain");
    let value = realm
        .vm
        .eval_source(expr, &mut host)
        .unwrap_or_else(|e| panic!("{expr}: {e}"));
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
        .expect("toString");
    let id = text.as_string().expect("string");
    String::from_utf16_lossy(&realm.vm.heap.string_code_units(id))
}

#[test]
#[rustfmt::skip]
fn spread_and_iterator_protocol_validate_methods_and_results() {
    let rows: &[(&str, &str)] = &[
        ("try{[...{}];'no'}catch(e){e.name}", "TypeError"),
        ("try{(function(){}(...{}));'no'}catch(e){e.name}", "TypeError"),
        ("try{new (function(){})(...{});'no'}catch(e){e.name}", "TypeError"),
        ("var it={[Symbol.iterator]:'potato'};try{[...it];'no'}catch(e){e.name}", "TypeError"),
        ("var it={[Symbol.iterator](){return 1}};try{[...it];'no'}catch(e){e.name}", "TypeError"),
        ("var it={[Symbol.iterator](){return {next(){return 1}}}};try{[...it];'no'}catch(e){e.name}", "TypeError"),
        ("var it=[][Symbol.iterator]();try{Object.create(it).next();'no'}catch(e){e.name}", "TypeError"),
        ("var it={[Symbol.iterator]:null};try{for(var v of it){};'no'}catch(e){e.name}", "TypeError"),
        ("try{[...null];'no'}catch(e){e.name}", "TypeError"),
        ("try{[...undefined];'no'}catch(e){e.name}", "TypeError"),
        ("function f(){};try{f(...null);'no'}catch(e){e.name}", "TypeError"),
        ("function F(){};try{new F(...null);'no'}catch(e){e.name}", "TypeError"),
        ("try{[1,...null];'no'}catch(e){e.name}", "TypeError"),
        ("try{var [a]={[Symbol.iterator](){return 1}};'no'}catch(e){e.name}", "TypeError"),
        ("try{var [a]={[Symbol.iterator](){return {next(){return 1}}}};'no'}catch(e){e.name}", "TypeError"),
        ("[...'ab'].join('|')", "a|b"),
        ("[...new Map([['a',1],['b',2]])].map(function(e){return e[0]+'='+e[1]}).join('|')", "a=1|b=2"),
        ("var a=[1,,3];[...a].map(function(v){return String(v)}).join('|')", "1|undefined|3"),
        ("function* g(){yield 1;yield 2};[...g()].join('|')", "1|2"),
    ];
    for (source, expected) in rows {
        let result = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(result, *expected, "{source}");
    }
}

#[test]
fn await_suspends_an_async_generator() {
    let rows = [
        (
            r#"var actual = [];
            async function pushAwait() { actual.push('await'); }
            async function* callAsync() { for (let i = 0; i < 2; i++) { await pushAwait(); } return 0; }
            callAsync().next();
            new Promise(function(resolve){ actual.push(1); resolve(); }).then(function(){ actual.push(2); });"#,
            "actual.join(',')",
            "await,1,await,2",
        ),
        (
            r#"var disposed = false;
            var release;
            var p = new Promise(function(r){ release = r; });
            var resource = { [Symbol.dispose]() { disposed = true; } };
            async function* f() { using _ = resource; yield; await p; }
            var g = f();
            var before = disposed;
            var afterFirst;
            var afterSecond;
            g.next().then(function(){ afterFirst = disposed; var n = g.next(); afterSecond = disposed; release(); return n; });"#,
            "[before, afterFirst, afterSecond, disposed].join(',')",
            "false,false,false,true",
        ),
        (
            r#"var log = [];
            var release;
            var p = new Promise(function(r){ release = r; });
            async function* f(){ log.push('before'); await p; log.push('after'); }
            var g = f();
            g.next();"#,
            "log.join(',')",
            "before",
        ),
        (
            r#"var actual = [];
            async function* g(){ yield Promise.resolve(3); }
            g().next().then(function(r){ actual.push(r.value); });"#,
            "String(actual[0])",
            "3",
        ),
        (
            r#"var out = [];
            function* g(){ yield 1; return 2; }
            var it = g();
            out.push(it.next().value, it.next().value);"#,
            "out.join(',')",
            "1,2",
        ),
    ];
    for (setup, query, expected) in rows {
        assert_eq!(run_settled(setup, query), expected, "{setup}");
    }
}
