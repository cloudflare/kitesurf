// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cached inherited method targets are checked across hits, polymorphism, GC, and edge cases.
//! Cases assert exact JS results alongside IC kind and absence of slow-path misses.

use alloc::string::String;
use alloc::vec::Vec;

use crate::compiler::bytecode::{IcKind, InlineCache};
use crate::counters::{Event, total};
use crate::value::{ChunkId, Value};
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn function_chunk(vm: &Vm, name: &str) -> ChunkId {
    let atom = vm.atoms.find(name).expect("atom");
    let value = vm.global_binding(atom).expect("global").value;
    let id = value.as_object().expect("closure");
    crate::vm::call::closure_parts(vm, id)
        .expect("closure parts")
        .1
}

fn find_ic(vm: &Vm, name: &str, kind: IcKind) -> Option<InlineCache> {
    let chunk = function_chunk(vm, name);
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .and_then(|body| body.ics.iter().find(|cache| cache.kind() == kind).copied())
}

fn has_ic_kind(vm: &Vm, name: &str, kind: IcKind) -> bool {
    find_ic(vm, name, kind).is_some()
}

fn method_pic_entries(vm: &Vm, name: &str) -> Vec<(u32, IcKind, u32)> {
    let chunk = function_chunk(vm, name);
    let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
        return Vec::new();
    };
    for cache in body.ics.iter() {
        if cache.kind() != IcKind::Polymorphic {
            continue;
        }
        let Some(table) = body.pics.get(cache.slot_or_pic() as usize) else {
            continue;
        };
        return (0..table.len())
            .map(|index| {
                let entry = table.entry(index);
                let kind = IcKind::from_raw((entry.aux() & 0xFF) as u8);
                (entry.shape().0, kind, entry.slot_or_target)
            })
            .collect();
    }
    Vec::new()
}

const METHOD_SETUP: &str = r#"
    var proto = { step(x) { return this.tag + ':' + x; } };
    function make(tag, extra) {
        const o = Object.create(proto);
        o.tag = tag;
        for (let i = 0; i < extra; i++) o['k' + i] = i;
        return o;
    }
    var mono = make(0, 0);
    var poly = [make(1, 0), make(2, 1), make(3, 2), make(4, 3)];
    function callMono(o, x) { return o.step(x); }
    function callPoly(o, x) { return o.step(x); }
    var kept = [];
    function churn() { for (let i = 0; i < 400; i++) kept[i % 13] = { i: i, s: 'v' + i }; }
"#;

fn warm_method_sites(engine: &mut Engine) {
    let warm = "for (let i = 0; i < 3; i++) { \
        callMono(mono, 1); \
        for (let j = 0; j < 4; j++) callPoly(poly[j], j); \
    }";
    run(engine, warm);
}

#[test]
fn monomorphic_proto_method_stays_fast_and_invalidates_on_write_delete_shadow_and_getter() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        var calls = 0;
        function makeMethod(tag) {
            let c0 = tag;
            return function stepImpl(x) { calls++; return c0 + ':' + this.id + ':' + x; };
        }
        class Base { constructor(id) { this.id = id; } }
        Base.prototype.step = makeMethod('v');
        class Mid extends Base {}
        class Leaf extends Mid {}
        var inst = new Leaf(10);
        var original = inst.step;
        function callIt(o, x) { return o.step(x); }
    "#;
    let paths = super::slow_paths(&mut engine, setup, "callIt(inst, 3)");
    assert_eq!(paths, super::NONE);
    assert_eq!(run(&mut engine, "callIt(inst, 3)"), "v:10:3");
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callIt", IcKind::ProtoMethod));
        assert!(vm.call_cache.methods_ref().is_some());
    }
    assert_eq!(
        run(
            &mut engine,
            "Base.prototype.step = function (x) { return 'mut:' + this.id + ':' + x }; \
             callIt(inst, 4)"
        ),
        "mut:10:4"
    );
    assert_eq!(
        run(
            &mut engine,
            "delete Base.prototype.step; \
             (() => { try { callIt(inst, 5); return 'none' } catch (e) { return e.name } })()"
        ),
        "TypeError"
    );
    assert_eq!(
        run(
            &mut engine,
            "Base.prototype.step = original; callIt(inst, 6)"
        ),
        "v:10:6"
    );
    assert_eq!(
        run(
            &mut engine,
            "inst.step = function (x) { return 'own:' + this.id + ':' + x }; \
             callIt(inst, 7)"
        ),
        "own:10:7"
    );
    assert_eq!(
        run(&mut engine, "delete inst.step; callIt(inst, 8)"),
        "v:10:8"
    );
    assert_eq!(
        run(
            &mut engine,
            "Object.defineProperty(Base.prototype, 'step', { \
                 configurable: true, \
                 get() { return function (x) { return 'get:' + this.id + ':' + x } }, \
             }); \
             callIt(inst, 9)"
        ),
        "get:10:9"
    );
    assert_eq!(
        run(
            &mut engine,
            "Object.defineProperty(Base.prototype, 'step', { \
                 configurable: true, writable: true, value: original, \
             }); \
             callIt(inst, 10)"
        ),
        "v:10:10"
    );
    assert_eq!(
        run(
            &mut engine,
            "Object.setPrototypeOf(inst, { step(x) { return 'new:' + this.id + ':' + x } }); \
             callIt(inst, 11)"
        ),
        "new:10:11"
    );
}

