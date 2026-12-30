// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Differential tests for flat constructor plans against non-flat reference constructors.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::DefaultHost;
use crate::Engine;
use crate::compiler::bytecode::ChunkFlags;
use crate::error::{ErrorKind, TerminationReason};
use crate::heap::SlabClass;
use crate::value::{ChunkId, ObjectId};
use crate::vm::FUEL_EXHAUSTED_MESSAGE;

use super::super::{CTOR_FLAT_BIT, CTOR_KIND_ERROR, clear_ctor_cache, ctor_cache_slot};

fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn collect_young(engine: &mut Engine) {
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
}

fn collect_full(engine: &mut Engine) {
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
}

fn global_id(engine: &Engine, global_name: &str) -> Option<ObjectId> {
    let vm = &engine.realm().vm;
    let atom = vm.atoms.find(global_name)?;
    vm.global_binding(atom)
        .and_then(|binding| binding.value.as_object())
}

fn has_flat_plan(engine: &Engine, global_name: &str) -> bool {
    let vm = &engine.realm().vm;
    let Some(id) = global_id(engine, global_name) else {
        return false;
    };
    let Some(table) = vm.constructor_shapes.ctor_cache.as_deref() else {
        return false;
    };
    let entry = &table[ctor_cache_slot(id)];
    if entry.callee_code as u32 != id.raw() {
        return false;
    }
    let slot_class = (entry.shape_slot_class >> 32) as u32;
    slot_class & CTOR_FLAT_BIT != 0
}

fn ctor_chunk(engine: &Engine, global_name: &str) -> ChunkId {
    let vm = &engine.realm().vm;
    let id = global_id(engine, global_name).expect(global_name);
    crate::vm::call::closure_parts(vm, id)
        .expect("closure parts")
        .1
}

fn has_not_flat_flag(engine: &Engine, global_name: &str) -> bool {
    let vm = &engine.realm().vm;
    let chunk = ctor_chunk(engine, global_name);
    vm.chunks
        .get(chunk)
        .and_then(|c| c.as_resident())
        .is_some_and(|body| body.flags.has(ChunkFlags::NOT_FLAT_CTOR))
}

fn assert_flat(engine: &Engine, name: &str) {
    if !cfg!(feature = "gc_zeal") {
        assert!(
            has_flat_plan(engine, name),
            "{name} should have a flat plan"
        );
    }
}

fn assert_not_flat(engine: &Engine, name: &str) {
    assert!(
        !has_flat_plan(engine, name),
        "{name} should not have a flat plan"
    );
}

fn cached_ctor_class(engine: &Engine, global_name: &str) -> Option<u8> {
    let vm = &engine.realm().vm;
    let id = global_id(engine, global_name)?;
    let table = vm.constructor_shapes.ctor_cache.as_deref()?;
    let entry = &table[ctor_cache_slot(id)];
    let key = u64::from(id.raw()) | (u64::from(vm.chunks.evictions()) << 32);
    if entry.callee_code != key || entry.gc_count != vm.heap.gc_count() {
        return None;
    }
    let slot_class = (entry.shape_slot_class >> 32) as u32;
    Some(((slot_class >> 24) & 0x7F) as u8)
}

fn define_in_free_slot(
    engine: &mut Engine,
    name: &str,
    expr: &str,
    used: &mut Vec<usize>,
) -> usize {
    run(engine, "globalThis.__keep = []; 0");
    for _ in 0..128 {
        run(
            engine,
            &format!("globalThis.{name} = ({expr}); globalThis.__keep.push(globalThis.{name}); 0"),
        );
        let id = global_id(engine, name).expect(name);
        let slot = ctor_cache_slot(id);
        if !used.contains(&slot) {
            run(engine, "globalThis.__keep = null; 0");
            used.push(slot);
            return slot;
        }
    }
    panic!("failed to allocate {name} in an unused ctor_cache slot");
}

fn object_inline_cap(engine: &mut Engine, expr: &str) -> u8 {
    let id = engine
        .eval_value(expr)
        .expect(expr)
        .as_object()
        .expect("object");
    engine.realm().vm.heap.header(id).inline_cap
}

fn warm_both(engine: &mut Engine, ref_name: &str, flat_name: &str, args: &str) {
    run(
        engine,
        &format!(
            "for (let i = 0; i < 16; i++) {{
                 new {ref_name}({args});
                 new {flat_name}({args});
             }}
             0"
        ),
    );
}

const SNAP: &str = r#"
    function snap(o, C) {
        const d = Object.getOwnPropertyDescriptors(o);
        return JSON.stringify({
            keys: Object.keys(o),
            values: Object.keys(o).map((k) => [
                k, String(o[k]), d[k].writable, d[k].enumerable, d[k].configurable,
            ]),
            proto: Object.getPrototypeOf(o) === C.prototype,
            inst: o instanceof C,
        });
    }
"#;

