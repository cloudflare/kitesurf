// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;
use alloc::vec::Vec;
use std::sync::{Arc, Mutex};

use crate::host::CodeStore;
use crate::value::ObjectId;
use crate::{DefaultHost, Engine};

use super::{STATE_PLAN, STATE_REJECTED, plan_slot};

fn eval(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn global_id(engine: &Engine, name: &str) -> ObjectId {
    let vm = &engine.realm().vm;
    let atom = vm
        .atoms
        .find(name)
        .unwrap_or_else(|| panic!("missing {name}"));
    vm.global_binding(atom)
        .and_then(|binding| binding.value.as_object())
        .unwrap_or_else(|| panic!("{name} is not an object"))
}

fn plan_state(engine: &Engine, constructor: ObjectId) -> Option<u8> {
    let vm = &engine.realm().vm;
    let table = vm.call_cache.field_init_plans()?;
    let entry = &table[plan_slot(constructor)];
    (entry.constructor_raw == constructor.raw()).then_some(entry.state)
}

#[derive(Default)]
struct MemCodeStore(Mutex<Vec<Vec<u8>>>);

impl CodeStore for MemCodeStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.0.lock().expect("entries");
        entries.push(bytes.to_vec());
        Some(entries.len() as u32 - 1)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.0.lock().expect("entries");
        let Some(bytes) = entries.get(key as usize) else {
            return false;
        };
        let Some(slice) = bytes.get(offset..offset.saturating_add(len)) else {
            return false;
        };
        out.clear();
        out.extend_from_slice(slice);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        let mut entries = self.0.lock().expect("entries");
        if let Some(entry) = entries.get_mut(key as usize) {
            entry.clear();
        }
    }
}

#[test]
fn frame_free_field_init_constants_closures_and_this_reads() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class Arrow {
                n = 0;
                label = "ok";
                selfRef = this;
                copyN = this.n;
                click = () => this.n;
                pure = () => 7;
                fn = function () { return this.n; };
            }
            class Base { constructor(x) { this.x = x; } }
            class Sub extends Base {
                y = this.x;
                z = this.y;
                getX = () => this.x;
            }
            var setterRan = false;
            class Def { a = 1; }
            Object.defineProperty(Def.prototype, "a", {
                set(v) { setterRan = true; },
                configurable: true,
            });
            var warmOk = true;
            for (let i = 0; i < 16; i++) {
                const a = new Arrow(), s = new Sub(i), d = new Def();
                warmOk = warmOk && a.n === 0 && a.label === "ok" &&
                    a.selfRef === a && a.copyN === 0 && a.click() === 0 &&
                    a.pure() === 7 && a.fn() === 0 &&
                    s.x === i && s.y === i && s.z === i && s.getX() === i &&
                    d.a === 1;
            }
            warmOk && !setterRan
            "#,
        ),
        "true"
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            plan_state(&engine, global_id(&engine, "Arrow")),
            Some(STATE_PLAN)
        );
        assert_eq!(
            plan_state(&engine, global_id(&engine, "Sub")),
            Some(STATE_PLAN)
        );
        assert_eq!(
            plan_state(&engine, global_id(&engine, "Def")),
            Some(STATE_PLAN)
        );
    }
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                const a = new Arrow(), b = new Arrow();
                const desc = (f) => {
                    const d = Object.getOwnPropertyDescriptor(f, "name");
                    return d.writable === false && d.enumerable === false &&
                        d.configurable === true;
                };
                const data = Object.getOwnPropertyDescriptor(a, "n");
                const ok1 = a.click !== b.click && a.pure !== b.pure && a.fn !== b.fn &&
                    a.click.name === "click" && a.pure.name === "pure" &&
                    a.fn.name === "fn" && desc(a.click) && desc(a.pure) && desc(a.fn) &&
                    a.selfRef === a && a.copyN === 0;
                a.n = 42;
                const ok2 = a.click() === 42 && a.fn() === 42 &&
                    b.click() === 0 && b.fn() === 0 &&
                    Object.keys(a).join() === "n,label,selfRef,copyN,click,pure,fn" &&
                    data.writable === true && data.enumerable === true &&
                    data.configurable === true;
                const s = new Sub(9);
                const ok3 = s.x === 9 && s.y === 9 && s.z === 9 && s.getX() === 9 &&
                    Object.keys(s).join() === "x,y,z,getX";
                const d = new Def();
                const ok4 = d.a === 1 && !setterRan &&
                    Object.prototype.hasOwnProperty.call(d, "a");
                return ok1 && ok2 && ok3 && ok4;
            })()
            "#,
        ),
        "true"
    );
}

