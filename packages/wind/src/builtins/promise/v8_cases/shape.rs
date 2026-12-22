// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a page can observe on the functions and objects themselves.
//! The expected text of every row is what V8 13.6 logs for the same source.

use super::Case;

pub(super) const CASES: &[Case] = &[
    Case {
        name: "statics_descriptors",
        source: r##"
            const d = (o, k) => { const x = Object.getOwnPropertyDescriptor(o, k);
                return x.get ? ['get', x.get.name, x.get.length, x.set, +x.enumerable,
                +x.configurable].join() : [typeof x.value === 'function' ? x.value.name + '/' + x.value.length : String(x.value), +x.writable, +x.enumerable, +x.configurable].join(); };
            for (const k of ['length', 'name', 'prototype', 'all', 'allSettled', 'any', 'race',
                'resolve', 'reject', 'withResolvers', 'try',
                Symbol.species]) log.push(String(k) + '=' + d(Promise, k));
        "##,
        expected: "length=1,0,0,1 name=Promise,0,0,1 prototype=[object Promise],0,0,0 all=all/1,1,0,1 allSettled=allSettled/1,1,0,1 any=any/1,1,0,1 race=race/1,1,0,1 resolve=resolve/1,1,0,1 reject=reject/1,1,0,1 withResolvers=withResolvers/0,1,0,1 try=try/1,1,0,1 Symbol(Symbol.species)=get,get [Symbol.species],0,,0,1",
    },
    Case {
        name: "prototype_descriptors",
        source: r##"
            const d = (o, k) => { const x = Object.getOwnPropertyDescriptor(o, k);
                return [typeof x.value === 'function' ? x.value.name + '/' + x.value.length : String(x.value), +x.writable, +x.enumerable, +x.configurable].join(); };
            log.push(Reflect.ownKeys(Promise.prototype).map(String).join());
            for (const k of Reflect.ownKeys(Promise.prototype)) log.push(d(Promise.prototype, k));
        "##,
        expected: "constructor,then,catch,finally,Symbol(Symbol.toStringTag) Promise/1,1,0,1 then/2,1,0,1 catch/1,1,0,1 finally/1,1,0,1 Promise,0,0,1",
    },
    Case {
        name: "methods_are_plain_builtins",
        source: r##"
            for (const f of [Promise.all, Promise.resolve, Promise.reject, Promise.withResolvers,
                Promise.try, Promise.prototype.then, Promise.prototype.catch, Promise.prototype.finally,
                Object.getOwnPropertyDescriptor(Promise, Symbol.species).get]) { let e = ''; try {
                new f(() => {}); } catch (x) { e = x.name; } log.push([e,
                Object.getOwnPropertyNames(f).join(), 'prototype' in f,
                Object.getPrototypeOf(f) === Function.prototype,
                /\[native code\]/.test(String(f))].join('|')); }
        "##,
        expected: "TypeError|length,name|false|true|true TypeError|length,name|false|true|true TypeError|length,name|false|true|true TypeError|length,name|false|true|true TypeError|length,name|false|true|true TypeError|length,name|false|true|true TypeError|length,name|false|true|true TypeError|length,name|false|true|true TypeError|length,name|false|true|true",
    },
    Case {
        name: "promises_have_no_own_keys",
        source: r##"
            for (const p of [Promise.resolve(1), Promise.reject(2), new Promise(() => {}),
                Promise.resolve().then(), (async () => {})(), Promise.all([]),
                (async function* () {})().next()]) { p.catch(() => {});
                log.push(Reflect.ownKeys(p).length, Object.isExtensible(p),
                Object.prototype.toString.call(p),
                Object.keys(Object.getOwnPropertyDescriptors(p)).length, JSON.stringify(p)); }
        "##,
        expected: "0 true [object Promise] 0 {} 0 true [object Promise] 0 {} 0 true [object Promise] 0 {} 0 true [object Promise] 0 {} 0 true [object Promise] 0 {} 0 true [object Promise] 0 {} 0 true [object Promise] 0 {}",
    },
    Case {
        name: "resolving_functions",
        source: r##"
            let res, rej; new Promise((a, b) => { res = a; rej = b; });
            for (const f of [res, rej]) { let e = ''; try { new f(); } catch (x) { e = x.name; }
                log.push(Reflect.ownKeys(f).join(), JSON.stringify(Object.getOwnPropertyDescriptors(f)),
                e, 'prototype' in f, Object.getPrototypeOf(f) === Function.prototype, typeof f,
                f() === undefined); }
        "##,
        expected: "length,name {\"length\":{\"value\":1,\"writable\":false,\"enumerable\":false,\"configurable\":true},\"name\":{\"value\":\"\",\"writable\":false,\"enumerable\":false,\"configurable\":true}} TypeError false true function true length,name {\"length\":{\"value\":1,\"writable\":false,\"enumerable\":false,\"configurable\":true},\"name\":{\"value\":\"\",\"writable\":false,\"enumerable\":false,\"configurable\":true}} TypeError false true function true",
    },
    Case {
        name: "capability_functions",
        source: r##"
            function C(ex) { const f = ex; log.push(typeof f, f.length, '[' + f.name + ']',
                Reflect.ownKeys(f).join(), 'prototype' in f); let e = ''; try { new f(); } catch (x) {
                e = x.name; } log.push(e); f(() => {}, () => {}); }
            Promise.resolve.call(C, 1);
        "##,
        expected: "function 2 [] length,name false TypeError",
    },
    Case {
        name: "element_functions",
        source: r##"
            class P extends Promise { then(a, b) { for (const f of [a,
                b]) log.push(typeof f === 'function' ? [f.length, '[' + f.name + ']',
                Reflect.ownKeys(f).join('/'), 'prototype' in f].join() : typeof f); return super.then(a,
                b); } }
            P.all([1]); P.allSettled([1]); P.any([1]); P.race([1]); P.resolve(1).finally(() => {});
        "##,
        expected: "1,[],length/name,false 1,[],length/name,false 1,[],length/name,false 1,[],length/name,false 1,[],length/name,false 1,[],length/name,false 1,[],length/name,false 1,[],length/name,false 1,[],length/name,false 1,[],length/name,false 0,[],length/name,false undefined 1,[],length/name,false 1,[],length/name,false",
    },
    Case {
        name: "call_without_new",
        source: r##"
            for (const f of [() => Promise(() => {}), () => Promise.call({}, () => {}),
                () => new Promise(), () => new Promise({}), () => Promise.resolve.call(undefined),
                () => Promise.resolve.call(1), () => Promise.all.call(undefined, []),
                () => Promise.reject.call(null), () => Promise.withResolvers.call(3),
                () => Promise.prototype.then.call({}), () => Promise.prototype.then.call(1),
                () => Promise.prototype.finally.call(1), () => Promise.prototype.catch.call({}),
                () => Promise.prototype.catch.call(null), () => Promise.resolve.call(() => {}),
                () => Promise.resolve.call(function () {})]) try { f(); log.push('ok'); } catch (e) {
                log.push(e.name); }
        "##,
        expected: "TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError TypeError",
    },
    Case {
        name: "executor_runs_after_prototype_lookup",
        source: r##"
            const nt = new Proxy(function () {}, { get(t, k) { log.push('get ' + String(k));
                return Reflect.get(t, k); } });
            const p = Reflect.construct(Promise, [() => { log.push('ex'); }], nt);
                log.push(Object.getPrototypeOf(p) === nt.prototype, p instanceof Promise);
            try { Reflect.construct(Promise, [1], nt); } catch (e) { log.push(e.name); }
        "##,
        expected: "get prototype ex get prototype true false TypeError",
    },
    Case {
        name: "with_resolvers",
        source: r##"
            const w = Promise.withResolvers(); log.push(Reflect.ownKeys(w).join(),
                JSON.stringify(Object.getOwnPropertyDescriptor(w, 'promise')),
                Object.getPrototypeOf(w) === Object.prototype, w.resolve.length, w.reject.length);
                w.promise.then(v => log.push(v)); w.resolve(5); w.reject(6);
        "##,
        expected: "promise,resolve,reject {\"value\":{},\"writable\":true,\"enumerable\":true,\"configurable\":true} true 1 1 5",
    },
    Case {
        name: "promise_try",
        source: r##"
            Promise.try((a, b) => a + b, 1, 2).then(v => log.push(v)); Promise.try(() => { throw 'x';
                }).catch(e => log.push(e)); Promise.try(1).catch(e => log.push(e.name));
                const p = Promise.resolve(8); Promise.try(() => p).then(v => log.push(v));
                Promise.try(function () { 'use strict'; log.push(this === undefined, arguments.length);
                }, 1, 2, 3, 4, 5, 6, 7, 8, 9);
        "##,
        expected: "true 9 3 x TypeError 8",
    },
    Case {
        name: "promise_try_result_order",
        source: r##"
            Promise.try(() => 1).then(v => log.push(v));
                Promise.resolve().then(() => log.push('t1')).then(() => log.push('t2'));
        "##,
        expected: "1 t1 t2",
    },
    Case {
        name: "result_shapes",
        source: r##"
            Promise.allSettled([1, Promise.reject(2)]).then(v => log.push(JSON.stringify(v),
                Array.isArray(v), Reflect.ownKeys(v[0]).join(), Reflect.ownKeys(v[1]).join(),
                Object.getPrototypeOf(v[0]) === Object.prototype));
            Promise.any([Promise.reject(1),
                Promise.reject(2)]).catch(e => log.push(e.constructor === AggregateError, e.message,
                e.errors.join(), Reflect.ownKeys(e).join(),
                JSON.stringify(Object.getOwnPropertyDescriptor(e, 'errors')), Array.isArray(e.errors),
                Object.prototype.hasOwnProperty.call(e, 'name')));
            (async function* () { yield 1; })().next().then(r => log.push(Reflect.ownKeys(r).join(),
                JSON.stringify(r)));
        "##,
        expected: "[{\"status\":\"fulfilled\",\"value\":1},{\"status\":\"rejected\",\"reason\":2}] true status,value status,reason true true All promises were rejected 1,2 stack,message,errors {\"value\":[1,2],\"writable\":true,\"enumerable\":false,\"configurable\":true} true false value,done {\"value\":1,\"done\":false}",
    },
    Case {
        name: "async_function_shapes",
        source: r##"
            const f = async function name(a, b) {}; log.push(f.name, f.length, 'prototype' in f,
                Object.prototype.toString.call(f)); try { new f(); } catch (e) { log.push(e.name); }
            const g = async function* () {}, it = g(); log.push(Reflect.ownKeys(it).length,
                Object.prototype.toString.call(it), it[Symbol.asyncIterator]() === it,
                Object.getPrototypeOf(it) === g.prototype);
            const AP = Object.getPrototypeOf(Object.getPrototypeOf(it));
                log.push(Reflect.ownKeys(AP).map(String).sort().join()); for (const k of ['next',
                'return', 'throw']) { const x = Object.getOwnPropertyDescriptor(AP, k);
                log.push([x.value.name, x.value.length, +x.writable, +x.enumerable, +x.configurable,
                'prototype' in x.value].join()); }
            for (const bad of [undefined, {}, (function* () {})(),
                g]) AP.next.call(bad).then(() => log.push('no'), e => log.push(e.name)); try {
                Object.getPrototypeOf(function* () {}).prototype.next.call(it); } catch (e) {
                log.push('sync' + e.name); }
        "##,
        expected: "name 2 false [object AsyncFunction] TypeError 0 [object AsyncGenerator] true true Symbol(Symbol.toStringTag),constructor,next,return,throw next,1,1,0,1,false return,1,1,0,1,false throw,1,1,0,1,false syncTypeError TypeError TypeError TypeError TypeError",
    },
];
