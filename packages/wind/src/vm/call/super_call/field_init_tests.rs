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

fn plan_init_only(engine: &Engine, constructor: ObjectId) -> Option<bool> {
    let vm = &engine.realm().vm;
    let table = vm.call_cache.field_init_plans()?;
    let entry = &table[plan_slot(constructor)];
    (entry.constructor_raw == constructor.raw()).then_some(entry.init_only_ctor)
}

fn new_target_trivial_state(engine: &Engine, constructor: ObjectId) -> Option<bool> {
    let vm = &engine.realm().vm;
    let table = vm.call_cache.new_target_trivial()?;
    let (_, chunk, _) = super::super::super::start::closure_parts(vm, constructor)?;
    let raw = u64::from(chunk.0.get());
    table
        .iter()
        .find(|&&stamped| stamped != 0 && stamped & 0xFFFF_FFFF == raw)
        .map(|&stamped| stamped & super::NT_STATE_TRIVIAL != 0)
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
        let lazy_preparse =
            cfg!(feature = "preparse_all") || std::env::var_os("WIND_FORCE_LAZY").is_some();
        if !lazy_preparse {
            assert_eq!(
                plan_state(&engine, global_id(&engine, "Arrow")),
                Some(STATE_PLAN)
            );
        }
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
            for (let i = 0; i < 16; i++) new Sub(0).f();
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
        assert!(vm.evict_chunk(init_chunk, store.as_ref()).expect("init"));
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

#[test]
fn trivial_new_target_guard_variants_and_rejections() {
    let mut engine = Engine::new().expect("engine");
    for (name, decl) in [
        (
            "EqUndef",
            "class EqUndef { constructor() { if (new.target === undefined) throw 1; } }",
        ),
        (
            "NotCheck",
            "class NotCheck { constructor() { if (!new.target) throw 1; } }",
        ),
        (
            "LooseNull",
            "class LooseNull { constructor() { if (new.target == null) throw 1; } }",
        ),
        (
            "StrictNotEq",
            "class StrictNotEq { constructor() { if (new.target !== undefined) return; throw 1; } }",
        ),
        (
            "ReturnPrim",
            "class ReturnPrim { constructor() { if (!new.target) throw 1; return true; } }",
        ),
        (
            "ReturnThis",
            "class ReturnThis { constructor() { if (!new.target) throw 1; return this; } }",
        ),
        (
            "FnGuard",
            "function FnGuard() { if (!new.target) throw new TypeError('new'); }",
        ),
    ] {
        let script = alloc::format!(
            "{decl}\n\
             (() => {{\n\
                 let ok = true;\n\
                 for (let i = 0; i < 16; i++) {{\n\
                     const o = new {name}();\n\
                     ok = ok && o instanceof {name} && Object.getPrototypeOf(o) === {name}.prototype;\n\
                 }}\n\
                 return ok;\n\
             }})()"
        );
        assert_eq!(eval(&mut engine, &script), "true", "{name}");
        if !cfg!(feature = "gc_zeal") {
            let state = new_target_trivial_state(&engine, global_id(&engine, name));
            assert_eq!(state, Some(true), "{name}");
        }
    }
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                const old = FnGuard.prototype, alt = { alt: 1 };
                FnGuard.prototype = alt;
                const x = new FnGuard();
                const protoOk = Object.getPrototypeOf(x) === alt && x instanceof FnGuard;
                FnGuard.prototype = old;
                let threw = false;
                try { FnGuard(); } catch (e) { threw = e instanceof TypeError; }
                return protoOk && threw && new FnGuard() instanceof FnGuard &&
                    new ReturnPrim() instanceof ReturnPrim &&
                    new ReturnThis() instanceof ReturnThis;
            })()
            "#,
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class RetTarget { constructor() { return new.target; } }
            class Abstract { constructor() { if (new.target === Abstract) throw new TypeError("abs"); } }
            class Concrete extends Abstract {}
            var hits = 0;
            class SideEffect { constructor() { if (!new.target) throw 1; hits++; } }
            class DefParam { constructor(a = (hits++, 1)) { if (!new.target) throw 1; } }
            class WithField { x = 7; constructor() { if (!new.target) throw 1; } }
            class RetParam { constructor(o) { if (!new.target) throw 1; return o; } }
            function LooseBool() { if (new.target == false) throw 1; }
            LooseBool.valueOf = () => { hits++; return 1; };
            var obj = { tag: 1 };
            var negOk = true;
            for (let i = 0; i < 16; i++) negOk = negOk && new RetTarget() === RetTarget;
            for (let i = 0; i < 16; i++) negOk = negOk && new Concrete() instanceof Concrete;
            for (let i = 0; i < 16; i++) {
                let threw = false;
                try { new Abstract(); } catch (e) { threw = e instanceof TypeError; }
                negOk = negOk && threw;
            }
            for (let i = 0; i < 16; i++) { const h = hits; new SideEffect(); negOk = negOk && hits === h + 1; }
            for (let i = 0; i < 16; i++) { const h = hits; new DefParam(); negOk = negOk && hits === h + 1; }
            for (let i = 0; i < 16; i++) { const h = hits; new LooseBool(); negOk = negOk && hits === h + 1; }
            for (let i = 0; i < 16; i++) negOk = negOk && new WithField().x === 7;
            for (let i = 0; i < 16; i++) negOk = negOk && new RetParam(obj) === obj;
            negOk
            "#,
        ),
        "true"
    );
    for name in "RetTarget Abstract SideEffect DefParam WithField RetParam LooseBool".split(' ') {
        let state = new_target_trivial_state(&engine, global_id(&engine, name));
        assert_ne!(state, Some(true), "{name}");
    }
    if !cfg!(feature = "gc_zeal") {
        for name in ["SideEffect", "DefParam", "WithField", "LooseBool"] {
            let script = alloc::format!("for (let i = 0; i < 4; i++) new {name}(); 0");
            eval(&mut engine, &script);
            let state = new_target_trivial_state(&engine, global_id(&engine, name));
            assert_eq!(state, Some(false), "{name}");
        }
    }
}