#[test]
fn frame_free_field_init_rejects_home_super_params_captures_private_computed_and_duplicates() {
    let mut engine = Engine::new().expect("engine");
    let cases: &[(&str, &str)] = &[
        (
            "Case0",
            r#"
            class BaseM0 { m() { return 5; } }
            class Case0 extends BaseM0 { f = () => super.m(); }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && new Case0().f() === 5;
            ok
            "#,
        ),
        (
            "Case1",
            r#"
            class BaseM1 { m() { return 6; } }
            class Case1 extends BaseM1 { f = () => () => super.m(); }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && new Case1().f()() === 6;
            ok
            "#,
        ),
        (
            "Case2",
            r#"
            class BaseM2 { m() { return 7; } }
            class Case2 extends BaseM2 { f = () => eval("super.m()"); }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && new Case2().f() === 7;
            ok
            "#,
        ),
        (
            "Case3",
            r#"
            class Case3 { n = 1; f = (x) => x + this.n; }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && new Case3().f(2) === 3;
            ok
            "#,
        ),
        (
            "Case4",
            r#"
            var ok = true;
            (() => {
                const outer = 11;
                globalThis.Case4 = class { f = () => outer; };
                for (let i = 0; i < 16; i++) ok = ok && new Case4().f() === 11;
            })();
            ok
            "#,
        ),
        (
            "Case5",
            r#"
            class Case5 { f = async () => 1; }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && typeof new Case5().f === "function";
            ok
            "#,
        ),
        (
            "Case6",
            r#"
            class Case6 { f = function* () { yield 1; }; }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && typeof new Case6().f === "function";
            ok
            "#,
        ),
        (
            "Case7",
            r#"
            class Case7 { #x = 1; get() { return this.#x; } }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && new Case7().get() === 1;
            ok
            "#,
        ),
        (
            "Case8",
            r#"
            var k = "key";
            class Case8 { [k] = 1; }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && new Case8().key === 1;
            ok
            "#,
        ),
        (
            "Case9",
            r#"
            class Case9 { a = 1; a = 2; }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && new Case9().a === 2;
            ok
            "#,
        ),
        (
            "Case10",
            r#"
            class Case10 {
                a = 1; b = 2; c = 3; d = 4; e = 5; f = 6; g = 7; h = 8; i = 9;
            }
            var ok = true;
            for (let i = 0; i < 16; i++) ok = ok && new Case10().i === 9;
            ok
            "#,
        ),
    ];
    for (name, source) in cases {
        assert_eq!(eval(&mut engine, source), "true", "{name}");
        if !cfg!(feature = "gc_zeal") {
            let ctor = global_id(&engine, name);
            assert_eq!(
                plan_state(&engine, ctor),
                Some(STATE_REJECTED),
                "{name} should be rejected"
            );
        }
    }
}

#[test]
fn frame_free_field_init_fallback_on_unusual_super_return_and_deleted_start_shape() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class Base {
                constructor(mode) {
                    if (mode === 1) return Object.freeze({});
                    if (mode === 2) return Object.preventExtensions({});
                    if (mode === 3) return { extra: 7 };
                    if (mode === 4) return {};
                    this.x = 1;
                }
            }
            class Sub extends Base { y = this.x; f = () => this.y; }
            for (let i = 0; i < 16; i++) new Sub(0);
            0
            "#,
        ),
        "0"
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            plan_state(&engine, global_id(&engine, "Sub")),
            Some(STATE_PLAN)
        );
    }
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                let e1 = "", e2 = "";
                try { new Sub(1); } catch (e) { e1 = e.name; }
                try { new Sub(2); } catch (e) { e2 = e.name; }
                const s3 = new Sub(3), s4 = new Sub(4), s0 = new Sub(0);
                return e1 === "TypeError" && e2 === "TypeError" &&
                    s3.extra === 7 && s3.y === undefined && s3.f() === undefined &&
                    s4.y === undefined && s4.f() === undefined &&
                    s0.x === 1 && s0.y === 1 && s0.f() === 1;
            })()
            "#,
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class DelBase {
                constructor() {
                    this.a = 1;
                    this.b = 2;
                    delete this.a;
                }
            }
            class DelSub extends DelBase { c = this.b; d = this.c; }
            var delOk = true;
            for (let i = 0; i < 16; i++) {
                const d = new DelSub();
                delOk = delOk && d.b === 2 && d.c === 2 && d.d === 2 && !("a" in d);
            }
            delOk
            "#,
        ),
        "true"
    );
}