#[test]
fn flat_ctor_engages_for_1_to_8_fields_and_matches_ordinary() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            r#"
            class C1 {{ constructor(a) {{ this.a = a; }} }}
            class C1Ref {{
                constructor(a) {{
                    if (a === -987654321) {{ this.__nonflat = 1; }}
                    this.a = a;
                }}
            }}
            {SNAP}
            0
        "#
        ),
    );
    warm_both(&mut engine, "C1Ref", "C1", "i");
    assert_flat(&engine, "C1");
    assert_not_flat(&engine, "C1Ref");
    assert_eq!(
        run(
            &mut engine,
            "snap(new C1(3), C1) === snap(new C1Ref(3), C1Ref)"
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            r#"
            function Pair(car, cdr) {{ this.car = car; this.cdr = cdr; }}
            function PairRef(car, cdr) {{
                if (car === -987654321) {{ this.__nonflat = 1; }}
                this.car = car; this.cdr = cdr;
            }}
            {SNAP}
            0
        "#
        ),
    );
    warm_both(&mut engine, "PairRef", "Pair", "i, i + 1");
    assert_flat(&engine, "Pair");
    assert_not_flat(&engine, "PairRef");
    assert_eq!(
        run(
            &mut engine,
            "snap(new Pair('x', 2), Pair) === snap(new PairRef('x', 2), PairRef)"
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            r#"
            function Five(a) {{
                this.n = null; this.t = true; this.f = false; this.s = 7; this.d = 1.5;
            }}
            function FiveRef(a) {{
                if (a === -987654321) {{ this.__nonflat = 1; }}
                this.n = null; this.t = true; this.f = false; this.s = 7; this.d = 1.5;
            }}
            {SNAP}
            0
        "#
        ),
    );
    warm_both(&mut engine, "FiveRef", "Five", "i");
    assert_flat(&engine, "Five");
    assert_not_flat(&engine, "FiveRef");
    assert_eq!(
        run(
            &mut engine,
            "snap(new Five(1), Five) === snap(new FiveRef(1), FiveRef)"
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            r#"
            function Eight(a,b,c,d,e,f,g,h) {{
                this.a=a; this.b=b; this.c=c; this.d=d;
                this.e=e; this.f=f; this.g=g; this.h=h;
            }}
            function EightRef(a,b,c,d,e,f,g,h) {{
                if (a === -987654321) {{ this.__nonflat = 1; }}
                this.a=a; this.b=b; this.c=c; this.d=d;
                this.e=e; this.f=f; this.g=g; this.h=h;
            }}
            {SNAP}
            0
        "#
        ),
    );
    warm_both(
        &mut engine,
        "EightRef",
        "Eight",
        "i,i+1,i+2,i+3,i+4,i+5,i+6,i+7",
    );
    assert_flat(&engine, "Eight");
    assert_not_flat(&engine, "EightRef");
    assert_eq!(
        run(
            &mut engine,
            "snap(new Eight(1,2,3,4,5,6,7,8), Eight)
                === snap(new EightRef(1,2,3,4,5,6,7,8), EightRef)"
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            r#"
            function WithStr(a) {{ this.a = a; this.s = "hello"; }}
            function WithStrRef(a) {{
                if (a === -987654321) {{ this.__nonflat = 1; }}
                this.a = a; this.s = "hello";
            }}
            {SNAP}
            0
        "#
        ),
    );
    warm_both(&mut engine, "WithStrRef", "WithStr", "i");
    assert_not_flat(&engine, "WithStr");
    assert_not_flat(&engine, "WithStrRef");
    assert_eq!(
        run(
            &mut engine,
            "snap(new WithStr(4), WithStr) === snap(new WithStrRef(4), WithStrRef)
                && new WithStr(4).a === 4 && new WithStr(4).s === 'hello'",
        ),
        "true"
    );
}

#[test]
fn flat_ctor_arg_counts_param_reassignment_and_duplicate_field() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function Pair(car, cdr) { this.car = car; this.cdr = cdr; }
        function PairRef(car, cdr) {
            if (car === -987654321) { this.__nonflat = 1; }
            this.car = car; this.cdr = cdr;
        }
        0
    "#,
    );
    warm_both(&mut engine, "PairRef", "Pair", "i, i + 1");
    assert_flat(&engine, "Pair");
    assert_not_flat(&engine, "PairRef");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                const pairs = [
                    [new Pair(1), new PairRef(1)],
                    [new Pair(), new PairRef()],
                    [new Pair(1, 2), new PairRef(1, 2)],
                    [new Pair(1, 2, 3, 4), new PairRef(1, 2, 3, 4)],
                ];
                return pairs.every(([a, b]) =>
                    a.car === b.car && a.cdr === b.cdr
                    && Object.keys(a).join() === Object.keys(b).join()
                    && Object.hasOwn(a, "car") === Object.hasOwn(b, "car")
                    && Object.hasOwn(a, "cdr") === Object.hasOwn(b, "cdr"))
                    ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function P1(a, b) { a = 42; this.x = a; this.y = b; }
        function P1Ref(a, b) {
            if (a === -987654321) { this.__nonflat = 1; }
            a = 42; this.x = a; this.y = b;
        }
        0
    "#,
    );
    warm_both(&mut engine, "P1Ref", "P1", "i, i + 1");
    assert_flat(&engine, "P1");
    assert_not_flat(&engine, "P1Ref");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                const a = new P1(1, 2), b = new P1Ref(1, 2);
                return a.x === 42 && a.y === 2 && b.x === 42 && b.y === 2
                    && Object.keys(a).join() === Object.keys(b).join()
                    ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function P2(a, b) { a = b; this.x = a; this.y = b; }
        function P2Ref(a, b) {
            if (a === -987654321) { this.__nonflat = 1; }
            a = b; this.x = a; this.y = b;
        }
        0
    "#,
    );
    warm_both(&mut engine, "P2Ref", "P2", "i, i + 1");
    assert_flat(&engine, "P2");
    assert_not_flat(&engine, "P2Ref");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                const a = new P2(1, 2), b = new P2Ref(1, 2);
                return a.x === 2 && a.y === 2 && b.x === 2 && b.y === 2
                    && Object.keys(a).join() === Object.keys(b).join()
                    ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function Dup(a, b) { this.x = a; this.x = b; }
        function DupRef(a, b) {
            if (a === -987654321) { this.__nonflat = 1; }
            this.x = a; this.x = b;
        }
        0
    "#,
    );
    warm_both(&mut engine, "DupRef", "Dup", "i, i + 1");
    assert_not_flat(&engine, "Dup");
    assert_not_flat(&engine, "DupRef");
    assert_eq!(
        run(
            &mut engine,
            "new Dup(1, 2).x === 2 && new DupRef(1, 2).x === 2
                && Object.keys(new Dup(1, 2)).join() === 'x'",
        ),
        "true"
    );
}

