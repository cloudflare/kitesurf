// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ProtoMethod cache invalidation, GC reuse, eviction, and call semantics are checked.
//! Each test drives a monomorphic method site through the transition it must survive.

use std::sync::{Arc, Mutex};

use alloc::vec::Vec;

use super::{NONE, run, slow_paths};
use crate::compiler::bytecode::{ChunkStorage, IcKind};
use crate::error::ErrorKind;
use crate::host::CodeStore;
use crate::value::{ChunkId, Value};
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

#[derive(Default)]
struct MemCodeStore {
    min_bytes: usize,
    entries: Mutex<Vec<Option<Vec<u8>>>>,
}

impl CodeStore for MemCodeStore {
    fn min_bytes(&self) -> usize {
        self.min_bytes
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.lock().expect("entries");
        if let Some(index) = entries.iter().position(Option::is_none) {
            entries[index] = Some(bytes.to_vec());
            Some(index as u32 + 1)
        } else {
            entries.push(Some(bytes.to_vec()));
            Some(entries.len() as u32)
        }
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.lock().expect("entries");
        let Some(Some(bytes)) = entries.get((key as usize).saturating_sub(1)) else {
            return false;
        };
        let Some(end) = offset.checked_add(len) else {
            return false;
        };
        let Some(slice) = bytes.get(offset..end) else {
            return false;
        };
        out.clear();
        out.extend_from_slice(slice);
        true
    }

    fn release(&self, key: u32, _len: usize) {
        let mut entries = self.entries.lock().expect("entries");
        if let Some(slot) = entries.get_mut((key as usize).saturating_sub(1)) {
            *slot = None;
        }
    }
}

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).expect(name).value
}

fn call_global(vm: &mut Vm, name: &str, args: &[Value]) -> Value {
    let callee = global_value(vm, name);
    vm.call_value(callee, Value::UNDEFINED, args, &mut DefaultHost)
        .expect(name)
}

fn global_chunk(vm: &Vm, name: &str) -> ChunkId {
    let atom = vm.atoms.find(name).expect("atom");
    let value = vm.global_binding(atom).expect("global").value;
    let id = value.as_object().expect("closure");
    crate::vm::call::closure_parts(vm, id)
        .expect("closure parts")
        .1
}

fn chunk_has_kind(vm: &Vm, name: &str, kind: IcKind) -> bool {
    let atom = vm.atoms.find(name).expect("atom");
    let Some(value) = vm.global_binding(atom).map(|binding| binding.value) else {
        return false;
    };
    let Some(id) = value.as_object() else {
        return false;
    };
    let Some((_, chunk, _)) = crate::vm::call::closure_parts(vm, id) else {
        return false;
    };
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .is_some_and(|body| body.ics.iter().any(|cache| cache.kind() == kind))
}

#[test]
fn proto_method_replaces_on_prototype_and_object() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        function Foo() {}
        Foo.prototype.m = function(x) { return this.v + x };
        var f = new Foo(); f.v = 5;
        var f2 = new Foo(); f2.v = 5;
        function callM(o) { return o.m(10); }
        function Base() {}
        function Sub() {}
        Sub.prototype = Object.create(Base.prototype);
        Base.prototype.h = function(x) { return this.v + x };
        var s = new Sub(); s.v = 3;
        function callH(o) { return o.h(4); }
    "#;
    assert_eq!(slow_paths(&mut engine, setup, "callM(f)"), NONE);
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(15));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callM", IcKind::ProtoMethod));
        }
    }
    run(
        &mut engine,
        "Foo.prototype.m = function(x) { return this.v * x };",
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(50));
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(50));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callM", IcKind::ProtoMethod));
        }
    }
    {
        let vm = &mut engine.realm_mut().vm;
        let s = global_value(vm, "s");
        assert_eq!(call_global(vm, "callH", &[s]), Value::from_i32(7));
        assert_eq!(call_global(vm, "callH", &[s]), Value::from_i32(7));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callH", IcKind::ProtoMethod));
        }
    }
    run(
        &mut engine,
        "Base.prototype.h = function(x) { return this.v * x };",
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let s = global_value(vm, "s");
        assert_eq!(call_global(vm, "callH", &[s]), Value::from_i32(12));
        assert_eq!(call_global(vm, "callH", &[s]), Value::from_i32(12));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callH", IcKind::ProtoMethod));
        }
    }
    run(
        &mut engine,
        "Sub.prototype.h = function(x) { return this.v + x + 100 };",
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let s = global_value(vm, "s");
        assert_eq!(call_global(vm, "callH", &[s]), Value::from_i32(107));
        assert_eq!(call_global(vm, "callH", &[s]), Value::from_i32(107));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callH", IcKind::ProtoMethod));
        }
    }
    run(&mut engine, "delete Sub.prototype.h;");
    {
        let vm = &mut engine.realm_mut().vm;
        let s = global_value(vm, "s");
        assert_eq!(call_global(vm, "callH", &[s]), Value::from_i32(12));
    }
    run(&mut engine, "f.m = function(x) { return x + 100 };");
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        let f2 = global_value(vm, "f2");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(110));
        assert_eq!(call_global(vm, "callM", &[f2]), Value::from_i32(50));
    }
}