fn generic_shapes_setup() -> &'static str {
    r#"
        var proto = { step(x) { return this.tag + ':' + x; } };
        var objs = [];
        for (let i = 0; i < 9; i++) {
            const o = Object.create(proto);
            o.tag = i;
            for (let j = 0; j < i; j++) o['k' + j] = j;
            objs.push(o);
        }
        function callStep(o, x) { return o.step(x); }
    "#
}

#[test]
fn polymorphic_proto_method_two_four_eight_and_megamorphic() {
    let mut engine = Engine::new().expect("engine");
    let paths = super::slow_paths(
        &mut engine,
        generic_shapes_setup(),
        "for (let j = 0; j < 2; j++) callStep(objs[j], j);",
    );
    assert_eq!(paths, super::NONE);
    assert_eq!(
        run(
            &mut engine,
            "[callStep(objs[0], 10), callStep(objs[1], 11)].join()"
        ),
        "0:10,1:11"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callStep", IcKind::Polymorphic));
        let entries = method_pic_entries(vm, "callStep");
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .all(|(_, kind, _)| *kind == IcKind::ProtoMethod)
        );
    }

    let mut engine = Engine::new().expect("engine");
    let subclass_setup = r#"
        var baseProto = { step(x) { return 'base:' + this.id + ':' + x; } };
        function makeClass(tag) {
            function C(id) { this.id = id; this['f' + tag] = tag; }
            C.prototype = Object.create(baseProto);
            C.prototype.step = function (x) { return tag + ':' + this.id + ':' + x; };
            return C;
        }
        var C0 = makeClass(0), C1 = makeClass(1), C2 = makeClass(2), C3 = makeClass(3);
        var insts = [new C0(10), new C1(11), new C2(12), new C3(13)];
        function callStep(o, x) { return o.step(x); }
    "#;
    let paths = super::slow_paths(
        &mut engine,
        subclass_setup,
        "for (let j = 0; j < 4; j++) callStep(insts[j], j);",
    );
    assert_eq!(paths, super::NONE);
    assert_eq!(
        run(
            &mut engine,
            "[callStep(insts[0], 1), callStep(insts[1], 2), \
              callStep(insts[2], 3), callStep(insts[3], 4)].join()"
        ),
        "0:10:1,1:11:2,2:12:3,3:13:4"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callStep", IcKind::Polymorphic));
        let entries = method_pic_entries(vm, "callStep");
        assert_eq!(entries.len(), 4);
        assert!(
            entries
                .iter()
                .all(|(_, kind, _)| *kind == IcKind::ProtoMethod)
        );
    }

    let mut engine = Engine::new().expect("engine");
    let paths = super::slow_paths(
        &mut engine,
        generic_shapes_setup(),
        "for (let j = 0; j < 8; j++) callStep(objs[j], j);",
    );
    assert_eq!(paths, super::NONE);
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callStep", IcKind::Polymorphic));
        let entries = method_pic_entries(vm, "callStep");
        assert_eq!(entries.len(), 8);
        assert!(
            entries
                .iter()
                .all(|(_, kind, _)| *kind == IcKind::ProtoMethod)
        );
    }
    assert_eq!(run(&mut engine, "callStep(objs[8], 8)"), "8:8");
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callStep", IcKind::Megamorphic));
        assert!(!has_ic_kind(vm, "callStep", IcKind::Polymorphic));
    }
    assert_eq!(
        run(
            &mut engine,
            "(() => { const out = []; for (let i = 0; i < 9; i++) out.push(callStep(objs[i], i)); \
             return out.join(); })()"
        ),
        "0:0,1:1,2:2,3:3,4:4,5:5,6:6,7:7,8:8"
    );
}

