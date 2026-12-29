// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cache lookups across 32-bit prototype and object epoch saturation are checked deterministically.
//! Each test verifies that saturated epochs miss, reset to `1`, and keep reads current.

use alloc::string::String;

use crate::compiler::bytecode::IcKind;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).expect(name).value
}

fn call_global(vm: &mut Vm, name: &str, args: &[Value]) -> Value {
    let callee = global_value(vm, name);
    vm.call_value(callee, Value::UNDEFINED, args, &mut DefaultHost)
        .expect(name)
}

fn call_global_text(vm: &mut Vm, name: &str, args: &[Value]) -> String {
    let value = call_global(vm, name, args);
    let id = value.as_string().expect("string");
    vm.heap.strings.to_rust_string_lossy(id)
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

fn accessor_setup(above: bool, captures: usize) -> String {
    let make_getter = if captures == 1 {
        "function makeGetter(v) { let c0 = v; \
         return function accGet() { return c0 + this.x; }; }"
    } else {
        "function makeGetter(v) { let c0 = v, c1 = v + 1, c2 = v + 2, \
         c3 = v + 3, c4 = v + 4, c5 = v + 5; \
         return function accGet() { \
             return c0 + c1 + c2 + c3 + c4 + c5 + this.x; \
         }; }"
    };
    let chain = if above {
        "var holder = { z: 0 }; \
         var protoObj = Object.create(holder); \
         var child = Object.create(protoObj); child.x = 1; \
         var otherProto = { z: 0 }; \
         var otherChild = Object.create(otherProto); otherChild.z; \
         var otherFar = Object.create(otherChild); otherFar.z;"
    } else {
        "var holder = { z: 0 }; \
         var protoObj = holder; \
         var child = Object.create(protoObj); child.x = 1;"
    };
    let bump = if above {
        "function bumpProto() { otherProto.z = (otherProto.z ^ 1) + 1; }"
    } else {
        "function bumpProto() { protoObj.z = (protoObj.z ^ 1) + 1; }"
    };
    let template = r#"
        var keptObjs = [], keptFns = [];
        function makeOther1(v) { let a = v; return function() { return a; }; }
        function makeOther6(v) {
            let a0=v,a1=v,a2=v,a3=v,a4=v,a5=v;
            return function() { return a0+a1+a2+a3+a4+a5; };
        }
        function allocBatch(n) {
            for (let i = 0; i < n; i++) {
                keptObjs.push({ tag: 77777, y: i });
                keptFns.push(makeOther1(77777 + i));
                keptFns.push(makeOther6(88888 + i));
            }
        }
        MAKE_GETTER
        CHAIN
        var oldGetter = null;
        function installGetter() {
            oldGetter = makeGetter(100);
            Object.defineProperty(holder, 'a', {
                get: oldGetter, configurable: true,
            });
        }
        function dropGetter() {
            Object.defineProperty(holder, 'a', {
                value: 999, writable: true, configurable: true,
            });
            oldGetter = null;
        }
        function readIt(o) { return o.a; }
        function warm() {
            let s = 0;
            for (let i = 0; i < 4; i++) s += readIt(child);
            return s;
        }
        function readOnce() { return readIt(child); }
        BUMP
        makeOther1(1)();
        makeOther6(1)();
    "#;
    template
        .replace("MAKE_GETTER", make_getter)
        .replace("CHAIN", chain)
        .replace("BUMP", bump)
}

fn run_proto_accessor_case(above: bool, captures: usize, reuse: bool) {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(&accessor_setup(above, captures))
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    call_global(vm, "installGetter", &[]);
    let expected = if captures == 1 { 4 * 101 } else { 4 * 616 };
    assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(expected));
    assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(expected));
    let proto_id = global_value(vm, "protoObj")
        .as_object()
        .expect("proto object");
    let child_id = global_value(vm, "child").as_object().expect("child");
    let old_getter_id = global_value(vm, "oldGetter")
        .as_object()
        .expect("old getter");
    let atom_a = vm.atoms.intern("a");
    if !cfg!(feature = "gc_zeal") {
        let word0 = vm.heap.get_word(child_id.raw(), 0);
        assert!(
            crate::vm::ic::probe_ordinary_getter_set(vm, word0, child_id, atom_a, false).is_some()
        );
    }
    call_global(vm, "dropGetter", &[]);
    vm.collect_garbage(&mut DefaultHost);
    assert!(!vm.heap.is_live(old_getter_id));
    if reuse {
        for _ in 0..512 {
            if vm.heap.is_live(old_getter_id) {
                break;
            }
            call_global(vm, "allocBatch", &[Value::from_i32(16)]);
        }
        assert!(vm.heap.is_live(old_getter_id), "expected old id reuse");
    }
    if above {
        vm.heap
            .shapes
            .set_global_proto_epoch_u32_for_test(u32::MAX - 1);
    } else {
        vm.heap
            .shapes
            .set_proto_epoch_for_test(proto_id, u32::MAX - 1);
    }
    call_global(vm, "bumpProto", &[]);
    if above {
        assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), u32::MAX);
    } else {
        assert_eq!(vm.heap.shapes.proto_epoch_for(proto_id), u32::MAX);
    }
    let word0 = vm.heap.get_word(child_id.raw(), 0);
    assert!(crate::vm::ic::probe_ordinary_getter_set(vm, word0, child_id, atom_a, false).is_none());
    assert_eq!(call_global(vm, "readOnce", &[]), Value::from_i32(999));
    assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), 1);
    assert_eq!(vm.heap.shapes.proto_epoch_for(proto_id), 1);
}