#[test]
fn proto_method_distinguishes_same_shape_own_methods_and_protos() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
            var ownA = { v: 1, m(x) { return this.v + x } };
            var ownB = { v: 2, m(x) { return this.v * x } };
            function callOwn(o) { return o.m(5); }
            function A() { this.v = 1 }
            A.prototype = { m: function(x) { return this.v + x } };
            function B() { this.v = 2 }
            B.prototype = { m: function(x) { return this.v * x } };
            var a = new A(), b = new B();
            function callProto(o) { return o.m(5); }
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let a = global_value(vm, "ownA");
        let b = global_value(vm, "ownB");
        for _ in 0..2 {
            assert_eq!(call_global(vm, "callOwn", &[a]), Value::from_i32(6));
            assert_eq!(call_global(vm, "callOwn", &[b]), Value::from_i32(10));
        }
        assert!(!chunk_has_kind(vm, "callOwn", IcKind::ProtoMethod));
        let a = global_value(vm, "a");
        let b = global_value(vm, "b");
        assert_eq!(call_global(vm, "callProto", &[a]), Value::from_i32(6));
        assert_eq!(call_global(vm, "callProto", &[a]), Value::from_i32(6));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callProto", IcKind::ProtoMethod));
        }
        for _ in 0..2 {
            assert_eq!(call_global(vm, "callProto", &[a]), Value::from_i32(6));
            assert_eq!(call_global(vm, "callProto", &[b]), Value::from_i32(10));
        }
        assert!(!chunk_has_kind(vm, "callProto", IcKind::ProtoMethod));
    }
}

#[test]
fn proto_method_code_eviction_and_reload() {
    let mut engine = Engine::new().expect("engine");
    let store = Arc::new(MemCodeStore {
        min_bytes: 1,
        entries: Default::default(),
    });
    engine.realm_mut().vm.set_code_store(store.clone());
    run(
        &mut engine,
        r#"
            function Foo() {}
            Foo.prototype.m = function(x) { return this.v + x };
            Foo.prototype.n = function(x) { return this.v + x + 1 };
            var f = new Foo(); f.v = 5;
            var method = Foo.prototype.m;
            function callM(o) { return o.m(10); }
            function callN(o) { return o.n(10); }
            function otherFn() { return 9; }
            otherFn();
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(15));
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(15));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callM", IcKind::ProtoMethod));
        }
        let method_id = global_value(vm, "method").as_object().expect("method");
        let m_chunk = crate::vm::call::closure_parts(vm, method_id)
            .expect("method parts")
            .1;
        assert!(
            vm.evict_chunk(m_chunk, store.as_ref())
                .expect("evict method")
        );
        assert!(matches!(
            vm.chunks.get(m_chunk).map(|chunk| &chunk.storage),
            Some(ChunkStorage::Swapped(_))
        ));
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(15));
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(15));
        assert!(matches!(
            vm.chunks.get(m_chunk).map(|chunk| &chunk.storage),
            Some(ChunkStorage::Resident(_))
        ));
    }
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callN", &[f]), Value::from_i32(16));
        assert_eq!(call_global(vm, "callN", &[f]), Value::from_i32(16));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callN", IcKind::ProtoMethod));
        }
        let other_chunk = global_chunk(vm, "otherFn");
        assert!(
            vm.evict_chunk(other_chunk, store.as_ref())
                .expect("evict other")
        );
        assert_eq!(call_global(vm, "callN", &[f]), Value::from_i32(16));
        vm.chunks.note_eviction();
        assert_eq!(call_global(vm, "callN", &[f]), Value::from_i32(16));
    }
}