#[test]
fn proto_method_refills_across_gc_without_read_misses() {
    let mut engine = Engine::new().expect("engine");
    run(&mut engine, METHOD_SETUP);
    run(
        &mut engine,
        "function runAfterGc() { \
            const a = callMono(mono, 2); \
            const p = []; \
            for (let j = 0; j < 4; j++) p.push(callPoly(poly[j], j + 10)); \
            return a + '|' + p.join(','); \
        }",
    );
    warm_method_sites(&mut engine);
    run(&mut engine, "runAfterGc()");
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callMono", IcKind::ProtoMethod));
        assert!(has_ic_kind(vm, "callPoly", IcKind::Polymorphic));
        assert_eq!(method_pic_entries(vm, "callPoly").len(), 4);
    }
    run(&mut engine, "churn()");
    let freed = engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(freed.objects_freed > 0 || cfg!(feature = "gc_zeal"));
    let before = total(Event::ReadMiss);
    let out = run(&mut engine, "runAfterGc()");
    assert_eq!(total(Event::ReadMiss) - before, 0);
    assert_eq!(out, "0:2|1:10,2:11,3:12,4:13");
}

#[test]
fn one_shape_many_prototypes_demotes_mono_and_poly_cleanly() {
    let mono_setup = r#"
        var p1 = { m() { return 'p1'; } };
        var p2 = { m() { return 'p2'; } };
        var o1 = Object.create(p1);
        var o2 = Object.create(p2);
        function callMono(o) { return o.m(); }
    "#;
    let mut engine = Engine::new().expect("engine");
    let paths = super::slow_paths(&mut engine, mono_setup, "callMono(o1); callMono(o2);");
    assert_eq!(paths, super::NONE);
    assert_eq!(
        run(&mut engine, "[callMono(o1), callMono(o2)].join()"),
        "p1,p2"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(find_ic(vm, "callMono", IcKind::ProtoConst).is_some());
    }

    let poly_setup = r#"
        var p1 = { m() { return 'p1:' + this.id; } };
        var p2 = { m() { return 'p2:' + this.id; } };
        var o1 = Object.create(p1);
        var o2 = Object.create(p2);
        var a = { id: 1, x: 1 };
        Object.setPrototypeOf(a, p1);
        var b = { id: 2, y: 2 };
        Object.setPrototypeOf(b, p2);
        var all = [o1, a, b, o2];
        function callPoly(o) { return o.m(); }
    "#;
    let mut engine = Engine::new().expect("engine");
    let paths = super::slow_paths(
        &mut engine,
        poly_setup,
        "for (let j = 0; j < 4; j++) callPoly(all[j]);",
    );
    assert_eq!(paths, super::NONE);
    assert_eq!(
        run(
            &mut engine,
            "[callPoly(o1), callPoly(a), callPoly(b), callPoly(o2)].join()"
        ),
        "p1:undefined,p1:1,p2:2,p2:undefined"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callPoly", IcKind::Polymorphic));
        let entries = method_pic_entries(vm, "callPoly");
        assert_eq!(entries.len(), 3);
        let empty_shape = crate::value::ShapeId::EMPTY.0;
        let matching: Vec<_> = entries
            .iter()
            .filter(|(shape, _, _)| *shape == empty_shape)
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].1, IcKind::ProtoConst);
    }

    let fresh_setup = r#"
        var addExtra = false;
        function runFresh(n) {
            class A { get(a) { return a; } }
            const o = new A();
            if (addExtra) o.extra = 1;
            let s = 0;
            for (let i = 0; i < n; i++) s += o.get(i);
            return s;
        }
    "#;
    let mut engine = Engine::new().expect("engine");
    run(&mut engine, fresh_setup);
    assert_eq!(run(&mut engine, "runFresh(4)"), "6");
    assert_eq!(run(&mut engine, "runFresh(4)"), "6");
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "runFresh", IcKind::ProtoMethod));
    }
    assert_eq!(run(&mut engine, "addExtra = true; runFresh(4)"), "6");
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "runFresh", IcKind::Polymorphic));
        let entries = method_pic_entries(vm, "runFresh");
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .all(|(_, kind, _)| *kind == IcKind::ProtoMethod)
        );
    }
    assert_eq!(run(&mut engine, "runFresh(4)"), "6");
}