#[test]
fn proto_accessor_misses_after_epoch_saturation() {
    for above in [false, true] {
        for captures in [1, 6] {
            for reuse in [false, true] {
                run_proto_accessor_case(above, captures, reuse);
            }
        }
    }
}

fn proto_data_setup(above: bool) -> String {
    let chain = if above {
        "var holder = { z: 0 }; \
         holder.objProp = { marker: 12345 }; \
         var protoObj = Object.create(holder); \
         var child = Object.create(protoObj); child.x = 1; \
         function bumpProto() { holder.z = (holder.z ^ 1) + 1; }"
    } else {
        "var holder = { z: 0 }; \
         holder.objProp = { marker: 12345 }; \
         var protoObj = holder; \
         var child = Object.create(protoObj); child.x = 1; \
         function bumpProto() { protoObj.z = (protoObj.z ^ 1) + 1; }"
    };
    let template = r#"
        var keptObjs = [];
        function allocBatch(n) {
            for (let i = 0; i < n; i++) keptObjs.push({ tag: 77777, y: i });
        }
        CHAIN
        function readProp(o) { return o.objProp; }
        function readOnce() { return readProp(child); }
        function replaceProp() { holder.objProp = 999; }
    "#;
    template.replace("CHAIN", chain)
}

fn run_proto_data_case(above: bool, reuse: bool) {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(&proto_data_setup(above)).expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    let child_id = global_value(vm, "child").as_object().expect("child");
    let child_val = Value::from_object(child_id);
    let mut last = Value::UNDEFINED;
    for _ in 0..2 {
        last = call_global(vm, "readProp", &[child_val]);
    }
    let old_obj_id = last.as_object().expect("old object");
    let proto_id = global_value(vm, "protoObj")
        .as_object()
        .expect("proto object");
    call_global(vm, "replaceProp", &[]);
    vm.collect_garbage(&mut DefaultHost);
    assert!(!vm.heap.is_live(old_obj_id));
    if reuse {
        for _ in 0..512 {
            if vm.heap.is_live(old_obj_id) {
                break;
            }
            call_global(vm, "allocBatch", &[Value::from_i32(16)]);
        }
        assert!(vm.heap.is_live(old_obj_id), "expected old id reuse");
    }
    if above {
        vm.heap
            .shapes
            .set_global_proto_epoch_u32_for_test(u32::MAX - 1);
    } else {
        vm.heap
            .shapes
            .set_proto_epoch_for_test(proto_id, u32::MAX - 1);
    }
    call_global(vm, "bumpProto", &[]);
    assert_eq!(call_global(vm, "readOnce", &[]), Value::from_i32(999));
}

#[test]
fn proto_data_misses_after_epoch_saturation() {
    for above in [false, true] {
        for reuse in [false, true] {
            run_proto_data_case(above, reuse);
        }
    }
}

const PRIM_MEMBER_SETUP: &str = r#"
    var otherProto = { z: 0 };
    var otherChild = Object.create(otherProto);
    otherChild.z;
    var otherFar = Object.create(otherChild);
    otherFar.z;
    String.prototype.customMember = function() { return 42; };
    function readMember(s) { return s.customMember; }
    function callMember(s) { return s.customMember(); }
    function warm() {
        let ok = 0;
        for (let i = 0; i < 4; i++) {
            const v = readMember('hi');
            if (v) ok++;
        }
        return ok;
    }
    function warmCall() {
        let s = 0;
        for (let i = 0; i < 4; i++) s += callMember('hi');
        return s;
    }
    function dropMember() { delete String.prototype.customMember; }
    function restoreMember() {
        String.prototype.customMember = String.prototype.charAt;
    }
    function bumpProto() { otherProto.z = (otherProto.z ^ 1) + 1; }
    var keptObjs = [], keptFns = [];
    function allocBatch(n) {
        for (let i = 0; i < n; i++) {
            keptFns.push(() => 88888);
            keptObjs.push({});
        }
    }