#[test]
fn proto_method_collection_id_reuse_and_epoch_wrap() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
            var tmpProto = { m: function() { return 111 } };
            var tmpM = tmpProto.m;
            var tmpObj = Object.create(tmpProto);
            function callTmp(o) { return o.m(); }
            function dropTmp() { tmpProto = null; tmpM = null; tmpObj = null; }
            var kept = [], latest = null;
            function allocBatch(n) {
                for (let i = 0; i < n; i++) {
                    var p = { m: function() { return 222 } };
                    latest = Object.create(p);
                    kept.push(latest);
                }
            }
            function Foo() {}
            Foo.prototype.m = function(x) { return this.v + x };
            var f = new Foo(); f.v = 5;
            function callWrap(o) { return o.m(10); }
            function setM(v) { Foo.prototype.m = function(x) { return v }; }
            var otherProto = { z: 0 };
            var otherChild = Object.create(otherProto);
            otherChild.z;
            var otherFar = Object.create(otherChild);
            otherFar.z;
            function bumpProto() { otherProto.z = (otherProto.z ^ 1) + 1; }
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let tmp_obj = global_value(vm, "tmpObj");
        assert_eq!(call_global(vm, "callTmp", &[tmp_obj]), Value::from_i32(111));
        assert_eq!(call_global(vm, "callTmp", &[tmp_obj]), Value::from_i32(111));
        let old_proto_id = global_value(vm, "tmpProto").as_object().expect("tmpProto");
        let old_closure_id = global_value(vm, "tmpM").as_object().expect("tmpM");
        call_global(vm, "dropTmp", &[]);
        vm.collect_garbage(&mut DefaultHost);
        assert!(!vm.heap.is_live(old_proto_id));
        assert!(!vm.heap.is_live(old_closure_id));
        let mut reused = false;
        for _ in 0..512 {
            if vm.heap.is_live(old_proto_id) || vm.heap.is_live(old_closure_id) {
                reused = true;
                break;
            }
            call_global(vm, "allocBatch", &[Value::from_i32(32)]);
        }
        assert!(reused, "expected old id reuse");
        let latest = global_value(vm, "latest");
        assert_eq!(call_global(vm, "callTmp", &[latest]), Value::from_i32(222));

        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callWrap", &[f]), Value::from_i32(15));
        assert_eq!(call_global(vm, "callWrap", &[f]), Value::from_i32(15));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callWrap", IcKind::ProtoMethod));
        }
        vm.heap
            .shapes
            .set_global_proto_epoch_u32_for_test(u32::MAX - 1);
        call_global(vm, "bumpProto", &[]);
        assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), u32::MAX);
        call_global(vm, "setM", &[Value::from_i32(333)]);
        assert_eq!(call_global(vm, "callWrap", &[f]), Value::from_i32(333));
        assert_eq!(call_global(vm, "callWrap", &[f]), Value::from_i32(333));
        assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), 1);
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callWrap", IcKind::ProtoMethod));
        }
        call_global(vm, "setM", &[Value::from_i32(444)]);
        assert_eq!(call_global(vm, "callWrap", &[f]), Value::from_i32(444));
    }
}