#[test]
fn flat_ctor_setter_and_readonly_on_proto_and_object_proto_before_and_after_plan() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        var log = [];
        function SetBefore(a, b) { this.a = a; this.b = b; }
        function SetBeforeStrict(a, b) { "use strict"; this.a = a; this.b = b; }
        function ROBeforeSloppy(a, b) { this.a = a; this.b = b; }
        function ROBeforeStrict(a, b) { "use strict"; this.a = a; this.b = b; }
        Object.defineProperty(SetBefore.prototype, "a", {
            set(v) { log.push("s:" + v); }, configurable: true,
        });
        Object.defineProperty(SetBeforeStrict.prototype, "a", {
            set(v) { log.push("t:" + v); }, configurable: true,
        });
        Object.defineProperty(ROBeforeSloppy.prototype, "a", {
            value: 1, writable: false, configurable: true,
        });
        Object.defineProperty(ROBeforeStrict.prototype, "a", {
            value: 1, writable: false, configurable: true,
        });
        for (let i = 0; i < 16; i++) {
            new SetBefore(i, i + 1); new SetBeforeStrict(i, i + 1);
            new ROBeforeSloppy(i, i + 1);
            try { new ROBeforeStrict(i, i + 1); } catch (e) {}
        }
        0
    "#,
    );
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                log = [];
                const s = new SetBefore(7, 8), t = new SetBeforeStrict(9, 10);
                const ro = new ROBeforeSloppy(9, 2);
                let threw = false;
                try { new ROBeforeStrict(9, 2); } catch (e) { threw = e instanceof TypeError; }
                return log.join() === "s:7,t:9" && !Object.hasOwn(s, "a") && s.b === 8
                    && !Object.hasOwn(t, "a") && t.b === 10
                    && ro.a === 1 && !Object.hasOwn(ro, "a") && ro.b === 2 && threw
                    ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        var log = [];
        function F(a, b) { this.a = a; this.b = b; }
        for (let i = 0; i < 16; i++) new F(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "F");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                log = [];
                Object.defineProperty(F.prototype, "a", {
                    set(v) { log.push("f:" + v); }, configurable: true,
                });
                const f = new F(7, 8);
                return log.join() === "f:7" && !Object.hasOwn(f, "a") && f.b === 8
                    ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function GStrict(a, b) { "use strict"; this.a = a; this.b = b; }
        for (let i = 0; i < 16; i++) new GStrict(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "GStrict");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                Object.defineProperty(GStrict.prototype, "a", {
                    value: 1, writable: false, configurable: true,
                });
                let threw = false;
                try { new GStrict(9, 2); } catch (e) { threw = e instanceof TypeError; }
                return threw ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function GSloppy(a, b) { this.a = a; this.b = b; }
        for (let i = 0; i < 16; i++) new GSloppy(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "GSloppy");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                Object.defineProperty(GSloppy.prototype, "a", {
                    value: 1, writable: false, configurable: true,
                });
                const g = new GSloppy(9, 2);
                return g.a === 1 && !Object.hasOwn(g, "a") && g.b === 2
                    ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        var log = [];
        function H(k) { "use strict"; this.k = k; }
        for (let i = 0; i < 16; i++) new H(i);
        0
    "#,
    );
    assert_flat(&engine, "H");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                let ok = false;
                try {
                    log = [];
                    Object.defineProperty(Object.prototype, "k", {
                        set(v) { log.push("k:" + v); }, configurable: true,
                    });
                    const h = new H(5);
                    const setOk = log.join() === "k:5" && !Object.hasOwn(h, "k");
                    delete Object.prototype.k;
                    Object.defineProperty(Object.prototype, "k", {
                        value: 1, writable: false, configurable: true,
                    });
                    let threw = false;
                    try { new H(5); } catch (e) { threw = e instanceof TypeError; }
                    ok = setOk && threw;
                } finally {
                    delete Object.prototype.k;
                }
                return ok ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );
}

#[test]
fn flat_ctor_prototype_replaced_and_proxy_prototype() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function F(a, b) { this.a = a; this.b = b; }
        for (let i = 0; i < 16; i++) new F(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "F");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                F.prototype = { tag: "new" };
                const o = new F(1, 2);
                const replaced = o.tag === "new"
                    && Object.getPrototypeOf(o) === F.prototype && o.a === 1 && o.b === 2;
                F.prototype = 5;
                const p = new F(1, 2);
                return replaced && Object.getPrototypeOf(p) === Object.prototype
                    ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function P(a, b) { this.a = a; this.b = b; }
        function PRef(a, b) {
            if (a === -987654321) { this.__nonflat = 1; }
            this.a = a; this.b = b;
        }
        0
    "#,
    );
    warm_both(&mut engine, "PRef", "P", "i, i + 1");
    assert_flat(&engine, "P");
    assert_not_flat(&engine, "PRef");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                const traps = [];
                Object.setPrototypeOf(P.prototype, new Proxy({}, {
                    set(t, k, v) { traps.push(k + "=" + v); return true; },
                }));
                new P(3, 4);
                const trapsRef = [];
                Object.setPrototypeOf(PRef.prototype, new Proxy({}, {
                    set(t, k, v) { trapsRef.push(k + "=" + v); return true; },
                }));
                new PRef(3, 4);
                const proxyChain = traps.join() === "a=3,b=4"
                    && traps.join() === trapsRef.join();
                const qTraps = [], qrTraps = [];
                function Q(a, b) { this.a = a; this.b = b; }
                function QRef(a, b) {
                    if (a === -987654321) { this.__nonflat = 1; }
                    this.a = a; this.b = b;
                }
                Q.prototype = new Proxy({}, {
                    set(t, k, v) { qTraps.push(k + "=" + v); return true; },
                });
                QRef.prototype = new Proxy({}, {
                    set(t, k, v) { qrTraps.push(k + "=" + v); return true; },
                });
                for (let i = 0; i < 16; i++) { new Q(i, i + 1); new QRef(i, i + 1); }
                qTraps.length = 0; qrTraps.length = 0;
                new Q(3, 4); new QRef(3, 4);
                const directProxy = qTraps.join() === "a=3,b=4"
                    && qTraps.join() === qrTraps.join();
                return proxyChain && directProxy ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );
}