"#;

fn run_prim_member_case(method_call: bool, reuse: bool) {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(PRIM_MEMBER_SETUP).expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    if method_call {
        assert_eq!(call_global(vm, "warmCall", &[]), Value::from_i32(168));
        assert_eq!(call_global(vm, "warmCall", &[]), Value::from_i32(168));
    } else {
        assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(4));
        assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(4));
    }
    let str_val = Value::from_string(vm.heap.strings.intern_str("hi"));
    let roots = vm.enter_roots();
    vm.root_temp(str_val);
    let old_obj_id = call_global(vm, "readMember", &[str_val])
        .as_object()
        .expect("member");
    call_global(vm, "dropMember", &[]);
    vm.collect_garbage(&mut DefaultHost);
    assert!(!vm.heap.is_live(old_obj_id));
    if reuse {
        for _ in 0..512 {
            if vm.heap.is_live(old_obj_id) {
                break;
            }
            call_global(vm, "allocBatch", &[Value::from_i32(16)]);
        }
        assert!(vm.heap.is_live(old_obj_id), "expected old id reuse");
    }
    vm.heap
        .shapes
        .set_global_proto_epoch_u32_for_test(u32::MAX - 1);
    call_global(vm, "bumpProto", &[]);
    assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), u32::MAX);
    if method_call {
        let callee = global_value(vm, "callMember");
        let error = vm
            .call_value(callee, Value::UNDEFINED, &[str_val], &mut DefaultHost)
            .expect_err("expected TypeError");
        assert_eq!(error.kind, ErrorKind::TypeError);
    } else {
        let value = call_global(vm, "readMember", &[str_val]);
        assert!(value.is_undefined());
    }
    call_global(vm, "restoreMember", &[]);
    vm.heap.shapes.set_global_proto_epoch_u32_for_test(u32::MAX);
    let value = call_global(vm, "readMember", &[str_val]);
    assert!(!value.is_undefined());
    assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), 1);
    vm.exit_roots(roots);
}

#[test]
fn primitive_member_misses_after_epoch_saturation() {
    for method_call in [false, true] {
        for reuse in [false, true] {
            run_prim_member_case(method_call, reuse);
        }
    }
}

#[test]
fn shape_getter_and_own_dict_accessor_miss_after_epoch_saturation() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
                var targetObj = { x: 41 };
                function accGetter() { return this.x + 1; }
                Object.defineProperty(targetObj, 'a', { get: accGetter, configurable: true });
                function readIt(o) { return o.a; }
                function warm() {
                    let s = 0;
                    for (let i = 0; i < 4; i++) s += readIt(targetObj);
                    return s;
                }
                function readOnce() { return readIt(targetObj); }
                function setX(v) { targetObj.x = v; }
            "#,
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(168));
    assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(168));
    let getter_val = global_value(vm, "accGetter");
    if !cfg!(feature = "gc_zeal") {
        assert!(crate::vm::ic::probe_shape_getter(vm, getter_val).is_some());
    }
    vm.heap.shapes.set_gc_object_epoch_for_test(u32::MAX - 1);
    vm.heap.shapes.bump_gc_proto_epochs();
    assert_eq!(vm.heap.shapes.gc_object_epoch(), u32::MAX);
    assert!(crate::vm::ic::probe_shape_getter(vm, getter_val).is_none());
    call_global(vm, "setX", &[Value::from_i32(99)]);
    assert_eq!(call_global(vm, "readOnce", &[]), Value::from_i32(100));
    assert_eq!(vm.heap.shapes.gc_object_epoch(), 1);
    if !cfg!(feature = "gc_zeal") {
        assert!(crate::vm::ic::probe_shape_getter(vm, getter_val).is_some());
    }

    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
                var targetObj = { x: 41 };
                function accGetter() { return this.x + 1; }
                Object.defineProperty(targetObj, 'a', { get: accGetter, configurable: true });
                Object.defineProperty(targetObj, '0', {
                    value: 1, writable: false, configurable: true,
                });
                function readIt(o) { return o.a; }
                function warm() {
                    let s = 0;
                    for (let i = 0; i < 4; i++) s += readIt(targetObj);
                    return s;
                }
                function readOnce() { return readIt(targetObj); }
                function setX(v) { targetObj.x = v; }
            "#,
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(168));
    assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(168));
    let target_id = global_value(vm, "targetObj")
        .as_object()
        .expect("target object");
    assert_eq!(vm.heap.shape_of(target_id), ShapeId::DICT);
    let atom_a = vm.atoms.intern("a");
    if !cfg!(feature = "gc_zeal") {
        let word0 = vm.heap.get_word(target_id.raw(), 0);
        assert!(
            crate::vm::ic::probe_ordinary_getter_set(vm, word0, target_id, atom_a, false).is_some()
        );
    }
    vm.heap.shapes.set_own_accessor_epoch_for_test(u32::MAX - 1);
    vm.heap.shapes.bump_own_accessor_epoch();
    assert_eq!(vm.heap.shapes.own_accessor_epoch(), u32::MAX);
    let word0 = vm.heap.get_word(target_id.raw(), 0);
    assert!(
        crate::vm::ic::probe_ordinary_getter_set(vm, word0, target_id, atom_a, false).is_none()
    );
    call_global(vm, "setX", &[Value::from_i32(99)]);
    assert_eq!(call_global(vm, "readOnce", &[]), Value::from_i32(100));
    assert_eq!(vm.heap.shapes.own_accessor_epoch(), 1);
    if !cfg!(feature = "gc_zeal") {
        let word0 = vm.heap.get_word(target_id.raw(), 0);
        assert!(
            crate::vm::ic::probe_ordinary_getter_set(vm, word0, target_id, atom_a, false).is_some()
        );
    }
}