#[test]
fn proto_method_super_getter_args_captures_recursion_and_non_plain() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
            class Base { f(x) { return this.v + x } }
            class Sub extends Base { f(x) { return super.f(x) * 2 } }
            var s = new Sub(); s.v = 5;
            function callSuper(o, x) { return o.f(x); }
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let s = global_value(vm, "s");
        assert_eq!(
            call_global(vm, "callSuper", &[s, Value::from_i32(3)]),
            Value::from_i32(16)
        );
        assert_eq!(
            call_global(vm, "callSuper", &[s, Value::from_i32(3)]),
            Value::from_i32(16)
        );
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callSuper", IcKind::ProtoMethod));
        }
    }

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
            function Foo() {}
            Foo.prototype.g = function(x) { return this.v + x };
            var f = new Foo(); f.v = 5;
            var gCount = 0;
            function callG(o, x) { return o.g(x); }
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(
            call_global(vm, "callG", &[f, Value::from_i32(10)]),
            Value::from_i32(15)
        );
        assert_eq!(
            call_global(vm, "callG", &[f, Value::from_i32(10)]),
            Value::from_i32(15)
        );
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callG", IcKind::ProtoMethod));
        }
    }
    run(
        &mut engine,
        r#"
            Object.defineProperty(Foo.prototype, 'g', {
                configurable: true,
                get: function() {
                    gCount++;
                    var n = gCount;
                    return function(x) { return this.v + x + n };
                },
            });
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        for expected in [16, 17, 18] {
            assert_eq!(
                call_global(vm, "callG", &[f, Value::from_i32(10)]),
                Value::from_i32(expected)
            );
        }
    }

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
            function Foo() {}
            Foo.prototype.two = function(a, b) {
                return this.v
                    + (a === undefined ? 1000 : a)
                    + (b === undefined ? 2000 : b)
                    + arguments.length * 10000;
            };
            Foo.prototype.rest = function(a, ...rest) {
                return this.v + a + rest.length + arguments.length;
            };
            function makeCap() {
                var bias = 100;
                Foo.prototype.withCap = function() { return this.v + bias; };
                return function(v) { bias = v; };
            }
            var setBias = makeCap();
            var f = new Foo(); f.v = 5;
            function callTwo0(o) { return o.two(); }
            function callTwo1(o) { return o.two(3); }
            function callTwo2(o) { return o.two(3, 4); }
            function callTwo4(o) { return o.two(3, 4, 5, 6); }
            function callRest(o) { return o.rest(3, 4, 5); }
            function callCap(o) { return o.withCap(); }
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        for _ in 0..2 {
            assert_eq!(call_global(vm, "callTwo0", &[f]), Value::from_i32(3005));
            assert_eq!(call_global(vm, "callTwo1", &[f]), Value::from_i32(12008));
            assert_eq!(call_global(vm, "callTwo2", &[f]), Value::from_i32(20012));
            assert_eq!(call_global(vm, "callTwo4", &[f]), Value::from_i32(40012));
            assert_eq!(call_global(vm, "callRest", &[f]), Value::from_i32(13));
            assert_eq!(call_global(vm, "callCap", &[f]), Value::from_i32(105));
        }
        if !cfg!(feature = "gc_zeal") {
            for name in [
                "callTwo0", "callTwo1", "callTwo2", "callTwo4", "callRest", "callCap",
            ] {
                assert!(chunk_has_kind(vm, name, IcKind::ProtoMethod), "{name}");
            }
        }
        call_global(vm, "setBias", &[Value::from_i32(200)]);
        assert_eq!(call_global(vm, "callCap", &[f]), Value::from_i32(205));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callCap", IcKind::ProtoMethod));
        }
    }

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
            var proto = { v: 1 };
            proto.fact = function(n) { return n <= 1 ? 1 : n * this.fact(n - 1); };
            proto.inf = function() { return this.inf(); };
            var o = Object.create(proto);
            function callFact(x, n) { return x.fact(n); }
            function callInf(x) { return x.inf(); }
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let o = global_value(vm, "o");
        assert_eq!(
            call_global(vm, "callFact", &[o, Value::from_i32(8)]),
            Value::from_i32(40320)
        );
        assert_eq!(
            call_global(vm, "callFact", &[o, Value::from_i32(8)]),
            Value::from_i32(40320)
        );
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callFact", IcKind::ProtoMethod));
        }
        let callee = global_value(vm, "callInf");
        let error = vm
            .call_value(callee, Value::UNDEFINED, &[o], &mut DefaultHost)
            .expect_err("expected RangeError");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }

    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
            var proto = { m: function() { return 1 } };
            var o = Object.create(proto);
            o.v = 5;
            var nullObj = Object.create(null);
            function callNP(x) { return x.m(); }
            function drain(g) { return g.next().value; }
            function isThenable(v) { return typeof v.then === 'function'; }
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let o = global_value(vm, "o");
        assert_eq!(call_global(vm, "callNP", &[o]), Value::from_i32(1));
        run(&mut engine, "proto.m = function*() { yield 7 };");
        let vm = &mut engine.realm_mut().vm;
        let o = global_value(vm, "o");
        let generator = call_global(vm, "callNP", &[o]);
        assert!(generator.as_object().is_some());
        assert_eq!(call_global(vm, "drain", &[generator]), Value::from_i32(7));
        run(&mut engine, "proto.m = async function() { return 8 };");
        let vm = &mut engine.realm_mut().vm;
        let o = global_value(vm, "o");
        let promise = call_global(vm, "callNP", &[o]);
        assert_eq!(call_global(vm, "isThenable", &[promise]), Value::TRUE);
        run(
            &mut engine,
            "proto.m = (function(x) { return this.v + x }).bind(o, 3);",
        );
        let vm = &mut engine.realm_mut().vm;
        let o = global_value(vm, "o");
        assert_eq!(call_global(vm, "callNP", &[o]), Value::from_i32(8));
        run(&mut engine, "proto.m = class C {};");
        let vm = &mut engine.realm_mut().vm;
        let o = global_value(vm, "o");
        let callee = global_value(vm, "callNP");
        let error = vm
            .call_value(callee, Value::UNDEFINED, &[o], &mut DefaultHost)
            .expect_err("expected TypeError");
        assert_eq!(error.kind, ErrorKind::TypeError);
        run(&mut engine, "proto.m = 42;");
        let vm = &mut engine.realm_mut().vm;
        let o = global_value(vm, "o");
        let callee = global_value(vm, "callNP");
        let error = vm
            .call_value(callee, Value::UNDEFINED, &[o], &mut DefaultHost)
            .expect_err("expected TypeError");
        assert_eq!(error.kind, ErrorKind::TypeError);
        let vm = &mut engine.realm_mut().vm;
        let null_obj = global_value(vm, "nullObj");
        let callee = global_value(vm, "callNP");
        let error = vm
            .call_value(callee, Value::UNDEFINED, &[null_obj], &mut DefaultHost)
            .expect_err("expected TypeError");
        assert_eq!(error.kind, ErrorKind::TypeError);
    }
}