#[test]
fn mixed_polymorphic_proto_own_and_native_methods() {
    let setup = r#"
        var inheritedProto = {
            tag(x, y) { return 'inh:' + x + ',' + y; },
            toString() { return 'inh-str'; },
        };
        var a = Object.create(inheritedProto);
        a.a = 1;
        var own = {
            b: 2,
            tag(x, y) { return 'own:' + x + ',' + y; },
            toString() { return 'own-str'; },
        };
        var nativeProto = { tag: Math.max, toString: Object.prototype.toString };
        var c = Object.create(nativeProto);
        c.c = 3;
        var mixed = [a, own, c];
        function callTag(o) { return o.tag(3, 4); }
        function callStr(o) { return o.toString(); }
    "#;
    let mut engine = Engine::new().expect("engine");
    let paths = super::slow_paths(
        &mut engine,
        setup,
        "for (let j = 0; j < 3; j++) { callTag(mixed[j]); callStr(mixed[j]); }",
    );
    assert_eq!(paths, super::NONE);
    assert_eq!(
        run(
            &mut engine,
            "[callTag(a), callTag(own), callTag(c), \
              callStr(a), callStr(own), callStr(c)].join('|')"
        ),
        "inh:3,4|own:3,4|4|inh-str|own-str|[object Object]"
    );
    let vm = &mut engine.realm_mut().vm;
    for name in ["callTag", "callStr"] {
        assert!(has_ic_kind(vm, name, IcKind::Polymorphic));
        let entries = method_pic_entries(vm, name);
        assert_eq!(entries.len(), 3);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _)| *kind == IcKind::ProtoMethod)
        );
        assert!(
            entries
                .iter()
                .any(|(_, kind, _)| *kind == IcKind::OwnInline)
        );
        assert!(
            entries
                .iter()
                .any(|(_, kind, _)| *kind == IcKind::ProtoConst)
        );
    }
}