#[test]
fn proto_write_epoch_saturation_clears_shortcuts_and_date_cache() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
                var otherProto = { z: 0 };
                var otherChild = Object.create(otherProto);
                otherChild.z;
                var otherFar = Object.create(otherChild);
                otherFar.z;
                var obj = { x: 1 };
                var date = new Date(0);
                function callHas(o) { return o.hasOwnProperty('x'); }
                function callFloor(v) { return Math.floor(v); }
                function dateNum(d) { return +d; }
                function bumpProto() { otherProto.z = (otherProto.z ^ 1) + 1; }
                function breakDate() {
                    Date.prototype.valueOf = function() { return 77; };
                }
            "#,
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    let obj = global_value(vm, "obj");
    let date = global_value(vm, "date");
    for _ in 0..2 {
        assert_eq!(call_global(vm, "callHas", &[obj]), Value::TRUE);
        assert_eq!(
            call_global(vm, "callFloor", &[Value::from_f64(2.9)]),
            Value::from_i32(2)
        );
        assert_eq!(call_global(vm, "dateNum", &[date]), Value::from_i32(0));
    }
    if !cfg!(feature = "gc_zeal") {
        assert!(chunk_has_kind(vm, "callHas", IcKind::ProtoShortcut));
        assert!(chunk_has_kind(vm, "callFloor", IcKind::OwnShortcut));
    }
    vm.heap.shapes.set_proto_write_epoch_for_test(u32::MAX - 1);
    call_global(vm, "bumpProto", &[]);
    assert_eq!(vm.heap.shapes.proto_write_epoch(), u32::MAX);
    assert_eq!(call_global(vm, "dateNum", &[date]), Value::from_i32(0));
    assert_eq!(vm.heap.shapes.proto_write_epoch(), 1);
    assert!(!chunk_has_kind(vm, "callHas", IcKind::ProtoShortcut));
    assert!(!chunk_has_kind(vm, "callFloor", IcKind::OwnShortcut));
    assert_eq!(call_global(vm, "callHas", &[obj]), Value::TRUE);
    assert_eq!(
        call_global(vm, "callFloor", &[Value::from_f64(2.9)]),
        Value::from_i32(2)
    );
    call_global(vm, "breakDate", &[]);
    assert_eq!(call_global(vm, "dateNum", &[date]), Value::from_i32(77));
}