#[test]
fn frame_free_field_init_gc_eviction_lazy_clone_and_re_eval() {
    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"
        class Arrow {
            n = 0;
            label = "ok";
            selfRef = this;
            copyN = this.n;
            click = () => this.n;
            pure = () => 7;
            fn = function () { return this.n; };
        }
        globalThis.kept = [];
        for (let i = 0; i < 16; i++) new Arrow();
        for (let i = 0; i < 2000; i++) {
            const a = new Arrow();
            if (i % 50 === 0) {
                a.n = i;
                a.tag = "t" + i;
                kept.push(a);
            }
        }
        0
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut DefaultHost);
        vm.collect_garbage(&mut DefaultHost);
        vm.heap.complete_sweep();
        assert!(vm.heap.miscounted().is_empty());
    }
    assert_eq!(
        eval(
            &mut engine,
            r#"
            kept.every((a, idx) => {
                const i = idx * 50;
                return a.n === i && a.click() === i && a.fn() === i &&
                    a.tag === "t" + i && a.selfRef === a && a.copyN === 0;
            })
            "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"
        var olds = [];
        for (let i = 0; i < 20; i++) olds.push({});
        class RetOld { constructor() { return olds.pop(); } }
        class SubOld extends RetOld { a = 1; click = () => this.a; }
        0
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut DefaultHost);
        vm.heap.complete_sweep();
    }
    eval(
        &mut engine,
        r#"
        for (let i = 0; i < 16; i++) new SubOld();
        globalThis.target = new SubOld();
        0
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut DefaultHost);
        vm.collect_garbage(&mut DefaultHost);
        vm.heap.complete_sweep();
        assert!(vm.heap.miscounted().is_empty());
    }
    assert_eq!(
        eval(&mut engine, "target.a === 1 && target.click() === 1"),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemCodeStore::default());
    let shared: Arc<dyn CodeStore + Send + Sync> = store.clone();
    engine.realm_mut().vm.set_code_store(shared);
    eval(
        &mut engine,
        r#"
        class Arrow {
            n = 0;
            label = "ok";
            selfRef = this;
            copyN = this.n;
            click = () => this.n;
            pure = () => 7;
            fn = function () { return this.n; };
        }
        for (let i = 0; i < 16; i++) new Arrow();
        0
        "#,
    );
    let arrow = global_id(&engine, "Arrow");
    let (init_chunk, child_chunks) = {
        let vm = &mut engine.realm_mut().vm;
        let target = super::super::resolve_field_init_target(vm, arrow).expect("init target");
        let chunk = target.chunk;
        let children = vm
            .chunks
            .get(chunk)
            .and_then(|c| c.as_resident())
            .map(|body| body.child_chunks().to_vec())
            .unwrap_or_default();
        (chunk, children)
    };
    assert!(!child_chunks.is_empty());
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(
            vm.evict_chunk(init_chunk, store.as_ref())
                .expect("evict init")
        );
        for &child in &child_chunks {
            let _ = vm.evict_chunk(child, store.as_ref()).expect("evict child");
        }
        vm.chunks.note_eviction();
    }
    assert_eq!(
        eval(
            &mut engine,
            "new Arrow().click() === 0 && new Arrow().click() === 0",
        ),
        "true"
    );

    let mut lazy = Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        eval(
            &mut lazy,
            r#"
            class Arrow {
                n = 0;
                label = "ok";
                selfRef = this;
                copyN = this.n;
                click = () => this.n;
                pure = () => 7;
                fn = function () { return this.n; };
            }
            0
            "#,
        ),
        "0"
    );
    assert_eq!(
        eval(
            &mut lazy,
            "new Arrow().click() === 0 && new Arrow().click() === 0 && \
             new Arrow().click.name === \"click\"",
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"
        class Arrow {
            n = 0;
            label = "ok";
            selfRef = this;
            copyN = this.n;
            click = () => this.n;
            pure = () => 7;
            fn = function () { return this.n; };
        }
        for (let i = 0; i < 16; i++) new Arrow();
        0
        "#,
    );
    let mut cloned = engine.realm().vm.clone();
    assert!(cloned.call_cache.field_init_plans().is_none());
    let cloned_ok = cloned
        .eval_source(
            "new Arrow().click() === 0 && new Arrow().click() === 0 && \
             new Arrow().click.name === \"click\"",
            &mut DefaultHost,
        )
        .expect("cloned eval")
        .as_bool();
    assert_eq!(cloned_ok, Some(true));
    assert_eq!(eval(&mut engine, "new Arrow().click() === 0"), "true");

    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                const make = () => class { n = 1; click = () => this.n; };
                const A = make(), B = make();
                for (let i = 0; i < 16; i++) { new A(); new B(); }
                const a = new A(), b = new B();
                return a.click() === 1 && b.click() === 1 &&
                    a.click.name === "click" && b.click.name === "click";
            })()
            "#,
        ),
        "true"
    );
}
