// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use std::sync::{Arc, Mutex};

use crate::atom::Atom;
use crate::error::{ErrorKind, TerminationReason};
use crate::heap::SlabClass;
use crate::host::{CodeStore, HostHandle, HostHooks};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

use super::{
    DerivedCtorEntry, KIND_DEFAULT_JS_BASE, KIND_EMPTY, SUPER_EMPTY, SUPER_JS_FLAT,
    SUPER_JS_TRIVIAL, SuperCtorEntry, derived_slot,
};

fn eval(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn eval_true(source: &str) {
    let result = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
    assert_eq!(result, "true", "{source}");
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

fn derived_entry(engine: &Engine, id: ObjectId) -> Option<DerivedCtorEntry> {
    let vm = &engine.realm().vm;
    let table = vm.call_cache.derived_ctors()?;
    let entry = table[derived_slot(id)];
    (entry.kind != KIND_EMPTY && entry.callee_raw == id.raw()).then_some(entry)
}

fn super_entry(engine: &Engine, id: ObjectId) -> Option<SuperCtorEntry> {
    let vm = &engine.realm().vm;
    let table = vm.call_cache.super_ctors()?;
    let entry = table[derived_slot(id)];
    (entry.kind != SUPER_EMPTY && entry.closure_raw == id.raw()).then_some(entry)
}

#[derive(Default)]
struct HostCtor {
    targets: Vec<Option<ObjectId>>,
}

impl HostHooks<Vm> for HostCtor {
    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, crate::error::JsError> {
        if key == Atom::PROTOTYPE {
            return Ok(vm
                .intrinsics
                .object_proto
                .map_or(Value::UNDEFINED, Value::from_object));
        }
        Ok(Value::UNDEFINED)
    }

    fn host_construct(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        new_target: Value,
        args: &[Value],
    ) -> Result<Value, crate::error::JsError> {
        self.targets.push(new_target.as_object());
        let value = vm.alloc_plain_object(SlabClass::Class2, ShapeId::EMPTY);
        vm.root_temp(value);
        let id = value.as_object().expect("host object");
        let atom = vm.intern("hostArg");
        let shape = vm
            .heap
            .shapes
            .transition(ShapeId::EMPTY, atom, PropertyFlags::DEFAULT);
        vm.heap.set_shape(id, shape);
        vm.heap
            .set_inline_value(id, 0, args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(value)
    }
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
fn default_derived_forwarding_single_and_multi_hop_new_target_and_fields() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class Model { name = "m"; items = []; constructor(id) { this.id = id; } }
            class E extends Model {}
            class F extends E {}
            class BaseNT { constructor(v) { this.v = v; this.nt = new.target; } }
            class MidNT extends BaseNT {}
            class LeafNT extends MidNT {}
            class DerivedParent extends BaseNT { constructor(v) { super(v); this.dnt = new.target; } }
            class DefaultOfDerived extends DerivedParent {}
            var log = [];
            class OrdBase { a = (log.push("a"), 1); constructor() { log.push("base"); } }
            class OrdMid extends OrdBase {}
            class OrdSub extends OrdMid { b = (log.push("b"), 2); constructor() { super(); log.push("sub"); } }
            class RetObj { constructor(v) { return { custom: v }; } }
            class SubRet extends RetObj {}
            class SubRetFields extends RetObj { extra = 9; constructor(v) { super(v); this.after = 10; } }
            var warmOk = true;
            for (let i = 0; i < 16; i++) {
                const e = new E(i), f = new F(i);
                warmOk = warmOk && e.id === i && f.id === i && e.name === "m" && f.name === "m";
                const m = new MidNT(i), l = new LeafNT(i);
                const dp = new DerivedParent(i), dd = new DefaultOfDerived(i);
                warmOk = warmOk && m.nt === MidNT && l.nt === LeafNT &&
                    dp.nt === DerivedParent && dp.dnt === DerivedParent &&
                    dd.nt === DefaultOfDerived && dd.dnt === DefaultOfDerived;
                new OrdSub();
                new SubRet(i);
                new SubRetFields(i);
            }
            log.length = 0;
            warmOk
            "#,
        ),
        "true"
    );
    if !cfg!(feature = "gc_zeal") {
        let e = global_id(&engine, "E");
        let f = global_id(&engine, "F");
        let ee = derived_entry(&engine, e).expect("E derived entry");
        assert_eq!(ee.kind, KIND_DEFAULT_JS_BASE);
        assert_eq!(ee.hops, 1);
        let fe = derived_entry(&engine, f).expect("F derived entry");
        assert_eq!(fe.kind, KIND_DEFAULT_JS_BASE);
        assert_eq!(fe.hops, 2);
    }
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                const e = new E(7), f = new F(8);
                const ok1 = e.name === "m" && f.name === "m" && e.id === 7 && f.id === 8 &&
                    e.items !== f.items && e instanceof E && e instanceof Model &&
                    f instanceof F && f instanceof E && f instanceof Model &&
                    Object.getPrototypeOf(e) === E.prototype &&
                    Object.getPrototypeOf(f) === F.prototype;
                const m = new MidNT(1), l = new LeafNT(2), dd = new DefaultOfDerived(3);
                const ok2 = m.nt === MidNT && l.nt === LeafNT &&
                    dd.nt === DefaultOfDerived && dd.dnt === DefaultOfDerived;
                function Other() {}
                const re = Reflect.construct(E, [4], Other);
                const rf = Reflect.construct(F, [5], Other);
                const rl = Reflect.construct(LeafNT, [6], Other);
                const rd = Reflect.construct(DefaultOfDerived, [7], Other);
                const ok3 = Object.getPrototypeOf(re) === Other.prototype && re.id === 4 &&
                    Object.getPrototypeOf(rf) === Other.prototype && rf.id === 5 &&
                    rl.nt === Other && Object.getPrototypeOf(rl) === Other.prototype &&
                    rd.nt === Other && rd.dnt === Other &&
                    Object.getPrototypeOf(rd) === Other.prototype;
                log.length = 0;
                new OrdSub();
                const ok4 = log.join(",") === "a,base,b,sub";
                const sr = new SubRet(5), srf = new SubRetFields(6);
                const ok5 = sr.custom === 5 && !(sr instanceof SubRet) &&
                    srf.custom === 6 && srf.extra === 9 && srf.after === 10;
                return [ok1, ok2, ok3, ok4, ok5].join(",");
            })()
            "#,
        ),
        "true,true,true,true,true"
    );
}