#[test]
fn flat_ctor_new_target_reflect_construct_and_subclass() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function F(a, b) { this.a = a; this.b = b; }
        function Other() {}
        for (let i = 0; i < 16; i++) new F(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "F");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                const other = Reflect.construct(F, [1, 2], Other);
                const own = Reflect.construct(F, [1, 2]);
                return Object.getPrototypeOf(other) === Other.prototype
                    && other.a === 1 && other.b === 2
                    && Object.getPrototypeOf(own) === F.prototype
                    && own.a === 1 && own.b === 2
                    ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function Other() {}
        function NT(a) { this.a = a; this.nt = new.target; }
        function NTRef(a) {
            if (a === -987654321) { this.__nonflat = 1; }
            this.a = a; this.nt = new.target;
        }
        for (let i = 0; i < 16; i++) { new NTRef(i); new NT(i); }
        0
    "#,
    );
    assert_not_flat(&engine, "NT");
    assert_not_flat(&engine, "NTRef");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                const nt = new NT(1), ntr = new NTRef(1);
                const nto = Reflect.construct(NT, [2], Other);
                const ntor = Reflect.construct(NTRef, [2], Other);
                return nt.nt === NT && ntr.nt === NTRef
                    && nto.nt === Other && ntor.nt === Other
                    && Object.getPrototypeOf(nto) === Other.prototype
                    && nto.a === 2 && ntor.a === 2
                    ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        class Base { constructor(a, b) { this.a = a; this.b = b; } }
        class Sub extends Base { constructor(a, b) { super(a, b); this.c = 3; } }
        for (let i = 0; i < 16; i++) new Base(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "Base");
    run(
        &mut engine,
        "for (let i = 0; i < 16; i++) new Sub(i, i + 1); 0",
    );
    assert_not_flat(&engine, "Sub");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                const s = new Sub(4, 5);
                return s.a === 4 && s.b === 5 && s.c === 3
                    && s instanceof Sub && s instanceof Base ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );
}