#[test]
fn proto_method_cloned_vm_and_lazy_compilation() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        r#"
            function Foo() {}
            Foo.prototype.m = function(x) { return this.v + x };
            var f = new Foo(); f.v = 5;
            function callM(o) { return o.m(10); }
            function replaceM(v) { Foo.prototype.m = function(x) { return v }; }
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(15));
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(15));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callM", IcKind::ProtoMethod));
        }
    }
    let mut cloned = engine.realm().vm.clone();
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        call_global(vm, "replaceM", &[Value::from_i32(999)]);
        vm.collect_garbage(&mut DefaultHost);
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(999));
    }
    {
        let cf = global_value(&mut cloned, "f");
        assert_eq!(
            call_global(&mut cloned, "callM", &[cf]),
            Value::from_i32(15)
        );
        call_global(&mut cloned, "replaceM", &[Value::from_i32(777)]);
        assert_eq!(
            call_global(&mut cloned, "callM", &[cf]),
            Value::from_i32(777)
        );
    }
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(999));
    }

    let mut lazy = Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    run(
        &mut lazy,
        r#"
            function Foo() {}
            Foo.prototype.m = function(x) { return this.v + x };
            var f = new Foo(); f.v = 5;
            function callM(o) { return o.m(10); }
        "#,
    );
    {
        let vm = &mut lazy.realm_mut().vm;
        let f = global_value(vm, "f");
        for _ in 0..3 {
            assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(15));
        }
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callM", IcKind::ProtoMethod));
        }
    }
}

#[test]
fn proto_method_lazy_replaces_method_right_after_first_call() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    run(
        &mut engine,
        r#"
            function Foo() {}
            Foo.prototype.m = function(x) { return this.v + x };
            var f = new Foo(); f.v = 5;
            function callM(o) { return o.m(10); }
            var otherProto = { z: 0 };
            var otherChild = Object.create(otherProto);
            otherChild.z;
            var otherFar = Object.create(otherChild);
            otherFar.z;
            function bumpProto() { otherProto.z = (otherProto.z ^ 1) + 1; }
        "#,
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(15));
    }
    run(
        &mut engine,
        "Foo.prototype.m = function(x) { return this.v * x };",
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(50));
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(50));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callM", IcKind::ProtoMethod));
        }
    }
    run(
        &mut engine,
        "Foo.prototype.m = function(x) { return this.v + x + 100 };",
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(115));
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(115));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callM", IcKind::ProtoMethod));
        }
    }
    {
        let vm = &mut engine.realm_mut().vm;
        vm.heap
            .shapes
            .set_global_proto_epoch_u32_for_test(u32::MAX - 1);
        call_global(vm, "bumpProto", &[]);
        assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), u32::MAX);
    }
    run(&mut engine, "Foo.prototype.m = function(x) { return 200 };");
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(200));
    }
    run(&mut engine, "Foo.prototype.m = function(x) { return 300 };");
    {
        let vm = &mut engine.realm_mut().vm;
        let f = global_value(vm, "f");
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(300));
        assert_eq!(call_global(vm, "callM", &[f]), Value::from_i32(300));
        assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), 1);
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callM", IcKind::ProtoMethod));
        }
    }
}