#[test]
fn derived_and_super_set_prototype_of_proxy_bound_host_and_non_ctor() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class A { constructor(x) { this.a = x; } }
            class E extends A {}
            class B extends A { constructor(x) { super(x); this.b = 1; } }
            class Other { constructor(x) { this.other = x * 2; } }
            for (let i = 0; i < 16; i++) { new E(i); new B(i); }
            0
            "#,
        ),
        "0"
    );
    if !cfg!(feature = "gc_zeal") {
        let e = global_id(&engine, "E");
        let b = global_id(&engine, "B");
        assert_eq!(
            derived_entry(&engine, e).expect("E derived entry").kind,
            KIND_DEFAULT_JS_BASE
        );
        assert_eq!(
            super_entry(&engine, b).expect("B super entry").kind,
            SUPER_JS_FLAT
        );
    }
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                Object.setPrototypeOf(E, Other);
                Object.setPrototypeOf(B, Other);
                const e = new E(4), b = new B(4);
                return e.other === 8 && !("a" in e) &&
                    b.other === 8 && b.b === 1 && !("a" in b);
            })()
            "#,
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                class Base1 { constructor(x) { this.tag = "b1:" + x; } }
                class Mid1 extends Base1 {}
                class Leaf1 extends Mid1 {}
                class SubMid extends Mid1 { constructor(x) { super(x); this.sub = true; } }
                for (let i = 0; i < 16; i++) { new Leaf1(i); new SubMid(i); }
                class Base2 { constructor(x) { this.tag = "b2:" + x; } }
                Object.setPrototypeOf(Mid1, Base2);
                const l = new Leaf1(3), s = new SubMid(3);
                return l.tag === "b2:3" && s.tag === "b2:3" && s.sub === true;
            })()
            "#,
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                const hits = [];
                function PBase() {}
                PBase.prototype = {};
                const P = new Proxy(PBase, {
                    construct(t, args, nt) {
                        hits.push(nt === SubP);
                        return { px: args[0], ntMatch: nt === SubP };
                    },
                });
                class SubP extends P {}
                for (let i = 0; i < 16; i++) new SubP(i);
                const sp = new SubP(7);
                const okP1 = sp.px === 7 && sp.ntMatch === true;
                Object.setPrototypeOf(E, P);
                const e2 = new E(9);
                const okP2 = e2.px === 9 && e2.ntMatch === false;
                Object.setPrototypeOf(B, P);
                const b2 = new B(10);
                const okP3 = b2.px === 10 && b2.ntMatch === false && b2.b === 1;
                function BoundBase(a, b) { this.sum = a + b; }
                const Bound10 = BoundBase.bind(null, 10);
                Bound10.prototype = BoundBase.prototype;
                class SubBound extends Bound10 {}
                for (let i = 0; i < 16; i++) new SubBound(i);
                const sb = new SubBound(5);
                const okB1 = sb.sum === 15;
                Object.setPrototypeOf(B, Bound10);
                const b3 = new B(5);
                const okB2 = b3.sum === 15 && b3.b === 1;
                Object.setPrototypeOf(E, () => {});
                Object.setPrototypeOf(B, null);
                let eErr = "", bErr = "";
                try { new E(1); } catch (e) { eErr = e.name; }
                try { new B(1); } catch (e) { bErr = e.name; }
                return [okP1, okP2, okP3, okB1, okB2, hits.includes(true),
                    eErr === "TypeError" && bErr === "TypeError"].every(Boolean);
            })()
            "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class JsParent { constructor(v) { this.js = v; } }
            class WarmedDerived extends JsParent {}
            for (let i = 0; i < 16; i++) new WarmedDerived(i);
            0
            "#,
        ),
        "0"
    );
    let host_parent = {
        let vm = &mut engine.realm_mut().vm;
        let value = vm.alloc_host_object(HostHandle::new(1), true);
        vm.root_temp(value);
        let atom = vm.intern("HostParent");
        vm.declare_global(atom, value, true);
        value
    };
    assert!(host_parent.is_object());
    let mut host = HostCtor::default();
    let result = {
        let vm = &mut engine.realm_mut().vm;
        vm.eval_source(
            r#"
            class SubHost extends HostParent {}
            class SubHostExplicit extends HostParent { constructor(v) { super(v); this.sub = 1; } }
            Object.setPrototypeOf(WarmedDerived, HostParent);
            const a = new SubHost(11);
            const b = new SubHostExplicit(12);
            const c = new WarmedDerived(13);
            [a.hostArg === 11, b.hostArg === 12, b.sub === 1, c.hostArg === 13].every(Boolean)
            "#,
            &mut host,
        )
        .expect("host eval")
    };
    assert_eq!(result.as_bool(), Some(true));
    let sub_host = global_id(&engine, "SubHost");
    let sub_explicit = global_id(&engine, "SubHostExplicit");
    let warmed = global_id(&engine, "WarmedDerived");
    assert_eq!(
        host.targets,
        vec![Some(sub_host), Some(sub_explicit), Some(warmed)]
    );
}

