// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::tests::{RecordingHost, eval_drain, make_realm};

#[test]
fn await_reaction_and_for_await_async_values() {
    let rows = [
        (
            r#"var calls = 0;
            var actual = [];
            var p = Promise.resolve(42);
            p.then = function(onF, onR) { calls++; return Promise.prototype.then.call(this, onF, onR); };
            async function f() { actual.push('Await: ' + await p); }
            f();
            new Promise(function(resolve){ actual.push('Promise: 1'); resolve(); }).then(function(){ actual.push('Promise: 2'); });
            "ok";"#,
            "actual.join(',') + '|' + calls",
            "Promise: 1,Await: 42,Promise: 2|0",
        ),
        (
            r#"var lookups = 0;
            var p = Promise.resolve(7);
            Object.defineProperty(Promise.prototype, 'constructor', { get: function(){ lookups++; return Promise; }, configurable: true });
            async function f() { return await p; }
            f();
            "ok";"#,
            "lookups",
            "1",
        ),
        (
            r#"var lookups = 0;
            Object.defineProperty(Promise.prototype, 'constructor', { get: function(){ lookups++; return Promise; }, configurable: true });
            async function g() { return await 3; }
            g();
            "ok";"#,
            "lookups",
            "0",
        ),
        (
            r#"var result = 'pending';
            async function f(){ var out = []; for await (var x of [Promise.resolve(5)]) out.push(x); result = out.join(','); }
            f();
            "ok";"#,
            "result",
            "5",
        ),
    ];
    for (setup, query, expected) in rows {
        let mut realm = make_realm();
        let mut host = RecordingHost::default();
        assert_eq!(
            eval_drain(&mut realm, &mut host, setup).expect("setup"),
            "ok"
        );
        assert_eq!(
            eval_drain(&mut realm, &mut host, query).expect("query"),
            expected,
            "{setup}"
        );
    }
}

#[test]
fn promise_constructor_uses_new_target_prototype() {
    let rows: &[(&str, &str)] = &[
        (
            "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Promise.prototype;}}); Reflect.construct(Promise,[function(){log.push('executor');}],nt); log.join()",
            "proto,executor",
        ),
        (
            "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Promise.prototype;}}); try{Reflect.construct(Promise,[1],nt); 'no'}catch(e){e.name+'|'+log.join()}",
            "TypeError|",
        ),
        (
            "var calls=0; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){calls++; throw new Error('boom');}}); try{Reflect.construct(Promise,[function(){}],nt); 'no'}catch(e){e.message+'|'+calls}",
            "boom|1",
        ),
        (
            "class P extends Promise{}; var p=new P(function(res){res(1);}); [p instanceof P, Object.getPrototypeOf(p)===P.prototype, typeof p.then].join()",
            "true,true,function",
        ),
        (
            "var p=new Promise(function(res){res(1);}); [p instanceof Promise, Object.getPrototypeOf(p)===Promise.prototype].join()",
            "true,true",
        ),
        (
            "var out='none'; class P extends Promise { constructor(ex){ super(ex); out=Object.getPrototypeOf(this)===P.prototype; } }; new P(function(res){res(2);}); out",
            "true",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(
            crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")),
            *expected,
            "{source}"
        );
    }
}