#[test]
fn global_proto_epoch_stays_monotonic_across_u32_reset() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
                var otherProto = { z: 0 };
                var otherChild = Object.create(otherProto);
                otherChild.z;
                var otherFar = Object.create(otherChild);
                otherFar.z;
                var proto = { inherited: 1 };
                var child = Object.create(proto);
                child.own = 2;
                function forInKeys() {
                    var out = [];
                    for (var k in child) out.push(k);
                    return out.join(',');
                }
                function C() {}
                var inst = new C();
                function checkInstance() {
                    return [inst instanceof C, {} instanceof C].join(',');
                }
                var re = /a/;
                function checkRegexp() { return re.test('a'); }
                var dv = new DataView(new ArrayBuffer(16));
                function checkDv() { return dv.byteLength; }
                var proxyHits = 0;
                var px = new Proxy({ a: 1 }, {
                    get: function(t, k) {
                        proxyHits++;
                        return k === 'a' ? 42 : undefined;
                    },
                });
                function checkProxy() { return px.a; }
                function bumpProto() { otherProto.z = (otherProto.z ^ 1) + 1; }
            "#,
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    for _ in 0..2 {
        assert_eq!(call_global_text(vm, "forInKeys", &[]), "own,inherited");
        assert_eq!(call_global_text(vm, "checkInstance", &[]), "true,false");
        assert_eq!(call_global(vm, "checkRegexp", &[]), Value::TRUE);
        assert_eq!(call_global(vm, "checkDv", &[]), Value::from_i32(16));
        assert_eq!(call_global(vm, "checkProxy", &[]), Value::from_i32(42));
    }
    let hits_before = global_value(vm, "proxyHits").as_i32().expect("hits");
    vm.heap.shapes.set_global_proto_epoch_for_test(1u64 << 32);
    vm.heap
        .shapes
        .set_global_proto_epoch_u32_for_test(u32::MAX - 1);
    call_global(vm, "bumpProto", &[]);
    assert_eq!(vm.heap.shapes.global_proto_epoch_u32(), u32::MAX);
    assert!(vm.heap.shapes.global_proto_epoch() > (1u64 << 32));
    assert_eq!(call_global_text(vm, "forInKeys", &[]), "own,inherited");
    assert!(vm.heap.shapes.global_proto_epoch() >= (1u64 << 32));
    assert!(vm.heap.shapes.global_proto_epoch_u32() < 100);
    assert_eq!(call_global_text(vm, "checkInstance", &[]), "true,false");
    assert_eq!(call_global(vm, "checkRegexp", &[]), Value::TRUE);
    assert_eq!(call_global(vm, "checkDv", &[]), Value::from_i32(16));
    assert_eq!(call_global(vm, "checkProxy", &[]), Value::from_i32(42));
    let hits_after = global_value(vm, "proxyHits").as_i32().expect("hits");
    assert!(hits_after > hits_before);
    assert!(vm.heap.shapes.global_proto_epoch() >= (1u64 << 32));
    assert!(vm.heap.shapes.global_proto_epoch_u32() < 100);
}

fn reset_epochs_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.heap.shapes.set_global_proto_epoch_u32_for_test(u32::MAX);
    vm.heap.shapes.set_proto_write_epoch_for_test(u32::MAX);
    let _ = vm.fresh_global_proto_epoch_u32();
    Ok(Value::UNDEFINED)
}

fn register_reset_epochs(vm: &mut Vm) {
    let atom = vm.intern("resetEpochs");
    let value = vm.register_native(atom, reset_epochs_native);
    vm.declare_global(atom, value, true);
}

#[test]
fn live_for_in_and_array_from_observe_mutations_across_epoch_reset() {
    let mut engine = Engine::new().expect("engine");
    register_reset_epochs(&mut engine.realm_mut().vm);
    engine
        .eval_script(
            r#"
                var proto = { keep: 1, gone: 2 };
                var obj = Object.create(proto);
                obj.own = 3;
                function runForIn() {
                    var seen = [];
                    var first = true;
                    for (var k in obj) {
                        seen.push(k);
                        if (first) {
                            first = false;
                            resetEpochs();
                            delete proto.gone;
                        }
                    }
                    return seen.join(',');
                }
            "#,
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.shapes.set_global_proto_epoch_u32_for_test(2);
    assert_eq!(call_global_text(vm, "runForIn", &[]), "own,keep");

    let mut engine = Engine::new().expect("engine");
    register_reset_epochs(&mut engine.realm_mut().vm);
    engine
        .eval_script(
            r#"
                var calls = 0;
                function mapFn(v, i) {
                    calls++;
                    if (i === 0) {
                        resetEpochs();
                        Object.prototype[1] = 777;
                    }
                    return v;
                }
                function runArrayFrom() {
                    var a = Array.from({ length: 2 }, mapFn);
                    return a.length + ':' + a[0] + ':' + a[1];
                }
            "#,
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.shapes.set_global_proto_epoch_u32_for_test(2);
    vm.heap.shapes.set_proto_write_epoch_for_test(2);
    assert_eq!(call_global_text(vm, "runArrayFrom", &[]), "2:undefined:777");
    assert_eq!(global_value(vm, "calls").as_i32(), Some(2));
}