#[test]
fn flat_ctor_return_object_private_class_fields_freeze_seal_and_outgrow() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function RetObj(a) { this.a = a; return { b: a + 1 }; }
        function RetObjRef(a) {
            if (a === -987654321) { this.__nonflat = 1; }
            this.a = a; return { b: a + 1 };
        }
        function RetParam(a) { this.a = a; return a; }
        function RetParamRef(a) {
            if (a === -987654321) { this.__nonflat = 1; }
            this.a = a; return a;
        }
        class CF { x = 1; y = 2; }
        class CFRef { x = 1; y = 2; constructor() { if (this === null) {} } }
        class PF { #x; constructor(v) { this.#x = v; } get() { return this.#x; } }
        class PFRef {
            #x;
            constructor(v) { if (v === -987654321) {} this.#x = v; }
            get() { return this.#x; }
        }
        for (let i = 0; i < 16; i++) {
            new RetObj(i); new RetObjRef(i);
            new RetParam(i); new RetParamRef(i);
            new CF(); new CFRef(); new PF(i); new PFRef(i);
        }
        0
    "#,
    );
    for name in [
        "RetObj",
        "RetObjRef",
        "RetParam",
        "RetParamRef",
        "CF",
        "CFRef",
        "PF",
        "PFRef",
    ] {
        assert_not_flat(&engine, name);
    }
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                const ro = new RetObj(1), ror = new RetObjRef(1);
                const objOk = ro.b === 2 && ror.b === 2 && !Object.hasOwn(ro, "a")
                    && Object.getPrototypeOf(ro) === Object.prototype;
                const obj = { z: 1 };
                const rp = new RetParam(5), rpr = new RetParamRef(5);
                const primOk = rp.a === 5 && rpr.a === 5 && new RetParam(obj) === obj
                    && new RetParamRef(obj) === obj;
                const cf = new CF(), cfr = new CFRef();
                const classOk = Object.keys(cf).join() === "x,y"
                    && Object.keys(cfr).join() === "x,y"
                    && cf.x === 1 && cf.y === 2 && cfr.x === 1 && cfr.y === 2
                    && Object.getPrototypeOf(cf) === CF.prototype;
                const pf = new PF(7), pfr = new PFRef(7);
                const privateOk = pf.get() === 7 && pfr.get() === 7
                    && Object.keys(pf).length === 0 && Object.keys(pfr).length === 0;
                return objOk && primOk && classOk && privateOk ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function Pair(car, cdr) { this.car = car; this.cdr = cdr; }
        for (let i = 0; i < 16; i++) new Pair(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "Pair");
    assert_eq!(
        run(
            &mut engine,
            r#"
            (() => {
                const frozen = new Pair(1, 2);
                Object.freeze(frozen);
                let frozeThrow = false;
                try { (function () { "use strict"; frozen.car = 9; })(); }
                catch (e) { frozeThrow = e instanceof TypeError; }
                const freezeOk = Object.isFrozen(frozen) && frozeThrow
                    && frozen.car === 1 && frozen.cdr === 2;
                const sealed = new Pair(3, 4);
                Object.seal(sealed);
                let sealThrow = false;
                try { (function () { "use strict"; sealed.extra = 1; })(); }
                catch (e) { sealThrow = e instanceof TypeError; }
                const sealOk = Object.isSealed(sealed) && sealThrow
                    && sealed.car === 3 && sealed.cdr === 4 && !Object.hasOwn(sealed, "extra");
                const grown = new Pair(5, 6);
                for (let i = 0; i < 8; i++) grown["x" + i] = i;
                const growOk = grown.car === 5 && grown.cdr === 6
                    && Array.from({ length: 8 }, (_, i) => grown["x" + i] === i).every(Boolean);
                return freezeOk && sealOk && growOk ? "true" : "false";
            })()
        "#,
        ),
        "true"
    );
    assert_not_flat(&engine, "Pair");
    assert_eq!(run(&mut engine, "new Pair(7, 8).cdr"), "8");
    assert_flat(&engine, "Pair");
    assert_eq!(run(&mut engine, "new Pair(9, 10).car"), "9");
}

#[test]
fn flat_ctor_error_stack_fuel_limit_and_gc_during_allocation() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function NamedCtor(a) { this.a = a; }
        function NamedCtorRef(a) {
            if (a === -987654321) { this.__nonflat = 1; }
            this.a = a;
        }
        for (let i = 0; i < 16; i++) { new NamedCtorRef(i); new NamedCtor(i); }
        0
    "#,
    );
    assert_flat(&engine, "NamedCtor");
    assert_not_flat(&engine, "NamedCtorRef");
    let stack = run(
        &mut engine,
        r#"
        (() => {
            function stackOf(C) {
                Object.defineProperty(C.prototype, "a", {
                    set() { throw new Error("boom"); }, configurable: true,
                });
                let msg = "", has = false;
                try { new C(1); } catch (e) {
                    msg = e.message;
                    has = String(e.stack).includes(C.name);
                }
                return msg + "|" + has;
            }
            return stackOf(NamedCtor) + ";" + stackOf(NamedCtorRef);
        })()
    "#,
    );
    assert_eq!(stack, "boom|true;boom|true");

    let mut flat = Engine::new().expect("engine");
    flat.realm_mut().vm.reset_fuel(u64::MAX);
    run(
        &mut flat,
        "function Pair(a, b) { this.a = a; this.b = b; }
         for (let i = 0; i < 16; i++) new Pair(i, i + 1);
         0",
    );
    assert_flat(&flat, "Pair");
    let mut ordinary = Engine::new().expect("engine");
    ordinary.realm_mut().vm.reset_fuel(u64::MAX);
    run(
        &mut ordinary,
        "function Pair(a, b) {
             if (a === -987654321) { this.__nonflat = 1; }
             this.a = a; this.b = b;
         }
         for (let i = 0; i < 16; i++) new Pair(i, i + 1);
         0",
    );
    assert_not_flat(&ordinary, "Pair");
    for (engine, label) in [(&mut flat, "flat"), (&mut ordinary, "ordinary")] {
        engine.realm_mut().vm.reset_fuel(50);
        let error = engine
            .eval_script("for (let i = 0; i < 10000; i++) new Pair(i, i + 1); 0")
            .expect_err(label);
        assert_eq!(error.kind, ErrorKind::InternalError, "{label}");
        assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE, "{label}");
        let vm = &engine.realm().vm;
        assert!(vm.is_terminated(), "{label}");
        assert_eq!(
            vm.termination_reason(),
            Some(TerminationReason::FuelExhausted),
            "{label}"
        );
        assert_eq!(vm.fuel, 0, "{label}");
    }

    let mut gc_engine = Engine::new().expect("engine");
    run(
        &mut gc_engine,
        "function Pair(car, cdr) { this.car = car; this.cdr = cdr; }
         var kept = [];
         for (let i = 0; i < 16; i++) new Pair(i, i + 1);
         0",
    );
    assert_flat(&gc_engine, "Pair");
    for batch in 0..20u32 {
        let start = batch * 1000;
        let end = start + 1000;
        run(
            &mut gc_engine,
            &format!(
                "for (let k = {start}; k < {end}; k++) {{
                     const p = new Pair('k' + k, {{ v: k }});
                     if (k % 100 === 0) kept.push(p);
                 }}
                 0"
            ),
        );
        if batch % 2 == 0 {
            collect_young(&mut gc_engine);
        } else {
            collect_full(&mut gc_engine);
        }
    }
    run(
        &mut gc_engine,
        "new Pair('k0', { v: 0 }); new Pair('k1', { v: 1 }); 0",
    );
    assert_flat(&gc_engine, "Pair");
    assert_eq!(
        run(
            &mut gc_engine,
            r#"
            (() => {
                if (kept.length !== 200) return "len:" + kept.length;
                for (let i = 0; i < kept.length; i++) {
                    const p = kept[i];
                    if (p.cdr.v !== i * 100) return "value:" + i;
                    if (p.car !== "k" + p.cdr.v) return "string:" + i;
                }
                return "ok";
            })()
        "#,
        ),
        "ok"
    );
    assert!(gc_engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn flat_ctor_dirty_proto_never_sets_flat_bit_and_mutation_clears_it() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        class Shape {
            constructor(x, y) { this.x = x; this.y = y; }
            get wide() { return this.x > this.y; }
        }
        for (let i = 0; i < 16; i++) new Shape(i, i + 1);
        0
    "#,
    );
    assert_not_flat(&engine, "Shape");
    if !cfg!(feature = "gc_zeal") {
        assert!(!has_not_flat_flag(&engine, "Shape"));
    }
    assert_eq!(
        run(
            &mut engine,
            "(() => { const s = new Shape(3, 2); return s.x === 3 && s.y === 2 && s.wide === true && Object.keys(s).join() === 'x,y' ? 'true' : 'false'; })()"
        ),
        "true"
    );
    run(&mut engine, "delete Shape.prototype.wide; 0");
    collect_full(&mut engine);
    run(
        &mut engine,
        "for (let i = 0; i < 2; i++) new Shape(i, i + 1); 0",
    );
    assert_flat(&engine, "Shape");

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function Mut(a, b) { this.a = a; this.b = b; }
        for (let i = 0; i < 16; i++) new Mut(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "Mut");
    run(
        &mut engine,
        r#"
        Object.defineProperty(Mut.prototype, "g", { get() { return 1; }, configurable: true });
        new Mut(1, 2);
        0
    "#,
    );
    assert_not_flat(&engine, "Mut");
    assert_eq!(
        run(
            &mut engine,
            "(() => { const m = new Mut(3, 4); return m.a === 3 && m.b === 4 ? 'true' : 'false'; })()"
        ),
        "true"
    );
}

