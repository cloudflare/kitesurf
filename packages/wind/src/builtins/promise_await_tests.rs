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
