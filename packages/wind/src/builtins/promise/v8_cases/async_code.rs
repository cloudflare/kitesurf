// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async functions and generators whose frames outlive the call.
//! The expected text of every row is what V8 13.6 logs for the same source.

use super::Case;

pub(super) const CASES: &[Case] = &[
    Case {
        name: "class_async_methods_and_super",
        source: r##"
            class A { async m() { return 'A'; } } class B extends A { async m() { await 0;
                return (await super.m()) + 'B'; } static async #p() { return 'priv'; }
                static async q() { return await B.#p(); } } new B().m().then(v => log.push(v));
                B.q().then(v => log.push(v));
        "##,
        expected: "priv AB",
    },
    Case {
        name: "closures_across_awaits",
        source: r##"
            (async () => { const fs = []; for (let i = 0; i < 3; i++) { await i; fs.push(() => i); }
                log.push(fs.map(f => f())); let x = 1; const inc = () => ++x; await inc(); log.push(x);
                inc(); await 0; log.push(x); })();
        "##,
        expected: "0,1,2 2 3",
    },
    Case {
        name: "try_finally_return",
        source: r##"
            (async () => { try { return await Promise.resolve('r'); } finally { log.push('f1'); await 0;
                log.push('f2'); } })().then(v => log.push(v)); (async () => { for (const x of [1, 2,
                3]) { try { if (x === 2) continue; await x; log.push(x); } finally { log.push('c' + x);
                } } })(); (async () => { try { throw 1; } catch { return 'swallowed'; } finally {
                await 0; } })().then(v => log.push(v));
        "##,
        expected: "f1 1 c1 c2 f2 3 c3 swallowed r",
    },
    Case {
        name: "destructuring_defaults_after_await",
        source: r##"
            (async ([a, b = await2()], { c = 3 } = {}) => { await 0; log.push(a, b, c); })([1]);
                function await2() { return 2; }
        "##,
        expected: "1 2 3",
    },
    Case {
        name: "deep_await_recursion",
        source: r##"
            async function down(n) { if (n === 0) return 0; return 1 + await down(n - 1); }
                down(40).then(v => log.push(v));
        "##,
        expected: "40",
    },
    Case {
        name: "throw_in_reaction_of_async",
        source: r##"
            async function f() { await null; throw new TypeError('late'); }
                f().catch(e => log.push(e.name + e.message)); f().then(() => log.push('no'),
                () => log.push('second'));
        "##,
        expected: "TypeErrorlate second",
    },
    Case {
        name: "generator_inside_async",
        source: r##"
            (async () => { function* g() { const a = yield 1; log.push('a' + a); return 2; }
                const it = g(); const x = it.next(); await 0; const y = it.next('k'); log.push(x.value,
                y.value, y.done); })();
        "##,
        expected: "ak 1 2 true",
    },
    Case {
        name: "async_iterator_helpers_and_dispose",
        source: r##"
            (async () => { const it = (async function* () { try { yield 1; yield 2; } finally {
                log.push('cleanup'); } })(); log.push((await it.next()).value);
                await it[Symbol.asyncDispose]?.() ; log.push((await it.next()).done); })();
        "##,
        expected: "1 cleanup true",
    },
    Case {
        name: "yield_star_async_return",
        source: r##"
            async function* inner() { try { yield 'i1'; yield 'i2'; } finally { log.push('inner fin'); }
                } async function* outer() { try { yield* inner(); } finally { log.push('outer fin'); } }
                (async () => { const it = outer(); log.push((await it.next()).value);
                const r = await it.return('R'); log.push(r.value, r.done); })();
        "##,
        expected: "i1 inner fin outer fin R true",
    },
    Case {
        name: "yield_star_custom_async_iterator",
        source: r##"
            const ai = { [Symbol.asyncIterator]() { let n = 0; return { next(v) { log.push('n:' + v);
                return Promise.resolve(n++ ? { value: 'fin', done: true } : { value: 'one',
                done: false }); }, throw(e) { log.push('t:' + e); return { value: 'thrown',
                done: true }; }, return(v) { log.push('r:' + v); return { value: 'closed', done: true };
                } }; } };
            (async () => { async function* g() { const r = yield* ai; log.push('r=' + r); yield 'more';
                } let it = g(); log.push((await it.next('a')).value, (await it.next('b')).value);
                it = g(); await it.next(); log.push((await it.throw('E')).value); it = g();
                await it.next(); const r = await it.return('Q'); log.push(r.value, r.done); })();
        "##,
        expected: "n:undefined n:b r=fin one more n:undefined t:E r=thrown more n:undefined r:Q closed true",
    },
    Case {
        name: "array_from_async",
        source: r##"
            Array.fromAsync([Promise.resolve(1), 2]).then(v => log.push(v)); (async () => {
                log.push(await Array.fromAsync((async function* () { yield 3; yield 4; })(),
                x => x * 2)); })();
        "##,
        expected: "1,2 6,8",
    },
    Case {
        name: "empty_async_generator_bodies",
        source: r##"
            const show = l => r => log.push(l + r.value + r.done), it = (async function* () {})();
                it.next().then(show('a')); it.next().then(show('b')); it.return(4).then(show('c'));
                (async function* (a, b) {})(1).return(5).then(show('d'));
                it.throw(6).catch(e => log.push('e' + e)); (async function* (x = 7) { return x;
                })().next().then(show('f'));
        "##,
        expected: "aundefinedtrue bundefinedtrue c4true e6 d5true f7true",
    },
    Case {
        name: "awaited_proxy_is_asked_for_then_only",
        source: r##"
            (async () => { const gets = [];
                const v = await new Proxy({}, { get(t, k) {
                    gets.push(String(k)); return k === "then" ? (r) => r("handler") : undefined;
                } });
                log.push(v, gets.length, gets.join()); })();
        "##,
        expected: "handler 1 then",
    },
    Case {
        name: "throwing_get_trap_is_caught_at_the_await",
        source: r##"
            (async () => {
                const trapped = new Proxy({}, { get(t, k) { throw new RangeError(String(k)); } });
                try { await trapped; log.push('no'); } catch (e) { log.push(e.name, e.message); }
                return 'on'; })().then(v => log.push(v), e => log.push('rejected ' + e));
        "##,
        expected: "RangeError then on",
    },
];