#[test]
fn flat_ctor_memoizes_negative_chunk_and_reuses_plan_across_outgrow_and_eviction() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function NonFlat(a) { this.a = a + 1; }
        for (let i = 0; i < 16; i++) new NonFlat(i);
        0
    "#,
    );
    assert_not_flat(&engine, "NonFlat");
    if !cfg!(feature = "gc_zeal") {
        assert!(has_not_flat_flag(&engine, "NonFlat"));
    }

    run(
        &mut engine,
        r#"
        function Pair(a, b) { this.a = a; this.b = b; }
        for (let i = 0; i < 16; i++) new Pair(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "Pair");
    if !cfg!(feature = "gc_zeal") {
        let pair_chunk = ctor_chunk(&engine, "Pair");
        let slot = ctor_cache_slot(global_id(&engine, "Pair").expect("Pair"));
        {
            let vm = &engine.realm().vm;
            let plans = vm
                .constructor_shapes
                .flat_ctors
                .as_deref()
                .expect("flat plans");
            assert_eq!(plans[slot].chunk, pair_chunk.0.get());
        }
    }
    clear_ctor_cache(&mut engine.realm_mut().vm);
    assert_not_flat(&engine, "Pair");
    if !cfg!(feature = "gc_zeal") {
        let pair_chunk = ctor_chunk(&engine, "Pair");
        let slot = ctor_cache_slot(global_id(&engine, "Pair").expect("Pair"));
        let vm = &engine.realm().vm;
        let plans = vm
            .constructor_shapes
            .flat_ctors
            .as_deref()
            .expect("flat plans");
        assert_eq!(plans[slot].chunk, pair_chunk.0.get());
    }
    assert_eq!(
        run(
            &mut engine,
            "(() => { const p = new Pair(5, 6); return p.a === 5 && p.b === 6 ? 'true' : 'false'; })()"
        ),
        "true"
    );
    assert_flat(&engine, "Pair");

    let ev = engine.realm().vm.chunks.evictions();
    engine.realm_mut().vm.chunks.set_evictions_for_test(ev + 1);
    clear_ctor_cache(&mut engine.realm_mut().vm);
    assert_eq!(
        run(
            &mut engine,
            "(() => { const p = new Pair(7, 8); return p.a === 7 && p.b === 8 ? 'true' : 'false'; })()"
        ),
        "true"
    );
    if !cfg!(feature = "gc_zeal") {
        let slot = ctor_cache_slot(global_id(&engine, "Pair").expect("Pair"));
        let vm = &engine.realm().vm;
        let plans = vm
            .constructor_shapes
            .flat_ctors
            .as_deref()
            .expect("flat plans");
        assert_eq!(plans[slot].code_epoch, ev + 1);
    }
    assert_flat(&engine, "Pair");
}

#[test]
fn flat_ctor_revalidates_after_clean_add_eviction() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        function Keep(a, b) { this.a = a; this.b = b; }
        for (let i = 0; i < 16; i++) new Keep(i, i + 1);
        0
    "#,
    );
    assert_flat(&engine, "Keep");
    let keep_proto = engine
        .eval_value("Keep.prototype")
        .expect("Keep.prototype")
        .as_object()
        .expect("Keep.prototype object");
    run(
        &mut engine,
        r#"
        for (let k = 0; k < 48; k++) {
            const F = new Function("a", "this.a = a;");
            for (let i = 0; i < 4; i++) new F(i);
        }
        0
    "#,
    );
    assert_eq!(
        run(
            &mut engine,
            "(() => { const k = new Keep(9, 10); return k.a === 9 && k.b === 10 ? 'true' : 'false'; })()"
        ),
        "true"
    );
    assert_flat(&engine, "Keep");
    assert!(
        engine
            .realm()
            .vm
            .heap
            .shapes
            .is_clean_add_proto(keep_proto.raw())
    );
}

