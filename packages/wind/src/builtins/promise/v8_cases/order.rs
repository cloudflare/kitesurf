// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Microtask order: every reaction, thenable job and await must land in the turn V8 gives it.
//! The expected text of every row is what V8 13.6 logs for the same source.

use super::Case;

pub(super) const CASES: &[Case] = &[
    Case {
        name: "mixed_chains",
        source: r##"
            Promise.resolve().then(() => log.push('a1')).then(() => log.push('a2')).then(() => log.push('a3'));
            queueMicrotask(() => { log.push('q1'); queueMicrotask(() => log.push('q2')); });
            new Promise(r => { log.push('sync'); r();
                }).then(() => log.push('b1')).then(() => log.push('b2'));
            log.push('end');
        "##,
        expected: "sync end a1 q1 b1 a2 q2 b2 a3",
    },
    Case {
        name: "resolve_with_native_promise",
        source: r##"
            new Promise(r => r(Promise.resolve('v'))).then(v => log.push('nested:' + v));
            let p = Promise.resolve(); for (let i = 1; i <= 5; i++) p = p.then(() => log.push(i));
        "##,
        expected: "1 2 nested:v 3 4 5",
    },
    Case {
        name: "then_returns_promise",
        source: r##"
            Promise.resolve().then(() => Promise.resolve('x')).then(v => log.push(v));
            let p = Promise.resolve(); for (let i = 1; i <= 6; i++) p = p.then(() => log.push(i));
        "##,
        expected: "1 2 3 x 4 5 6",
    },
    Case {
        name: "then_returns_thenable",
        source: r##"
            Promise.resolve().then(() => ({ then(r) { log.push('then'); r('x'); }
                })).then(v => log.push(v));
            let p = Promise.resolve(); for (let i = 1; i <= 5; i++) p = p.then(() => log.push(i));
        "##,
        expected: "1 then 2 x 3 4 5",
    },
    Case {
        name: "await_native_one_tick",
        source: r##"
            (async () => { log.push('s'); await Promise.resolve(); log.push('w1');
                await Promise.resolve(); log.push('w2'); })();
            let p = Promise.resolve(); for (let i = 1; i <= 3; i++) p = p.then(() => log.push(i));
        "##,
        expected: "s w1 1 w2 2 3",
    },
    Case {
        name: "await_primitive_one_tick",
        source: r##"
            (async () => { await 1; log.push('w1'); await undefined; log.push('w2'); })();
            let p = Promise.resolve(); for (let i = 1; i <= 3; i++) p = p.then(() => log.push(i));
        "##,
        expected: "w1 1 w2 2 3",
    },
    Case {
        name: "await_thenable",
        source: r##"
            (async () => { log.push('got:' + await { then(r) { log.push('then'); r(7); } }); })();
            let p = Promise.resolve(); for (let i = 1; i <= 4; i++) p = p.then(() => log.push(i));
        "##,
        expected: "then 1 got:7 2 3 4",
    },
    Case {
        name: "await_subclass",
        source: r##"
            class P extends Promise {}
            (async () => { await P.resolve(1); log.push('sub'); })();
            let p = Promise.resolve(); for (let i = 1; i <= 5; i++) p = p.then(() => log.push(i));
        "##,
        expected: "1 2 sub 3 4 5",
    },
    Case {
        name: "async_return_value_and_promise",
        source: r##"
            (async () => 1)().then(() => log.push('value'));
            (async () => Promise.resolve(1))().then(() => log.push('promise'));
            (async () => await Promise.resolve(1))().then(() => log.push('awaited'));
            (async () => ({ then(r) { r(); } }))().then(() => log.push('thenable'));
            let p = Promise.resolve(); for (let i = 1; i <= 5; i++) p = p.then(() => log.push(i));
        "##,
        expected: "value 1 awaited thenable 2 promise 3 4 5",
    },
    Case {
        name: "nested_async_calls",
        source: r##"
            async function a() { log.push('a0'); await b(); log.push('a1'); await c(); log.push('a2');
                return 'A'; }
            async function b() { log.push('b0'); await null; log.push('b1'); }
            async function c() { log.push('c0'); try { await Promise.reject('no'); } catch (e) {
                log.push('c:' + e); } finally { await 0; log.push('cf'); } }
            a().then(v => log.push(v));
            let p = Promise.resolve(); for (let i = 1; i <= 9; i++) p = p.then(() => log.push(i));
            log.push('main');
        "##,
        expected: "a0 b0 main b1 1 a1 c0 2 c:no 3 cf 4 a2 5 A 6 7 8 9",
    },
    Case {
        name: "rejection_propagates",
        source: r##"
            Promise.reject('r').then(() => log.push('no')).then(null, e => { log.push('c1:' + e);
                throw 'again'; }).catch(e => log.push('c2:' + e)).then(() => log.push('done'));
            let p = Promise.resolve(); for (let i = 1; i <= 5; i++) p = p.then(() => log.push(i));
        "##,
        expected: "1 c1:r 2 c2:again 3 done 4 5",
    },
    Case {
        name: "finally_ticks",
        source: r##"
            Promise.resolve('v').finally(() => { log.push('f'); return 'ignored';
                }).then(v => log.push(v));
            Promise.reject('e').finally(() => { log.push('g'); }).catch(e => log.push(e));
            Promise.resolve('w').finally(() => { throw 'over'; }).catch(e => log.push(e));
            let p = Promise.resolve(); for (let i = 1; i <= 7; i++) p = p.then(() => log.push(i));
        "##,
        expected: "f g 1 over 2 3 v e 4 5 6 7",
    },
    Case {
        name: "combinator_ticks",
        source: r##"
            Promise.all([1, Promise.resolve(2)]).then(v => log.push('all:' + v));
            Promise.all([]).then(v => log.push('empty:' + v.length));
            Promise.race([1, 2]).then(v => log.push('race:' + v));
            Promise.any([Promise.reject(1), 2]).then(v => log.push('any:' + v));
            Promise.allSettled([Promise.reject(1),
                2]).then(v => log.push('settled:' + v.map(x => x.status)));
            Promise.any([]).catch(e => log.push('none:' + e.errors.length));
            let p = Promise.resolve(); for (let i = 1; i <= 5; i++) p = p.then(() => log.push(i));
        "##,
        expected: "empty:0 none:0 1 all:1,2 race:1 any:2 settled:rejected,fulfilled 2 3 4 5",
    },
    Case {
        name: "many_reactions_in_order",
        source: r##"
            let go; const p = new Promise(r => { go = r; });
            p.then(() => log.push(1)); p.then(() => log.push(2)); (async () => { await p; log.push(3);
                })(); p.then(() => log.push(4));
            queueMicrotask(() => log.push('q')); go(); queueMicrotask(() => log.push('z'));
        "##,
        expected: "q 1 2 3 4 z",
    },
    Case {
        name: "resolve_called_twice",
        source: r##"
            new Promise((res, rej) => { res(1); res(2); rej(3); }).then(v => log.push(v),
                e => log.push('e' + e));
            new Promise((res, rej) => { res({ then(a, b) { a(4); a(5); b(6); throw 7; } }); rej(8);
                }).then(v => log.push(v), e => log.push('e' + e));
            new Promise((res, rej) => { res({ then(a, b) { b(9); a(10); } }); }).then(v => log.push(v),
                e => log.push('e' + e));
            new Promise((res, rej) => { res({ then() { throw 11; } }); }).then(v => log.push(v),
                e => log.push('e' + e));
            new Promise((res, rej) => { res({ get then() { throw 12; } }); }).then(v => log.push(v),
                e => log.push('e' + e));
            new Promise((res, rej) => { res(13); throw 14; }).then(v => log.push(v),
                e => log.push('e' + e));
            new Promise((res, rej) => { throw 15; }).then(v => log.push(v), e => log.push('e' + e));
        "##,
        expected: "1 e12 13 e15 4 e9 e11",
    },
    Case {
        name: "self_resolution",
        source: r##"
            let go; const p = new Promise(r => { go = r; }); go(p);
            p.catch(e => log.push(e.name, e.message.startsWith('Chaining cycle detected for promise')));
            const q = Promise.resolve().then(() => q); q.catch(e => log.push(e.name));
        "##,
        expected: "TypeError true TypeError",
    },
    Case {
        name: "async_generator_queue",
        source: r##"
            async function* g() { log.push('start'); const a = yield 1; log.push('a:' + a); try {
                yield Promise.resolve(2); } finally { log.push('fin'); await 0; log.push('fin2'); } }
            const it = g(); const show = n => r => log.push(n + ':' + r.value + ':' + r.done);
            it.next('x').then(show('n1')); it.next('y').then(show('n2'));
                it.return('R').then(show('r')); it.next().then(show('n3')); log.push('main');
            let p = Promise.resolve(); for (let i = 1; i <= 12; i++) p = p.then(() => log.push(i));
        "##,
        expected: "start main a:y 1 n1:1:false 2 n2:2:false fin 3 fin2 4 r:R:true n3:undefined:true 5 6 7 8 9 10 11 12",
    },
    Case {
        name: "async_generator_throw_and_return",
        source: r##"
            async function* g() { try { yield 1; } catch (e) { log.push('c:' + e); yield 'after'; }
                return Promise.resolve('end'); }
            const it = g(); const show = n => r => log.push(n + ':' + r.value + ':' + r.done),
                bad = n => e => log.push(n + '!' + e);
            it.next().then(show('a')); it.throw('T').then(show('b')); it.next().then(show('c'));
                it.throw('U').then(show('d'), bad('d')); it.return(Promise.reject('V')).then(show('e'),
                bad('e')); it.next().then(show('f'));
            let p = Promise.resolve(); for (let i = 1; i <= 12; i++) p = p.then(() => log.push(i));
        "##,
        expected: "c:T 1 a:1:false 2 b:after:false 3 c:end:true d!U 4 e!V f:undefined:true 5 6 7 8 9 10 11 12",
    },
    Case {
        name: "async_generator_before_start",
        source: r##"
            async function* g() { log.push('ran'); yield 1; }
            const show = n => r => log.push(n + ':' + r.value + ':' + r.done),
                bad = n => e => log.push(n + '!' + e);
            const a = g(); a.return('x').then(show('r')); a.next().then(show('n'));
            const b = g(); b.throw('y').then(show('t'), bad('t')); b.next().then(show('n2'));
            const c = g(); c.return({ get then() { throw 'boom'; } }).then(show('g'), bad('g'));
                c.next().then(show('n3'));
            let p = Promise.resolve(); for (let i = 1; i <= 6; i++) p = p.then(() => log.push(i));
        "##,
        expected: "t!y n2:undefined:true 1 r:x:true n:undefined:true g!boom n3:undefined:true 2 3 4 5 6",
    },
    Case {
        name: "async_generator_yield_rejection",
        source: r##"
            async function* g() { try { yield Promise.reject('r'); } catch (e) { log.push('in:' + e); }
                yield* [Promise.resolve('d1'), 'd2']; yield* inner(); throw 'last'; }
            async function* inner() { const v = yield 'i1'; log.push('v:' + v); return 'ir'; }
            (async () => { const it = g(); try { for (let i = 0; i < 9; i++) {
                const r = await it.next('s' + i); log.push(r.value + ':' + r.done); } } catch (e) {
                log.push('out:' + e); } const r = await it.next(); log.push(r.value + ':' + r.done);
                })();
            let p = Promise.resolve(); for (let i = 1; i <= 24; i++) p = p.then(() => log.push(i));
        "##,
        expected: "in:r 1 2 3 d1:false 4 5 6 d2:false 7 8 9 10 11 i1:false v:s3 12 13 14 out:last 15 undefined:true 16 17 18 19 20 21 22 23 24",
    },
    Case {
        name: "for_await_forms",
        source: r##"
            async function* g() { yield 'g1'; yield 'g2'; }
            (async () => { for await (const v of ['s1', Promise.resolve('s2')]) log.push(v);
                for await (const v of g()) log.push(v); for await (const v of g()) { log.push('b' + v);
                break; } log.push('over'); })();
            let p = Promise.resolve(); for (let i = 1; i <= 24; i++) p = p.then(() => log.push(i));
        "##,
        expected: "1 s1 2 3 s2 4 5 6 7 g1 8 9 g2 10 11 12 bg1 13 14 over 15 16 17 18 19 20 21 22 23 24",
    },
    Case {
        name: "await_constructor_getter",
        source: r##"
            const p = Promise.resolve(1); Object.defineProperty(p, 'constructor', { get() {
                log.push('ctor'); throw 'cx'; } });
            (async () => { try { await p; log.push('no'); } catch (e) { log.push('caught:' + e); }
                return 'ret'; })().then(v => log.push(v), e => log.push('rej:' + e));
        "##,
        expected: "ctor caught:cx ret",
    },
    Case {
        name: "await_patched_then_is_ignored",
        source: r##"
            const p = Promise.resolve(1); p.then = function () { log.push('own'); };
            Promise.prototype.then = (then => function (...a) { log.push('proto');
                return then.apply(this, a); })(Promise.prototype.then);
            (async () => { log.push('v' + await p); log.push('w' + await Promise.resolve(2)); })();
        "##,
        expected: "v1 w2",
    },
    Case {
        name: "patched_then_seen_by_resolution",
        source: r##"
            const then = Promise.prototype.then;
            Promise.prototype.then = function (a, b) { log.push('proto'); return then.call(this, a, b);
                };
            new Promise(r => r(Promise.resolve('in')));
            (async () => Promise.resolve('in2'))();
            Promise.resolve(1).catch(() => {}); Promise.resolve(1).finally(() => {}); Promise.all([1]);
        "##,
        expected: "proto proto proto proto proto proto proto",
    },
    Case {
        name: "generator_prototype_is_not_consulted",
        source: r##"
            const GP = Object.getPrototypeOf(function* () {}).prototype;
            GP.next = GP.throw = GP.return = () => { log.push('hijack'); return { done: true }; };
            (async () => { try { await 1; log.push('ok'); await Promise.reject('e'); } catch (e) {
                log.push(e); } })();
            async function* ag() { yield 5; } ag().next().then(r => log.push(r.value));
        "##,
        expected: "ok e 5",
    },
    Case {
        name: "parameter_errors_reject",
        source: r##"
            async function f(a = (() => { throw 'param'; })()) { log.push('no'); }
            f().catch(e => log.push(e)); (async ({ x }) => x)(null).catch(e => log.push(e.name));
                log.push('sync');
        "##,
        expected: "sync param TypeError",
    },
    Case {
        name: "arguments_and_this",
        source: r##"
            const o = { async m(a, ...r) { await 0; return [this === o, a, r.length,
                arguments.length].join(); } };
            o.m(1, 2, 3).then(v => log.push(v)); (async function () { 'use strict'; await 0;
                log.push(this === undefined); })();
            (async () => { const a = await (async x => { await 0; return x * 2; })(21); log.push(a);
                })();
        "##,
        expected: "true true,1,2,3 42",
    },
    Case {
        name: "await_operand_order",
        source: r##"
            async function f() { return [await g(1), await g(2)].join() + (await g(3)); }
                async function g(n) { log.push('g' + n); await 0; return n; }
            f().then(v => log.push(v)); let i = 0; (async () => { i += await 5; log.push('i' + i); })();
                i = 10;
        "##,
        expected: "g1 i5 g2 g3 1,23",
    },
    Case {
        name: "many_awaits_on_one_promise",
        source: r##"
            let go; const p = new Promise(r => { go = r; }); for (let i = 0; i < 4; i++) (async () => {
                log.push(i + await p); await p; log.push('again' + i); })();
                p.then(() => log.push('t')); go('!');
                Promise.resolve().then(() => log.push('x')).then(() => log.push('y'));
        "##,
        expected: "0! 1! 2! 3! t x again0 again1 again2 again3 y",
    },
    Case {
        name: "async_generator_requests_during_run",
        source: r##"
            const it = (async function* () { log.push('in');
                it.next().then(r => log.push('b' + r.value));
                it.return('z').then(r => log.push('c' + r.value + r.done)); yield 1; log.push('mid');
                yield 2; log.push('never'); })(); it.next().then(r => log.push('a' + r.value));
                log.push('out');
        "##,
        expected: "in out mid a1 b2 cztrue",
    },
];