#[test]
fn init_only_base_ctor_frame_free_and_rejections() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class Arrow { n = 0; click = () => this.n; }
            class Fields { x = 1; y = 2; z = 3; }
            class ExplicitEmpty { a = 10; b = this.a; constructor() {} }
            var posOk = true;
            for (let i = 0; i < 16; i++) {
                const a = new Arrow(), f = new Fields(), e = new ExplicitEmpty();
                posOk = posOk && a.n === 0 && a.click() === 0 && f.x === 1 && f.y === 2 &&
                    f.z === 3 && e.a === 10 && e.b === 10;
            }
            posOk
            "#,
        ),
        "true"
    );
    for name in ["Arrow", "Fields", "ExplicitEmpty"] {
        if !cfg!(feature = "gc_zeal") {
            let warm = alloc::format!("for (let i = 0; i < 16; i++) new {name}(); 0");
            eval(&mut engine, &warm);
            let ctor = global_id(&engine, name);
            assert_eq!(plan_state(&engine, ctor), Some(STATE_PLAN), "{name}");
            assert_eq!(plan_init_only(&engine, ctor), Some(true), "{name}");
        }
    }
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                const a1 = new Arrow(), a2 = new Arrow();
                a1.n = 5;
                const d = Object.getOwnPropertyDescriptor(a1.click, "name");
                const arrowOk = a1.click !== a2.click && a1.click() === 5 && a2.click() === 0 &&
                    a1.click.name === "click" && d.writable === false && d.enumerable === false &&
                    d.configurable === true;
                const f = new Fields();
                const fieldsOk = Object.keys(f).join() === "x,y,z" && f.x === 1 &&
                    f.y === 2 && f.z === 3;
                const e = new ExplicitEmpty();
                const emptyOk = Object.keys(e).join() === "a,b" && e.a === 10 && e.b === 10;
                for (let i = 0; i < 10; i++) f["p" + i] = i;
                const g = new Fields();
                const growthOk = f.p9 === 9 && g.x === 1 && g.y === 2 && g.z === 3 &&
                    Object.keys(g).join() === "x,y,z";
                const alt = { alt: 1 };
                Object.setPrototypeOf(Fields.prototype, alt);
                const m = new Fields();
                const protoOk = m.alt === 1 && Object.getPrototypeOf(m) === Fields.prototype &&
                    m.x === 1 && m.z === 3;
                Object.setPrototypeOf(Fields.prototype, Object.prototype);
                return arrowOk && fieldsOk && emptyOk && growthOk && protoOk;
            })()
            "#,
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class WithBody { a = 1; constructor() { this.b = 2; } }
            class WithParam { a = 1; constructor(x) {} }
            class Sub extends Fields { w = 4; }
            class RetObj { a = 1; constructor() { return { custom: 9 }; } }
            var negOk = true;
            for (let i = 0; i < 16; i++) {
                const b = new WithBody(), p = new WithParam(), s = new Sub(), r = new RetObj();
                negOk = negOk && b.a === 1 && b.b === 2 && p.a === 1 && s.x === 1 &&
                    s.w === 4 && r.custom === 9 && r.a === undefined;
            }
            negOk
            "#,
        ),
        "true"
    );
    if !cfg!(feature = "gc_zeal") {
        for name in ["WithBody", "WithParam", "Sub"] {
            let warm = alloc::format!("for (let i = 0; i < 16; i++) new {name}(); 0");
            eval(&mut engine, &warm);
            let state = plan_init_only(&engine, global_id(&engine, name));
            assert_eq!(state, Some(false));
        }
        eval(&mut engine, "for (let i = 0; i < 16; i++) new RetObj(); 0");
        let state = plan_init_only(&engine, global_id(&engine, "RetObj"));
        assert_ne!(state, Some(true));
    }
}