#[test]
fn outgrown_drops_only_growing_proto_and_keeps_same_class_and_unrelated() {
    let mut engine = Engine::new().expect("engine");
    let mut used = Vec::new();
    define_in_free_slot(
        &mut engine,
        "Grow",
        "function(a) { this.a = a; }",
        &mut used,
    );
    define_in_free_slot(
        &mut engine,
        "Shared",
        "function(a) { this.a = a; }",
        &mut used,
    );
    define_in_free_slot(
        &mut engine,
        "Keep",
        "function(a, b) { this.a = a; this.b = b; }",
        &mut used,
    );
    define_in_free_slot(
        &mut engine,
        "Big",
        concat!(
            "function(a,b,c,d,e,f,g,h) { this.a=a; this.b=b; this.c=c; this.d=d; ",
            "this.e=e; this.f=f; this.g=g; this.h=h; }",
        ),
        &mut used,
    );
    define_in_free_slot(
        &mut engine,
        "CustomErr",
        "class extends Error {}",
        &mut used,
    );
    run(
        &mut engine,
        r#"
        Shared.prototype = Grow.prototype;
        for (let i = 0; i < 16; i++) {
            new Grow(i);
            new Keep(i, i + 1);
            new Big(i, i, i, i, i, i, i, i);
        }
        for (let i = 0; i < 4; i++) {
            new Shared(i);
            new CustomErr();
        }
        globalThis.early1 = new Grow(1);
        globalThis.early2 = new Grow(2);
        0
        "#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "Grow"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Shared"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Keep"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Big"),
            Some(SlabClass::Class4 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "CustomErr"),
            Some(CTOR_KIND_ERROR)
        );
    }
    assert_flat(&engine, "Grow");
    assert_flat(&engine, "Keep");
    assert_flat(&engine, "Big");

    run(
        &mut engine,
        r#"
        (() => {
            const b = new Big(1, 2, 3, 4, 5, 6, 7, 8);
            b.i = 9;
        })();
        0
        "#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "Grow"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Shared"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Keep"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Big"),
            Some(SlabClass::Class4 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "CustomErr"),
            Some(CTOR_KIND_ERROR)
        );
    }
    assert_flat(&engine, "Big");
    assert_flat(&engine, "Keep");

    run(
        &mut engine,
        r#"
        (() => {
            const e1 = new CustomErr();
            e1.x = 1;
            e1.y = 2;
            e1.z = 3;
            const e2 = new CustomErr();
            e2.x = 4;
            e2.y = 5;
            e2.z = 6;
        })();
        0
        "#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "CustomErr"),
            Some(CTOR_KIND_ERROR)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Grow"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Shared"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Keep"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Big"),
            Some(SlabClass::Class4 as u8)
        );
    }

    run(
        &mut engine,
        "globalThis.early1.b = 2; globalThis.early1.c = 3; 0",
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(cached_ctor_class(&engine, "Grow"), None);
        assert_eq!(cached_ctor_class(&engine, "Shared"), None);
        assert_eq!(
            cached_ctor_class(&engine, "Keep"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Big"),
            Some(SlabClass::Class4 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "CustomErr"),
            Some(CTOR_KIND_ERROR)
        );
    }
    assert_flat(&engine, "Keep");

    assert_eq!(
        run(
            &mut engine,
            r#"
            globalThis.g2 = new Grow(10);
            globalThis.s2 = new Shared(20);
            globalThis.g2.a + ":" + globalThis.s2.a
            "#,
        ),
        "10:20"
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "Grow"),
            Some(SlabClass::Class2 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Shared"),
            Some(SlabClass::Class2 as u8)
        );
        assert!(object_inline_cap(&mut engine, "globalThis.g2") >= 4);
        assert!(object_inline_cap(&mut engine, "globalThis.s2") >= 4);
    }
    assert_flat(&engine, "Grow");

    run(
        &mut engine,
        "globalThis.early2.b = 2; globalThis.early2.c = 3; 0",
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "Grow"),
            Some(SlabClass::Class2 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Shared"),
            Some(SlabClass::Class2 as u8)
        );
    }

    run(
        &mut engine,
        r#"
        globalThis.g2.b = 2;
        globalThis.g2.c = 3;
        globalThis.g2.d = 4;
        globalThis.g2.e = 5;
        0
        "#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(cached_ctor_class(&engine, "Grow"), None);
        assert_eq!(cached_ctor_class(&engine, "Shared"), None);
        assert_eq!(
            cached_ctor_class(&engine, "Keep"),
            Some(SlabClass::Class1 as u8)
        );
    }
    assert_eq!(
        run(
            &mut engine,
            "globalThis.g3 = new Grow(30); globalThis.g3.a === 30",
        ),
        "true"
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "Grow"),
            Some(SlabClass::Class3 as u8)
        );
        assert!(object_inline_cap(&mut engine, "globalThis.g3") >= 6);
    }
    assert_flat(&engine, "Grow");

    run(
        &mut engine,
        r#"
        globalThis.g3.b = 2;
        globalThis.g3.c = 3;
        globalThis.g3.d = 4;
        globalThis.g3.e = 5;
        globalThis.g3.f = 6;
        globalThis.g3.g = 7;
        0
        "#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(cached_ctor_class(&engine, "Grow"), None);
        assert_eq!(
            cached_ctor_class(&engine, "Keep"),
            Some(SlabClass::Class1 as u8)
        );
    }
    assert_eq!(
        run(
            &mut engine,
            "globalThis.g4 = new Grow(40); globalThis.g4.a === 40",
        ),
        "true"
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "Grow"),
            Some(SlabClass::Class4 as u8)
        );
        assert!(object_inline_cap(&mut engine, "globalThis.g4") >= 8);
    }
    assert_flat(&engine, "Grow");

    run(
        &mut engine,
        r#"
        globalThis.g4.b = 2;
        globalThis.g4.c = 3;
        globalThis.g4.d = 4;
        globalThis.g4.e = 5;
        globalThis.g4.f = 6;
        globalThis.g4.g = 7;
        globalThis.g4.h = 8;
        globalThis.g4.i = 9;
        0
        "#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "Grow"),
            Some(SlabClass::Class4 as u8)
        );
    }
    assert_flat(&engine, "Grow");
}