#[test]
fn flat_and_trivial_super_fields_args_setters_readonly_outgrow_and_errors() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class Empty {}
            class SubEmpty extends Empty { constructor(x) { super(); this.x = x; } }
            class Flat1 { constructor(a) { this.a = a; } }
            class SubFlat extends Flat1 { constructor(a) { super(a); this.b = 1; } }
            class Flat2 { constructor(a, b) { this.a = a; this.b = b; } }
            class SubFlat2 extends Flat2 { constructor(a, b) { super(a, b); this.c = 3; } }
            class Flat5 { constructor(a, b, c, d, e) { this.a = a; this.b = b; this.c = c; this.d = d; this.e = e; } }
            class SubFlat5 extends Flat5 { constructor(a, b, c, d, e) { super(a, b, c, d, e); this.f = 6; } }
            class D extends Flat2 { f = 9; }
            class DupSuper extends Flat1 { constructor(x, twice) { super(x); if (twice) super(x); } }
            var warmOk = true;
            for (let i = 0; i < 16; i++) {
                const se = new SubEmpty(i);
                const s1 = new SubFlat(i);
                const s2 = new SubFlat2(i, i + 1);
                const s5 = new SubFlat5(i, i + 1, i + 2, i + 3, i + 4);
                const d = new D(i, i + 1);
                const dup = new DupSuper(i, false);
                warmOk = warmOk && se.x === i && s1.a === i && s1.b === 1 &&
                    s2.a === i && s2.b === i + 1 && s2.c === 3 &&
                    s5.a === i && s5.e === i + 4 && s5.f === 6 &&
                    d.a === i && d.b === i + 1 && d.f === 9 &&
                    dup.a === i && dup.b === undefined;
            }
            warmOk
            "#,
        ),
        "true"
    );
    if !cfg!(feature = "gc_zeal") {
        let empty = global_id(&engine, "SubEmpty");
        let flat1 = global_id(&engine, "SubFlat");
        let flat2 = global_id(&engine, "SubFlat2");
        let flat5 = global_id(&engine, "SubFlat5");
        assert_eq!(
            super_entry(&engine, empty).expect("SubEmpty entry").kind,
            SUPER_JS_TRIVIAL
        );
        assert_eq!(
            super_entry(&engine, flat1).expect("SubFlat entry").kind,
            SUPER_JS_FLAT
        );
        assert_eq!(
            super_entry(&engine, flat2).expect("SubFlat2 entry").kind,
            SUPER_JS_FLAT
        );
        assert_eq!(
            super_entry(&engine, flat5).expect("SubFlat5 entry").kind,
            SUPER_JS_FLAT
        );
    }
    assert_eq!(
        eval(
            &mut engine,
            r#"
            (() => {
                const se = new SubEmpty(3);
                const s1 = new SubFlat(1), s1m = new SubFlat(), s1e = new SubFlat(5, 6, 7);
                const s2 = new SubFlat2(1, 2), s2m = new SubFlat2(1);
                const s5 = new SubFlat5(1, 2, 3, 4, 5), s5m = new SubFlat5(1, 2);
                const d = new D(4, 5), dm = new D(4);
                function Other() {}
                const rf = Reflect.construct(SubFlat, [1, 2], Other);
                let dupErr = "";
                try { new DupSuper(1, true); } catch (e) { dupErr = e.name; }
                return [
                    se.x === 3,
                    s1.a === 1 && s1.b === 1,
                    s1m.a === undefined && s1m.b === 1,
                    s1e.a === 5 && s1e.b === 1,
                    s2.a === 1 && s2.b === 2 && s2.c === 3,
                    s2m.a === 1 && s2m.b === undefined && s2m.c === 3,
                    s5.a === 1 && s5.e === 5 && s5.f === 6,
                    s5m.a === 1 && s5m.b === 2 && s5m.c === undefined &&
                        s5m.d === undefined && s5m.e === undefined && s5m.f === 6,
                    d.a === 4 && d.b === 5 && d.f === 9,
                    dm.a === 4 && dm.b === undefined && dm.f === 9,
                    rf.a === 1 && rf.b === 1 &&
                        Object.getPrototypeOf(rf) === Other.prototype,
                    dupErr === "ReferenceError",
                ].every(Boolean);
            })()
            "#,
        ),
        "true"
    );

    for (target, base, sub, field) in [
        ("SubA.prototype", "BaseA", "SubA", "flatField"),
        ("BaseB.prototype", "BaseB", "SubB", "flatField"),
        ("Object.prototype", "BaseC", "SubC", "flatField"),
    ] {
        let source = format!(
            r#"
            (() => {{
                function {base}(a) {{ this.{field} = a; }}
                class {sub} extends {base} {{ constructor(a) {{ super(a); this.b = 1; }} }}
                for (let i = 0; i < 16; i++) new {sub}(i);
                let captured = null, calls = 0, message = "", stackHasBase = false;
                Object.defineProperty({target}, "{field}", {{
                    set(v) {{ calls++; captured = this; throw new Error("boom"); }},
                    configurable: true,
                }});
                try {{ new {sub}(7); }}
                catch (e) {{ message = e.message; stackHasBase = String(e.stack).includes("Base"); }}
                if ("{target}" === "Object.prototype") delete Object.prototype.{field};
                return message === "boom" && calls === 1 && captured &&
                    !Object.prototype.hasOwnProperty.call(captured, "{field}") && stackHasBase;
            }})()
            "#
        );
        eval_true(&source);
    }
    eval_true(
        r#"
        (() => {
            class BaseR { constructor(a) { this.a = a; } }
            class SubR extends BaseR { constructor(a) { super(a); this.b = 1; } }
            for (let i = 0; i < 16; i++) new SubR(i);
            Object.defineProperty(SubR.prototype, "a", {
                value: 1, writable: false, configurable: true,
            });
            let name = "";
            try { new SubR(5); } catch (e) { name = e.name; }
            return name === "TypeError";
        })()
        "#,
    );
    eval_true(
        r#"
        (() => {
            class BaseP { constructor(a) { this.a = a; } }
            class SubP extends BaseP { constructor(a) { super(a); this.b = 1; } }
            for (let i = 0; i < 16; i++) new SubP(i);
            function NT1() {}
            NT1.prototype = { tag: "new" };
            function NT2() {}
            NT2.prototype = 5;
            const r1 = Reflect.construct(SubP, [1], NT1);
            const r2 = Reflect.construct(SubP, [1], NT2);
            return r1.a === 1 && r1.b === 1 && r1.tag === "new" &&
                Object.getPrototypeOf(r1) === NT1.prototype &&
                r2.a === 1 && r2.b === 1 &&
                Object.getPrototypeOf(r2) === Object.prototype;
        })()
        "#,
    );

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        eval(
            &mut engine,
            r#"
            class BaseG { constructor(a) { this.a = a; } }
            class SubG extends BaseG { constructor(a) { super(a); this.b = 1; } }
            for (let i = 0; i < 16; i++) new SubG(i);
            0
            "#,
        ),
        "0"
    );
    let sub_g = global_id(&engine, "SubG");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            super_entry(&engine, sub_g).expect("SubG entry").kind,
            SUPER_JS_FLAT
        );
    }
    eval(
        &mut engine,
        r#"
        const g = new SubG(1);
        g.c = 3; g.d = 4; g.e = 5; g.f = 6; g.g = 7; g.h = 8; g.i = 9; g.j = 10;
        0
        "#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(super_entry(&engine, sub_g).is_none());
    }
    assert_eq!(
        eval(
            &mut engine,
            "globalThis.afterGrow = new SubG(1); afterGrow.a === 1 && afterGrow.b === 1"
        ),
        "true"
    );
    if !cfg!(feature = "gc_zeal") {
        let after = global_id(&engine, "afterGrow");
        assert!(engine.realm().vm.heap.inline_cap(after) >= 4);
    }
}