#[test]
fn reflect_construct_trivial_and_edge_cases() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class A {}
            function F() {}
            function RetPrim() { return 42; }
            function RetThis() { return this; }
            var warmOk = true;
            for (let i = 0; i < 32; i++) {
                const a1 = Reflect.construct(A, []);
                const a2 = Reflect.construct(A, [1, 2]);
                const a3 = Reflect.construct(A, [], A);
                const f = Reflect.construct(F, []);
                const rp = Reflect.construct(RetPrim, []);
                const rt = Reflect.construct(RetThis, []);
                warmOk = warmOk && a1 instanceof A && a2 instanceof A && a3 instanceof A &&
                    Object.getPrototypeOf(a1) === A.prototype &&
                    Object.getPrototypeOf(a2) === A.prototype &&
                    Object.getPrototypeOf(a3) === A.prototype &&
                    f instanceof F && Object.getPrototypeOf(f) === F.prototype &&
                    rp instanceof RetPrim && rt instanceof RetThis && rt === rt;
            }
            warmOk
            "#,
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                class B {}
                class Sub extends A {}
                const custom = Reflect.construct(A, [], B);
                const customOk = Object.getPrototypeOf(custom) === B.prototype &&
                    custom instanceof B && !(custom instanceof A);
                let badNewTarget = 0;
                for (const nt of [undefined, {}]) { try { Reflect.construct(A, [], nt); } catch (e) { if (e instanceof TypeError) badNewTarget++; } }
                let badArgs = 0;
                try { Reflect.construct(A); } catch (e) { if (e instanceof TypeError) badArgs++; }
                for (const args of [null, 1, "x"]) { try { Reflect.construct(A, args); } catch (e) { if (e instanceof TypeError) badArgs++; } }
                let counter = 0;
                const arrayLike = { length: 2, get 0() { counter++; return 1; }, get 1() { counter++; return 2; } };
                Reflect.construct(F, arrayLike);
                const getterOk = counter === 2;
                counter = 0;
                const sparse = []; sparse.length = 1; const proto = [];
                Object.defineProperty(proto, 0, { get() { counter++; return 9; } }); Object.setPrototypeOf(sparse, proto);
                Reflect.construct(F, sparse);
                const sparseOk = counter === 1;
                const oldF = F.prototype, newF = { changed: 1 }; F.prototype = newF;
                const mutated = Reflect.construct(F, []);
                const mutatedOk = Object.getPrototypeOf(mutated) === newF && mutated instanceof F;
                F.prototype = oldF;
                function G() {}
                for (let i = 0; i < 16; i++) Reflect.construct(G, []);
                G.prototype = null;
                const g = Reflect.construct(G, []);
                const gOk = Object.getPrototypeOf(g) === Object.prototype;
                const obj = { custom: 3 };
                function RetObj() { return obj; }
                const retObj = Reflect.construct(RetObj, []);
                const sub = Reflect.construct(Sub, []);
                return customOk && badNewTarget === 2 && badArgs === 4 && getterOk &&
                    sparseOk && mutatedOk && gOk && retObj === obj && sub instanceof Sub &&
                    sub instanceof A;
            })()
            "#,
        ),
        "true"
    );
}

