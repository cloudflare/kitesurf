// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Subclasses, species and capabilities that the page constructs.
//! The expected text of every row is what V8 13.6 logs for the same source.

use super::Case;

pub(super) const CASES: &[Case] = &[
    Case {
        name: "subclass_chain",
        source: r##"
            class P extends Promise { constructor(ex) { super(ex); log.push('new'); }
                static get [Symbol.species]() { log.push('species'); return this; } }
            const p = new P(r => r(1)); const q = p.then(v => log.push('v' + v));
                log.push(q instanceof P, q.constructor === P);
            log.push(p.catch(() => {}) instanceof P, p.finally(() => {}) instanceof P,
                P.resolve(p) === p, Promise.resolve(p) === p,
                P.resolve(Promise.resolve(1)) instanceof P, P.all([]) instanceof P,
                P.reject(1).catch(() => {}) instanceof P);
        "##,
        expected: "new species new true true species new species species new new new new species new true true true false true true true v1 new species new species new species new",
    },
    Case {
        name: "species_variants",
        source: r##"
            const run = (label, species) => { const p = Promise.resolve(1);
                p.constructor = species === 'none' ? undefined : { [Symbol.species]: species }; try {
                const r = p.then(() => {}); log.push(label, r instanceof Promise,
                r.constructor === Promise); } catch (e) { log.push(label, e.name); } };
            run('undefined', undefined); run('null', null); run('number', 1); run('arrow', () => {});
                run('none', 'none'); run('Promise', Promise);
            class S extends Promise {} run('S', S); const p = Promise.resolve(1); p.constructor = 5;
                try { p.then(); } catch (e) { log.push(e.name); }
        "##,
        expected: "undefined true true null true true number TypeError arrow TypeError none true true Promise true true S true false TypeError",
    },
    Case {
        name: "species_redefined_on_promise",
        source: r##"
            class S extends Promise {} Object.defineProperty(Promise, Symbol.species, { value: S,
                configurable: true });
            log.push(Promise.resolve().then() instanceof S, (async () => {})() instanceof S,
                (async () => {})().then() instanceof S, new Promise(() => {}) instanceof S);
        "##,
        expected: "true false true false",
    },
    Case {
        name: "constructor_redefined_on_prototype",
        source: r##"
            class S extends Promise {} Promise.prototype.constructor = S;
                log.push(Promise.resolve().then() instanceof S,
                Promise.resolve(Promise.resolve(1)) instanceof S);
            const p = Promise.resolve(3); log.push(Promise.resolve(p) === p, S.resolve(p) === p);
                (async () => { log.push('aw' + await p); })();
                Promise.resolve().then(() => log.push(1)).then(() => log.push(2)).then(() => log.push(3)).then(() => log.push(4));
        "##,
        expected: "true false false true 1 2 aw3 3 4",
    },
    Case {
        name: "custom_capability",
        source: r##"
            function C(ex) { log.push('C'); ex(v => log.push('res:' + v), e => log.push('rej:' + e));
                this.tag = 'c'; }
            C.resolve = Promise.resolve; log.push(Promise.resolve.call(C, 1).tag, Promise.reject.call(C,
                2).tag, Promise.try.call(C, () => 3).tag, Promise.withResolvers.call(C).promise.tag);
            const p = Promise.resolve(4); p.constructor = { [Symbol.species]: C };
                log.push(p.then(v => v + 1).tag); log.push(p.then(() => { throw 'th'; }).tag);
        "##,
        expected: "C res:1 C rej:2 C res:3 C c c c c C c C c res:5 rej:th",
    },
    Case {
        name: "capability_misuse",
        source: r##"
            const t = (l, C) => { try { Promise.resolve.call(C, 1); log.push(l + ':ok'); } catch (e) {
                log.push(l + ':' + e.name); } };
            t('never', function (ex) {}); t('twice', function (ex) { ex(() => {}, () => {});
                ex(() => {}, () => {}); }); t('undefinedfirst', function (ex) { ex(); ex(() => {},
                () => {}); }); t('onlyresolve', function (ex) { ex(() => {}); }); t('half',
                function (ex) { ex(undefined, () => {}); ex(() => {}, () => {}); }); t('throws',
                function () { throw new RangeError('x'); }); t('notfn', function (ex) { ex(1, 2); });
        "##,
        expected: "never:TypeError twice:TypeError undefinedfirst:ok onlyresolve:TypeError half:TypeError throws:RangeError notfn:TypeError",
    },
    Case {
        name: "throwing_capability_functions",
        source: r##"
            function C(ex) { ex(() => { log.push('res'); throw 'rt'; }, e => { log.push('rej:' + e); });
                } const p = Promise.resolve(1); p.constructor = { [Symbol.species]: C }; p.then();
                p.then(() => 2);
        "##,
        expected: "res rej:rt res rej:rt",
    },
    Case {
        name: "promise_from_primitive_constructor_check",
        source: r##"
            const p = Promise.resolve(1); Object.defineProperty(p, 'constructor', { get() {
                log.push('get'); return Promise; } }); log.push(Promise.resolve(p) === p);
                p.then(() => {}); Promise.resolve().then(() => p);
        "##,
        expected: "get true get get",
    },
    Case {
        name: "instance_then_override",
        source: r##"
            class P extends Promise { then(a, b) { log.push('then'); return super.then(a, b); } }
            Promise.resolve(P.resolve(1)).then(v => log.push(v)); (async () => {
                log.push('aw' + await P.resolve(2)); })(); P.resolve(3).catch(() => {});
                P.resolve(4).finally(() => {}); new Promise(r => r(P.resolve(5)));
        "##,
        expected: "then then then then then then then 1 aw2",
    },
    Case {
        name: "frozen_and_extended_promises",
        source: r##"
            const p = Object.freeze(Promise.resolve(1)); p.then(v => log.push('frozen' + v));
                const q = Promise.resolve(2); q.extra = 9; q.then(v => log.push(v, q.extra,
                Object.keys(q).join()));
            let go; const r = Object.freeze(new Promise(x => { go = x; })); go(3);
                r.then(v => log.push(v)); Object.setPrototypeOf(q, null); Promise.prototype.then.call(q,
                v => log.push('null' + v));
        "##,
        expected: "frozen1 2 9 extra 3 null2",
    },
    Case {
        name: "then_on_proxy_and_inheriting",
        source: r##"
            for (const o of [new Proxy(Promise.resolve(1), {}), Object.create(Promise.resolve(1)),
                Object.create(Promise.prototype)]) try { Promise.prototype.then.call(o, () => {});
                log.push('ok'); } catch (e) { log.push(e.name); }
        "##,
        expected: "TypeError TypeError TypeError",
    },
    Case {
        name: "callable_proxies_and_bound_handlers",
        source: r##"
            Promise.resolve(1).then(new Proxy(v => { log.push('p' + v); return 2; }, {})).then(((a,
                b) => log.push(a + ':' + b)).bind(null, 'b')).then(5,
                6).then(() => log.push('through'));
        "##,
        expected: "p1 b:2 through",
    },
    Case {
        name: "finally_details",
        source: r##"
            const C = class extends Promise {}; const p = C.resolve(1);
                p.finally(5).then(v => log.push(v)); p.finally(function () { log.push(arguments.length);
                return { then(r) { log.push('waited'); r('x'); } }; }).then(v => log.push(v));
                Promise.prototype.finally.call({ then(a, b) { log.push(typeof a, typeof b, a === b);
                return 'R'; } }, null) === 'R' && log.push('R');
            log.push(Promise.prototype.finally.call({ then(a, b) { return a.length + b.length; } },
                () => {})); Promise.prototype.catch.call({ then(...a) { log.push(a.length, a[0], a[1]);
                } }, 7);
        "##,
        expected: "object object true R 2 2  7 0 1 waited 1",
    },
    Case {
        name: "protocol_changes_after_use",
        source: r##"
            class S extends Promise {} const p = Promise.resolve(1), use = () => { p.then(() => {});
                return p.then() instanceof S; }; use(); use(); const proto = Promise.prototype,
                then = proto.then, assign = (o, k, v) => { o[k] = v; }; assign({ then: 0 }, 'then', 1);
                assign(proto, 'then', then);
            assign(proto, 'then', function (...a) { log.push('t'); return then.apply(this, a); });
                p.catch(() => {}); new Promise(r => r(p)); assign(proto, 'then', then);
                p.catch(() => {});
            assign(proto, 'constructor', S); log.push(use()); assign(proto, 'constructor', Promise);
                log.push(use()); Object.defineProperty(proto, 'constructor', { get() { log.push('g');
                return S; }, configurable: true }); log.push(p.then() instanceof S);
                delete proto.constructor; log.push(use(), p.then() instanceof Promise);
                Object.defineProperty(proto, 'constructor', { value: Promise, writable: true,
                configurable: true });
            const species = Object.getOwnPropertyDescriptor(Promise, Symbol.species);
                Object.defineProperty(Promise, Symbol.species, { get() { log.push('s'); return S; },
                configurable: true }); log.push(p.then() instanceof S); delete Promise[Symbol.species];
                log.push(use()); Object.defineProperty(Promise, Symbol.species, species);
                log.push(use());
        "##,
        expected: "t true false g true false true s true false false t",
    },
    Case {
        name: "promise_prototype_replaced_on_instance",
        source: r##"
            class S extends Promise {} const p = Promise.resolve(1); p.then(() => {});
                Object.setPrototypeOf(p, S.prototype); log.push(p.then() instanceof S,
                Promise.resolve(p) === p, S.resolve(p) === p); const q = Promise.resolve(2);
                Object.setPrototypeOf(q, {}); try { q.then(); } catch (e) { log.push(e.name); }
                (async () => log.push('aw' + await q))();
        "##,
        expected: "true false true TypeError aw[object Object]",
    },
];