#[test]
fn derived_and_super_caches_survive_gc_eviction_lazy_clone_epoch_wrap_and_fuel() {
    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"
        class Model { constructor(id) { this.id = id; } }
        class E extends Model {}
        class A { constructor(x) { this.a = x; } }
        class B extends A { constructor(x) { super(x); this.b = 1; } }
        globalThis.kept = [];
        for (let i = 0; i < 16; i++) { new E(i); new B(i); }
        for (let i = 0; i < 2000; i++) {
            const e = new E(i), b = new B(i);
            if (i % 50 === 0) {
                e.tag = "s" + i; e.obj = { i };
                b.tag = "t" + i; b.obj = { i };
                globalThis.kept.push([e, b]);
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
            kept.every(([e, b], idx) => {
                const i = idx * 50;
                return e.id === i && e.tag === "s" + i && e.obj.i === i &&
                    b.a === i && b.b === 1 && b.tag === "t" + i && b.obj.i === i;
            })
            "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemCodeStore::default());
    let shared: Arc<dyn CodeStore + Send + Sync> = store.clone();
    engine.realm_mut().vm.set_code_store(shared);
    eval(
        &mut engine,
        r#"
        class Model { constructor(id) { this.id = id; } }
        class E extends Model {}
        class A { constructor(x) { this.a = x; } }
        class B extends A { constructor(x) { super(x); this.b = 1; } }
        for (let i = 0; i < 16; i++) { new E(i); new B(i); }
        0
        "#,
    );
    let model_id = global_id(&engine, "Model");
    let a_id = global_id(&engine, "A");
    let (model_chunk, a_chunk) = {
        let vm = &engine.realm().vm;
        (
            crate::vm::call::closure_parts(vm, model_id)
                .expect("Model parts")
                .1,
            crate::vm::call::closure_parts(vm, a_id).expect("A parts").1,
        )
    };
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(
            vm.evict_chunk(model_chunk, store.as_ref())
                .expect("evict Model")
        );
        assert!(vm.evict_chunk(a_chunk, store.as_ref()).expect("evict A"));
        vm.chunks.note_eviction();
    }
    assert_eq!(
        eval(
            &mut engine,
            "new E(9).id === 9 && new B(10).a === 10 && new B(10).b === 1",
        ),
        "true"
    );

    let mut lazy = Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        eval(
            &mut lazy,
            r#"
            class Model { constructor(id) { this.id = id; } }
            class E extends Model {}
            class A { constructor(x) { this.a = x; } }
            class B extends A { constructor(x) { super(x); this.b = 1; } }
            0
            "#,
        ),
        "0"
    );
    assert_eq!(
        eval(
            &mut lazy,
            "new E(1).id === 1 && new B(2).a === 2 && new B(2).b === 1"
        ),
        "true"
    );
    assert_eq!(
        eval(
            &mut lazy,
            "new E(3).id === 3 && new B(4).a === 4 && new B(4).b === 1"
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"
        class Model { constructor(id) { this.id = id; } }
        class E extends Model {}
        class A { constructor(x) { this.a = x; } }
        class B extends A { constructor(x) { super(x); this.b = 1; } }
        class Other { constructor(x) { this.other = x * 2; } }
        for (let i = 0; i < 16; i++) { new E(i); new B(i); }
        0
        "#,
    );
    let mut cloned = engine.realm().vm.clone();
    assert!(cloned.call_cache.derived_ctors().is_none());
    assert!(cloned.call_cache.super_ctors().is_none());
    assert_eq!(
        eval(
            &mut engine,
            r#"
            Object.setPrototypeOf(E, Other);
            Object.setPrototypeOf(B, Other);
            new E(1).other === 2 && new B(1).other === 2 && new B(1).b === 1
            "#,
        ),
        "true"
    );
    let cloned_ok = cloned
        .eval_source(
            "new E(1).id === 1 && new B(1).a === 1 && new B(1).b === 1",
            &mut DefaultHost,
        )
        .expect("cloned eval")
        .as_bool();
    assert_eq!(cloned_ok, Some(true));

    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"
        class Base { constructor(a) { this.a = a; } }
        class Mid extends Base {}
        class Sub extends Mid { constructor(a) { super(a); this.b = 1; } }
        class Other { constructor(a) { this.other = a * 2; } }
        for (let i = 0; i < 16; i++) new Sub(i);
        0
        "#,
    );
    engine
        .realm_mut()
        .vm
        .heap
        .shapes
        .set_global_proto_epoch_u32_for_test(u32::MAX - 1);
    assert_eq!(
        eval(
            &mut engine,
            r#"
            Object.setPrototypeOf(Mid, Other);
            const s = new Sub(5);
            s.other === 10 && s.b === 1 && s.a === undefined
            "#,
        ),
        "true"
    );

    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"
        class ModelF { constructor(id) { this.id = id; } }
        class EF extends ModelF {}
        class FF extends EF {}
        class BaseF { constructor(a) { this.a = a; } }
        class MidF extends BaseF {}
        class SubF extends MidF { constructor(a) { super(a); this.b = 1; } }
        for (let i = 0; i < 16; i++) { new FF(i); new SubF(i); }
        0
        "#,
    );
    for source in [
        "for (let i = 0; i < 100000; i++) new FF(); 0",
        "for (let i = 0; i < 100000; i++) new SubF(i); 0",
    ] {
        {
            let vm = &mut engine.realm_mut().vm;
            vm.reset_fuel(50);
        }
        let error = engine.eval_script(source).expect_err("fuel");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(
            engine.realm().vm.termination_reason(),
            Some(TerminationReason::FuelExhausted)
        );
        engine.realm_mut().vm.reset_fuel(u64::MAX);
    }
}