#[test]
fn new_target_and_init_only_eviction_lazy_clone_and_gc() {
    let check = "new EqUndef() instanceof EqUndef && new Arrow().click() === 0";
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemCodeStore::default());
    let shared: Arc<dyn CodeStore + Send + Sync> = store.clone();
    engine.realm_mut().vm.set_code_store(shared);
    eval(
        &mut engine,
        r#"
        class EqUndef { constructor() { if (new.target === undefined) throw 1; } }
        class Arrow { n = 0; click = () => this.n; }
        for (let i = 0; i < 16; i++) { new EqUndef(); new Arrow(); }
        0
        "#,
    );
    let eq = global_id(&engine, "EqUndef");
    let arrow = global_id(&engine, "Arrow");
    let (eq_chunk, init_chunk, child_chunks) = {
        let vm = &mut engine.realm_mut().vm;
        let (_, eq_chunk, _) = super::super::super::start::closure_parts(vm, eq).expect("eq chunk");
        let target = super::super::resolve_field_init_target(vm, arrow).expect("init target");
        let chunk = target.chunk;
        let children = vm
            .chunks
            .get(chunk)
            .and_then(|c| c.as_resident())
            .map(|body| body.child_chunks().to_vec())
            .unwrap_or_default();
        (eq_chunk, chunk, children)
    };
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(vm.evict_chunk(eq_chunk, store.as_ref()).expect("evict eq"));
        assert!(
            vm.evict_chunk(init_chunk, store.as_ref())
                .expect("evict init")
        );
        for &child in &child_chunks {
            let _ = vm.evict_chunk(child, store.as_ref()).expect("evict child");
        }
        vm.chunks.note_eviction();
    }
    assert_eq!(eval(&mut engine, check), "true");

    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"
        class EqUndef { constructor() { if (new.target === undefined) throw 1; } }
        class Arrow { n = 0; click = () => this.n; }
        for (let i = 0; i < 16; i++) { new EqUndef(); new Arrow(); }
        0
        "#,
    );
    let mut cloned = engine.realm().vm.clone();
    assert!(cloned.call_cache.new_target_trivial().is_none());
    assert!(cloned.call_cache.field_init_plans().is_none());
    let cloned_ok = cloned
        .eval_source(check, &mut DefaultHost)
        .expect("cloned eval")
        .as_bool();
    assert_eq!(cloned_ok, Some(true));
    assert_eq!(eval(&mut engine, check), "true");
    let mut lazy = Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        eval(
            &mut lazy,
            r#"
            class EqUndef { constructor() { if (new.target === undefined) throw 1; } }
            class Arrow { n = 0; click = () => this.n; }
            class A {}
            var lazyOk = true;
            for (let i = 0; i < 16; i++) { lazyOk = lazyOk && new EqUndef() instanceof EqUndef && new Arrow().click() === 0 && Reflect.construct(A, []) instanceof A; }
            lazyOk
            "#,
        ),
        "true"
    );
    let mut engine = Engine::new().expect("gc");
    let count = if cfg!(feature = "gc_zeal") { 100 } else { 2000 };
    let stress = r#"
        class EqUndef { constructor() { if (new.target === undefined) throw 1; } }
        class Arrow { n = 0; click = () => this.n; }
        class A {}
        for (let i = 0; i < 16; i++) { new EqUndef(); new Arrow(); Reflect.construct(A, []); }
        globalThis.kept = [];
        for (let i = 0; i < COUNT; i++) {
            const e = new EqUndef(), a = new Arrow(), r = Reflect.construct(A, []);
            if (i % 50 === 0) { e.tag = i; a.n = i; a.tag = "a" + i; r.tag = i; kept.push([e, a, r]); }
        }
        0
        "#
    .replace("COUNT", &alloc::format!("{count}"));
    eval(&mut engine, &stress);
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
            kept.every(([e, a, r], idx) => {
                const i = idx * 50;
                return e.tag === i && a.n === i && a.click() === i && a.tag === "a" + i && r.tag === i;
            })
            "#,
        ),
        "true"
    );
}