#[test]
fn outgrown_drops_entry_after_gc_and_chunk_eviction_and_respects_flat_proto_validity() {
    let mut engine = Engine::new().expect("engine");
    let mut used = Vec::new();
    define_in_free_slot(
        &mut engine,
        "GrowFlat",
        "function(a, b) { this.a = a; this.b = b; }",
        &mut used,
    );
    define_in_free_slot(
        &mut engine,
        "Other",
        "function(a) { this.a = a; }",
        &mut used,
    );
    let grow_slot = ctor_cache_slot(global_id(&engine, "GrowFlat").expect("GrowFlat"));
    run(
        &mut engine,
        r#"
        for (let i = 0; i < 16; i++) {
            new GrowFlat(i, i + 1);
            new Other(i);
        }
        0
        "#,
    );
    assert_flat(&engine, "GrowFlat");
    assert_flat(&engine, "Other");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "GrowFlat"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Other"),
            Some(SlabClass::Class1 as u8)
        );
    }
    collect_young(&mut engine);
    collect_full(&mut engine);
    assert_eq!(
        run(
            &mut engine,
            r#"
            globalThis.g1 = new GrowFlat(1, 2);
            globalThis.o1 = new Other(1);
            globalThis.g1.a + ":" + globalThis.g1.b
            "#,
        ),
        "1:2"
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "GrowFlat"),
            Some(SlabClass::Class1 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Other"),
            Some(SlabClass::Class1 as u8)
        );
    }
    assert_flat(&engine, "GrowFlat");
    assert_flat(&engine, "Other");

    run(&mut engine, "globalThis.g1.c = 3; 0");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(cached_ctor_class(&engine, "GrowFlat"), None);
        assert_eq!(
            cached_ctor_class(&engine, "Other"),
            Some(SlabClass::Class1 as u8)
        );
    }

    assert_eq!(
        run(
            &mut engine,
            r#"
            globalThis.g2 = new GrowFlat(3, 4);
            globalThis.g2.a + ":" + globalThis.g2.b
            "#,
        ),
        "3:4"
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "GrowFlat"),
            Some(SlabClass::Class2 as u8)
        );
        assert!(object_inline_cap(&mut engine, "globalThis.g2") >= 4);
    }
    assert_flat(&engine, "GrowFlat");

    let ev = engine.realm().vm.chunks.evictions();
    engine.realm_mut().vm.chunks.note_eviction();
    assert_eq!(
        run(
            &mut engine,
            r#"
            globalThis.g3 = new GrowFlat(5, 6);
            globalThis.o2 = new Other(2);
            globalThis.g3.a + ":" + globalThis.g3.b
            "#,
        ),
        "5:6"
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "GrowFlat"),
            Some(SlabClass::Class2 as u8)
        );
        assert_eq!(
            cached_ctor_class(&engine, "Other"),
            Some(SlabClass::Class1 as u8)
        );
        let vm = &engine.realm().vm;
        let plans = vm
            .constructor_shapes
            .flat_ctors
            .as_deref()
            .expect("flat plans");
        assert_eq!(plans[grow_slot].code_epoch, ev + 1);
    }
    assert_flat(&engine, "GrowFlat");

    run(
        &mut engine,
        r#"
        globalThis.g3.c = 3;
        globalThis.g3.d = 4;
        globalThis.g3.e = 5;
        0
        "#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(cached_ctor_class(&engine, "GrowFlat"), None);
        assert_eq!(
            cached_ctor_class(&engine, "Other"),
            Some(SlabClass::Class1 as u8)
        );
    }

    assert_eq!(
        run(
            &mut engine,
            r#"
            globalThis.g4 = new GrowFlat(7, 8);
            globalThis.g4.a + ":" + globalThis.g4.b
            "#,
        ),
        "7:8"
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "GrowFlat"),
            Some(SlabClass::Class3 as u8)
        );
        assert!(object_inline_cap(&mut engine, "globalThis.g4") >= 6);
        let vm = &engine.realm().vm;
        let plans = vm
            .constructor_shapes
            .flat_ctors
            .as_deref()
            .expect("flat plans");
        assert_eq!(plans[grow_slot].code_epoch, ev + 1);
    }
    assert_flat(&engine, "GrowFlat");

    run(
        &mut engine,
        r#"
        globalThis.hits = [];
        Object.defineProperty(GrowFlat.prototype, "a", {
            set(v) { globalThis.hits.push(v); },
            configurable: true,
        });
        globalThis.g4.c = 3;
        globalThis.g4.d = 4;
        globalThis.g4.e = 5;
        globalThis.g4.f = 6;
        globalThis.g4.g = 7;
        0
        "#,
    );
    assert_eq!(
        run(
            &mut engine,
            r#"
            globalThis.g5 = new GrowFlat(99, 100);
            globalThis.hits.join(",") + "|" + Object.hasOwn(g5, "a") + "|" + g5.b
            "#,
        ),
        "99|false|100"
    );
    assert_not_flat(&engine, "GrowFlat");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "GrowFlat"),
            Some(SlabClass::Class4 as u8)
        );
        assert!(object_inline_cap(&mut engine, "globalThis.g5") >= 8);
    }
}

#[test]
fn outgrown_slot_collision_keeps_unrelated_ctor_entry() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
        globalThis.Grow = function(a) { this.a = a; };
        for (let i = 0; i < 16; i++) new Grow(i);
        globalThis.g1 = new Grow(1);
        0
        "#,
    );
    let grow_slot = ctor_cache_slot(global_id(&engine, "Grow").expect("Grow"));
    run(&mut engine, "globalThis.__colliders = []; 0");
    let mut found = false;
    for _ in 0..1024 {
        run(
            &mut engine,
            "globalThis.Collider = function(a) { this.a = a; }; globalThis.__colliders.push(globalThis.Collider); 0",
        );
        let id = global_id(&engine, "Collider").expect("Collider");
        if ctor_cache_slot(id) == grow_slot {
            found = true;
            break;
        }
    }
    run(&mut engine, "globalThis.__colliders = null; 0");
    assert!(found, "failed to find a colliding ctor_cache slot");
    run(
        &mut engine,
        "for (let i = 0; i < 16; i++) new Collider(i); 0",
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "Collider"),
            Some(SlabClass::Class1 as u8)
        );
    }
    run(&mut engine, "globalThis.g1.b = 2; globalThis.g1.c = 3; 0");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            cached_ctor_class(&engine, "Collider"),
            Some(SlabClass::Class1 as u8)
        );
    }
    assert_eq!(
        run(
            &mut engine,
            "globalThis.g2 = new Grow(11); globalThis.g2.a === 11",
        ),
        "true"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(object_inline_cap(&mut engine, "globalThis.g2") >= 4);
    }
}