#[test]
fn proto_const_method_call_fast_path_and_invalidation() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        function add(a, b) { return a + b; }
        var pair = [3, 4];
        function callApply(f, a) { return f.apply(null, a); }
        var dv = new DataView(new ArrayBuffer(16));
        function callDataView(v, x) { v.setUint32(0, x); return v.getUint16(2); }
        var list = [10, 20, 30, 40];
        function callSplice(a, x) { return a.splice(1, 1, x)[0]; }
        class A {}
        class B extends A {}
        var b = new B();
        var aProto = A.prototype;
        function callIsProto(p, x) { return p.isPrototypeOf(x); }
    "#;
    assert_eq!(
        slow_paths(
            &mut engine,
            setup,
            "callApply(add, pair); callDataView(dv, 0x0001002a); callSplice(list, 20); callIsProto(aProto, b);"
        ),
        NONE
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let add = global_value(vm, "add");
        let pair = global_value(vm, "pair");
        let dv = global_value(vm, "dv");
        let list = global_value(vm, "list");
        let b = global_value(vm, "b");
        let proto_val = global_value(vm, "aProto");
        assert_eq!(
            call_global(vm, "callApply", &[add, pair]),
            Value::from_i32(7)
        );
        assert_eq!(
            call_global(vm, "callDataView", &[dv, Value::from_i32(0x0001_002a)]),
            Value::from_i32(0x002a)
        );
        assert_eq!(
            call_global(vm, "callSplice", &[list, Value::from_i32(99)]),
            Value::from_i32(20)
        );
        assert_eq!(
            call_global(vm, "callSplice", &[list, Value::from_i32(20)]),
            Value::from_i32(99)
        );
        assert_eq!(call_global(vm, "callIsProto", &[proto_val, b]), Value::TRUE);
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callApply", IcKind::ProtoConst));
            assert!(chunk_has_kind(vm, "callDataView", IcKind::ProtoConst));
            assert!(chunk_has_kind(vm, "callSplice", IcKind::ProtoConst));
            assert!(chunk_has_kind(vm, "callIsProto", IcKind::ProtoConst));
        }
    }
    run(&mut engine, "add.apply = function() { return 999; };");
    {
        let vm = &mut engine.realm_mut().vm;
        let add = global_value(vm, "add");
        let pair = global_value(vm, "pair");
        assert_eq!(
            call_global(vm, "callApply", &[add, pair]),
            Value::from_i32(999)
        );
    }
    run(
        &mut engine,
        "Object.prototype.isPrototypeOf = function() { return false; };",
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let b = global_value(vm, "b");
        let proto_val = global_value(vm, "aProto");
        assert_eq!(
            call_global(vm, "callIsProto", &[proto_val, b]),
            Value::FALSE
        );
    }
}

#[test]
fn polymorphic_method_call_8_classes_and_mixed_kinds() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        var classes = Array.from({ length: 8 }, function(_, k) {
            return new Function(
                "return class C" + k + " { constructor() { this.a" + k + " = 1; } size() { return " + k + "; } }"
            )();
        });
        var things = classes.map(function(C) { return new C(); });
        function callPoly(arr) {
            var s = 0;
            for (var i = 0; i < 8; i++) s += arr[i].size();
            return s;
        }
    "#;
    assert_eq!(slow_paths(&mut engine, setup, "callPoly(things)"), NONE);
    {
        let vm = &mut engine.realm_mut().vm;
        let things = global_value(vm, "things");
        assert_eq!(call_global(vm, "callPoly", &[things]), Value::from_i32(28));
        if !cfg!(feature = "gc_zeal") {
            assert!(chunk_has_kind(vm, "callPoly", IcKind::Polymorphic));
        }
    }
    run(
        &mut engine,
        "classes[5].prototype.size = function() { return 50; };",
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let things = global_value(vm, "things");
        assert_eq!(call_global(vm, "callPoly", &[things]), Value::from_i32(73));
    }
    assert_eq!(
        run(
            &mut engine,
            r#"
                class P { m() { return this.tag + 1; } }
                var p = new P(); p.tag = 10;
                var own = { tag: 20, m() { return this.tag + 2; } };
                var acc = { tag: 30 };
                Object.defineProperty(acc, "m", {
                    get() { return function() { return this.tag + 3; }; }
                });
                function callMixed(o) { return o.m(); }
                var total = 0;
                for (var i = 0; i < 4; i++) {
                    total += callMixed(p) + callMixed(own) + callMixed(acc);
                }
                String(total)
            "#
        ),
        "264"
    );
}