#[test]
fn proto_method_lazy_eviction_epoch_wrap_clone_and_stack_overflow() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    run(&mut engine, METHOD_SETUP);
    for _ in 0..4 {
        warm_method_sites(&mut engine);
    }
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callMono", IcKind::ProtoMethod));
        assert!(has_ic_kind(vm, "callPoly", IcKind::Polymorphic));
    }
    assert_eq!(run(&mut engine, "callMono(mono, 5)"), "0:5");
    assert_eq!(run(&mut engine, "callPoly(poly[2], 6)"), "3:6");

    let mut engine = Engine::new().expect("engine");
    run(&mut engine, METHOD_SETUP);
    warm_method_sites(&mut engine);
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callMono", IcKind::ProtoMethod));
        assert!(has_ic_kind(vm, "callPoly", IcKind::Polymorphic));
        vm.chunks.note_eviction();
    }
    assert_eq!(run(&mut engine, "callMono(mono, 7)"), "0:7");
    assert_eq!(run(&mut engine, "callPoly(poly[2], 8)"), "3:8");
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callMono", IcKind::ProtoMethod));
        assert!(has_ic_kind(vm, "callPoly", IcKind::Polymorphic));
    }

    let mut engine = Engine::new().expect("engine");
    run(&mut engine, METHOD_SETUP);
    warm_method_sites(&mut engine);
    {
        let vm = &mut engine.realm_mut().vm;
        vm.chunks.set_evictions_for_test(u32::MAX - 1);
        vm.chunks.note_eviction();
        assert_eq!(vm.chunks.evictions(), u32::MAX);
    }
    assert_eq!(run(&mut engine, "callMono(mono, 9)"), "0:9");
    assert_eq!(run(&mut engine, "callPoly(poly[1], 10)"), "2:10");

    let mut engine = Engine::new().expect("engine");
    run(&mut engine, METHOD_SETUP);
    warm_method_sites(&mut engine);
    {
        let vm = &mut engine.realm_mut().vm;
        vm.heap
            .shapes
            .set_global_proto_epoch_u32_for_test(u32::MAX - 1);
        vm.heap.shapes.bump_all_proto_epochs();
        assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), u32::MAX);
        assert_eq!(vm.fresh_global_proto_epoch_u32(), 1);
        assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), 1);
        let entries = vm.call_cache.methods_ref().expect("methods");
        assert!(entries.iter().all(|entry| entry.expected_word0 == u64::MAX));
    }
    assert_eq!(run(&mut engine, "callMono(mono, 11)"), "0:11");
    assert_eq!(run(&mut engine, "callPoly(poly[2], 12)"), "3:12");
    {
        let vm = &mut engine.realm_mut().vm;
        let entries = vm.call_cache.methods_ref().expect("methods");
        assert!(entries.iter().any(|entry| entry.expected_word0 != u64::MAX));
        assert!(
            entries.iter().all(|entry| {
                entry.expected_word0 == u64::MAX || (entry.atom_epoch >> 32) < 100
            })
        );
    }

    let mut engine = Engine::new().expect("engine");
    run(&mut engine, METHOD_SETUP);
    warm_method_sites(&mut engine);
    let mut cloned = engine.realm().vm.clone();
    assert!(cloned.call_cache.methods_ref().is_none());
    let value = cloned
        .eval_source(
            "callMono(mono, 13) === '0:13' && callPoly(poly[2], 14) === '3:14'",
            &mut DefaultHost,
        )
        .expect("cloned");
    assert_eq!(value, Value::TRUE);

    let recursion_setup = r#"
        var proto = { recurse(n) { return n <= 0 ? 0 : this.recurse(n - 1); } };
        function make(tag, extra) {
            const o = Object.create(proto);
            o.tag = tag;
            for (let i = 0; i < extra; i++) o['k' + i] = i;
            return o;
        }
        var one = make(0, 0);
        var p1 = make(1, 0), p2 = make(2, 1);
        function callMonoRec(o, n) { return o.recurse(n); }
        function callPolyRec(o, n) { return o.recurse(n); }
    "#;
    let mut engine = Engine::new().expect("engine");
    run(&mut engine, recursion_setup);
    for _ in 0..3 {
        assert_eq!(run(&mut engine, "callMonoRec(one, 3)"), "0");
        assert_eq!(run(&mut engine, "callPolyRec(p1, 2)"), "0");
        assert_eq!(run(&mut engine, "callPolyRec(p2, 3)"), "0");
    }
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(has_ic_kind(vm, "callMonoRec", IcKind::ProtoMethod));
        assert!(has_ic_kind(vm, "callPolyRec", IcKind::Polymorphic));
    }
    assert_eq!(
        run(
            &mut engine,
            "(function () { \
                try { callMonoRec(one, 1000000000); return 'none' } \
                catch (e) { return e.name } \
            })()"
        ),
        "RangeError"
    );
    assert_eq!(
        run(
            &mut engine,
            "(function () { \
                try { callPolyRec(p2, 1000000000); return 'none' } \
                catch (e) { return e.name } \
            })()"
        ),
        "RangeError"
    );
}

