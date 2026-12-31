// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Combinators over odd iterables, thenables and patched prototypes.
//! The expected text of every row is what V8 13.6 logs for the same source.

use super::Case;

pub(super) const CASES: &[Case] = &[
    Case {
        name: "iterables",
        source: r##"
            const iter = (...v) => ({ [Symbol.iterator]() { let i = 0; return { next() {
                log.push('next'); return i < v.length ? { value: v[i++], done: false } : {
                value: 'ignored', done: true }; }, return() { log.push('return'); return {}; } }; } });
            Promise.all(iter(1, 2)).then(v => log.push('all' + v));
                Promise.all('ab').then(v => log.push(v)); Promise.all(new Set([3, 3,
                4])).then(v => log.push(v)); Promise.all((function* () { yield 5;
                yield Promise.resolve(6); })()).then(v => log.push(v));
        "##,
        expected: "next next next all1,2 a,b 3,4 5,6",
    },
    Case {
        name: "not_iterable",
        source: r##"
            for (const x of [undefined, null, 1, {}, { [Symbol.iterator]: 1 }, { [Symbol.iterator]() {
                return 1; } }, { [Symbol.iterator]() { return {}; } }]) for (const m of ['all',
                'race']) Promise[m](x).then(() => log.push('no'), e => log.push(e.name));
        "##,
        expected: "TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError",
    },
    Case {
        name: "iterator_failures",
        source: r##"
            const make = o => ({ [Symbol.iterator]() { return { return() { log.push('closed');
                return {}; }, ...o }; } }); const show = l => e => log.push(l + ':' + (e.name || e));
            Promise.all(make({ next() { throw 'nx'; } })).catch(show('next')); Promise.all(make({
                next() { return 1; } })).catch(show('prim')); Promise.all(make({ next() { return {
                get done() { throw 'dn'; } }; } })).catch(show('done')); Promise.all(make({ next() {
                return { get value() { throw 'vl'; }, done: false }; } })).catch(show('value'));
        "##,
        expected: "next:nx prim:TypeError done:dn value:vl",
    },
    Case {
        name: "iterator_closed_when_resolve_fails",
        source: r##"
            const iter = () => { let n = 0; return { [Symbol.iterator]() { return { next() {
                return n++ < 3 ? { value: n, done: false } : { done: true }; }, return() {
                log.push('closed'); throw 'ignored'; } }; } }; };
            class A extends Promise { static resolve(v) { if (v === 2) throw 'rs';
                return super.resolve(v); } } A.all(iter()).catch(e => log.push(e));
            class B extends Promise { static resolve(v) { return v === 2 ? { then: 1 }
                : super.resolve(v); } } B.race(iter()).catch(e => log.push(e.name));
            class C extends Promise { static resolve(v) { return { then() { throw 'th'; } }; } }
                C.allSettled(iter()).catch(e => log.push(e));
            class D extends Promise {} D.resolve = 1; D.any(iter()).catch(e => log.push(e.name));
                class E extends Promise { static get resolve() { log.push('get'); return super.resolve;
                } } E.all([1, 2, 3]);
        "##,
        expected: "closed closed closed get rs TypeError th TypeError",
    },
    Case {
        name: "thenables_called_twice",
        source: r##"
            const twice = v => ({ then(a, b) { a(v); a('again'); b('late'); } });
                class P extends Promise { static resolve(v) { return v; } }
            P.all([twice(1), twice(2)]).then(v => log.push('all' + v), e => log.push('late?' + e));
                P.allSettled([twice(1), { then(a, b) { b(2); a(3); }
                }]).then(v => log.push(JSON.stringify(v))); P.any([{ then(a, b) { b(1); b(2); } }, {
                then(a, b) { b(3); } }]).catch(e => log.push(e.errors.join('/')));
                P.race([twice(9)]).then(v => log.push(v));
        "##,
        expected: "late?late [{\"status\":\"fulfilled\",\"value\":1},{\"status\":\"rejected\",\"reason\":2}] 1/3 9",
    },
    Case {
        name: "synchronous_thenables_before_end",
        source: r##"
            class P extends Promise { static resolve(v) { return v; } } const now = v => ({ then(a) {
                a(v); } }); P.all([now(1), now(2), now(3)]).then(v => log.push(v.length + ':' + v));
                P.all([]).then(v => log.push(v.length)); Promise.all([1, ,
                3]).then(v => log.push(v.map(String)));
        "##,
        expected: "3:1,2,3 0 1,undefined,3",
    },
    Case {
        name: "order_of_results",
        source: r##"
            const later = (v, n) => n ? Promise.resolve().then(() => later(v, n - 1)) : v;
                Promise.all([later('a', 3), later('b', 1), 'c']).then(v => log.push(v));
                Promise.race([later('s', 3), later('q', 1)]).then(v => log.push(v));
                Promise.any([Promise.reject(1), later('n', 2)]).then(v => log.push(v));
                Promise.allSettled([later('z', 1),
                Promise.reject('y')]).then(v => log.push(v[0].value + v[1].reason));
        "##,
        expected: "q zy n a,b,c",
    },
    Case {
        name: "race_never_settles",
        source: r##"
            let hit = 0; Promise.race([]).then(() => hit++, () => hit++);
                Promise.resolve().then(() => {}).then(() => {}).then(() => log.push('hit' + hit));
        "##,
        expected: "hit0",
    },
    Case {
        name: "resolve_looked_up_once",
        source: r##"
            let n = 0; const orig = Promise.resolve; Object.defineProperty(Promise, 'resolve', {
                configurable: true, get() { n++; return function (v) { log.push('r' + v);
                return orig.call(this, v); }; } }); Promise.all([1,
                2]).then(() => log.push('gets' + n));
        "##,
        expected: "r1 r2 gets1",
    },
    Case {
        name: "then_patched_during_all",
        source: r##"
            const then = Promise.prototype.then; Promise.prototype.then = function (a, b) {
                log.push(typeof a + typeof b); return then.call(this, a, b); }; Promise.all([1, 2]);
                Promise.any([1]); Promise.prototype.then = then;
        "##,
        expected: "functionfunction functionfunction functionfunction",
    },
    Case {
        name: "array_iteration_patched",
        source: r##"
            const next = Object.getPrototypeOf([][Symbol.iterator]()).next;
                Object.getPrototypeOf([][Symbol.iterator]()).next = function () { log.push('n');
                return next.call(this); }; Promise.all([1, 2]).then(v => { log.push(v.length); });
        "##,
        expected: "n n n 2",
    },
    Case {
        name: "array_grows_while_iterating",
        source: r##"
            class P extends Promise { static resolve(v) { if (v === 1) a.push(3);
                return super.resolve(v); } } const a = [1, 2]; P.all(a).then(v => log.push(v));
        "##,
        expected: "1,2,3",
    },
];