#[test]
fn primitive_receivers_and_string_proto_fn_call_stay_spec_compliant() {
    let source = r#"
        Object.defineProperty(String.prototype, 'sloppy', {
            configurable: true,
            value: function () { return typeof this + ':' + String(this); },
        });
        Object.defineProperty(String.prototype, 'strict', {
            configurable: true,
            value: function () { 'use strict'; return typeof this + ':' + String(this); },
        });
        Object.defineProperty(Number.prototype, 'sloppy', {
            configurable: true,
            value: function () { return typeof this + ':' + String(this); },
        });
        Object.defineProperty(Number.prototype, 'strict', {
            configurable: true,
            value: function () { 'use strict'; return typeof this + ':' + String(this); },
        });
        function sloppyS(s) { return s.sloppy(); }
        function strictS(s) { return s.strict(); }
        function sloppyN(n) { return n.sloppy(); }
        function strictN(n) { return n.strict(); }
        var out = [];
        for (let i = 0; i < 4; i++) {
            out = [sloppyS('a'), strictS('a'), sloppyN(1), strictN(1)];
        }
        String.prototype.fnCall = Function.prototype.call;
        var errs = [];
        for (let i = 0; i < 4; i++) {
            try { 'hi'.fnCall(null); errs.push('none'); } catch (e) { errs.push(e.name); }
        }
        delete String.prototype.fnCall;
        out.join('|') + '|' + errs.join(',');
    "#;
    assert_eq!(
        crate::eval_fresh(source).expect("primitive receivers"),
        "object:a|string:a|object:1|number:1|TypeError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn primitive_native_methods_skip_closure_entry_and_invalidate_on_override() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        function callNorm(s) { return s.normalize("NFC"); }
        function callPrec(n) { return n.toPrecision(2); }
        function callRep(s) { return s.replaceAll("/", ":"); }
    "#;
    let paths = super::slow_paths(
        &mut engine,
        setup,
        "callNorm('e\\u0301'); callPrec(1.234); callRep('a/b/c');",
    );
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(paths, super::NONE);
    }
    assert_eq!(
        run(
            &mut engine,
            r#"callNorm('e\u0301') + '|' + callPrec(1.234) + '|' + callRep('a/b/c')"#
        ),
        "\u{00e9}|1.2|a:b:c"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let norm = find_ic(vm, "callNorm", IcKind::StringMember).expect("callNorm ic");
        let prec = find_ic(vm, "callPrec", IcKind::NumberMember).expect("callPrec ic");
        let rep = find_ic(vm, "callRep", IcKind::StringMember).expect("callRep ic");
        assert_eq!((norm.aux() >> 16) & 0xFF, 1);
        assert_eq!((prec.aux() >> 16) & 0xFF, 1);
        assert!(((rep.aux() >> 16) & 0xFF) >= 2);
    }
    assert_eq!(
        run(
            &mut engine,
            r#"var __origNorm = String.prototype.normalize;
            String.prototype.normalize = function () { return typeof this + ':' + String(this); };
            (function () { let r = ''; for (let i = 0; i < 4; i++) r = callNorm('ok'); return r; })()"#
        ),
        "object:ok"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let norm = find_ic(vm, "callNorm", IcKind::StringMember).expect("callNorm ic");
        assert_eq!((norm.aux() >> 16) & 0xFF, 0);
    }
    assert_eq!(
        run(
            &mut engine,
            r#"String.prototype.normalize = __origNorm; callNorm('e\u0301')"#
        ),
        "\u{00e9}"
    );
    assert_eq!(
        run(
            &mut engine,
            r#"String.prototype.fnApply = Function.prototype.apply;
            String.prototype.notFn = {};
            var errs = [];
            for (let i = 0; i < 4; i++) {
                try { 'hi'.fnApply(null); errs.push('none'); } catch (e) { errs.push(e.name); }
            }
            var errs2 = [];
            for (let i = 0; i < 4; i++) {
                try { 'hi'.notFn(); errs2.push('none'); } catch (e) { errs2.push(e.name); }
            }
            delete String.prototype.fnApply;
            delete String.prototype.notFn;
            errs.join(',') + '|' + errs2.join(',')"#
        ),
        "TypeError,TypeError,TypeError,TypeError|TypeError,TypeError,TypeError,TypeError"
    );
}
