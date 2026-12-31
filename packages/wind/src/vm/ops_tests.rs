// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::heap::SlabClass;
use crate::host::HostHandle;
use crate::value::{ObjectId, ShapeId};

struct InstanceHost {
    hook: Option<bool>,
    proto: Value,
    proto_id: Option<ObjectId>,
    hook_calls: u32,
    get_calls: u32,
    proto_calls: u32,
    last_atom: Option<Atom>,
}
impl InstanceHost {
    fn new(hook: Option<bool>, proto: Value) -> Self {
        Self {
            hook,
            proto,
            proto_id: None,
            hook_calls: 0,
            get_calls: 0,
            proto_calls: 0,
            last_atom: None,
        }
    }
}
impl HostHooks<Vm> for InstanceHost {
    fn host_instanceof(
        &mut self,
        _vm: &mut Vm,
        _lhs: Value,
        _h: HostHandle,
    ) -> Option<Result<bool, JsError>> {
        self.hook_calls += 1;
        self.hook.map(Ok)
    }
    fn host_get_prop(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        self.get_calls += 1;
        self.last_atom = Some(key);
        Ok(self.proto)
    }
    fn host_get_proto(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
    ) -> Result<Option<ObjectId>, JsError> {
        self.proto_calls += 1;
        Ok(self.proto_id)
    }
}

fn object_with_proto(vm: &mut Vm, proto: Option<ObjectId>) -> Value {
    let value = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    vm.root_temp(value);
    let id = value.as_object().expect("object id");
    let mut header = vm.heap.header(id);
    header.proto = proto;
    vm.heap.set_header(id, &header);
    value
}
#[test]
fn instance_of_prefers_host_hook_and_skips_prototype_lookup() {
    let mut vm = Vm::new();
    let lhs = object_with_proto(&mut vm, None);
    let ctor = vm.alloc_host_object(HostHandle::new(9), true);
    vm.root_temp(ctor);
    let mut host = InstanceHost::new(Some(true), Value::UNDEFINED);
    assert!(instance_of(&mut vm, &mut host, lhs, ctor).expect("host instanceof"));
    assert_eq!((host.hook_calls, host.get_calls), (1, 0));
    host.hook = Some(false);
    assert!(!instance_of(&mut vm, &mut host, lhs, ctor).expect("host instanceof false"));
    assert_eq!((host.hook_calls, host.get_calls), (2, 0));
}
#[test]
fn instance_of_falls_back_to_prototype_walk_when_host_returns_none() {
    let mut vm = Vm::new();
    let proto = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    vm.root_temp(proto);
    let proto_id = proto.as_object().expect("proto id");
    let lhs = object_with_proto(&mut vm, Some(proto_id));
    let ctor = vm.alloc_host_object(HostHandle::new(9), true);
    vm.root_temp(ctor);
    let mut host = InstanceHost::new(None, proto);
    assert!(instance_of(&mut vm, &mut host, lhs, ctor).expect("fallback instanceof"));
    assert_eq!((host.hook_calls, host.get_calls), (1, 1));
    assert_eq!(host.last_atom, Some(vm.intern("prototype")));
    let other = object_with_proto(&mut vm, None);
    assert!(!instance_of(&mut vm, &mut host, other, ctor).expect("fallback false"));
    assert_eq!((host.hook_calls, host.get_calls), (2, 2));
}
#[test]
fn instance_of_non_callable_host_still_throws() {
    let mut vm = Vm::new();
    let lhs = object_with_proto(&mut vm, None);
    let ctor = vm.alloc_host_object(HostHandle::new(9), false);
    vm.root_temp(ctor);
    let mut host = InstanceHost::new(Some(true), Value::UNDEFINED);
    let error = instance_of(&mut vm, &mut host, lhs, ctor).expect_err("not callable");
    assert_eq!(error.kind, ErrorKind::TypeError);
    assert_eq!((host.hook_calls, host.get_calls), (0, 0));
}
#[test]
fn instance_of_walks_host_prototype_chain() {
    let mut vm = Vm::new();
    let proto = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    vm.root_temp(proto);
    let proto_id = proto.as_object().expect("proto id");
    let lhs = vm.alloc_host_object(HostHandle::new(11), false);
    vm.root_temp(lhs);
    let ctor = vm.alloc_host_object(HostHandle::new(9), true);
    vm.root_temp(ctor);
    let mut host = InstanceHost::new(None, proto);
    host.proto_id = Some(proto_id);
    assert!(instance_of(&mut vm, &mut host, lhs, ctor).expect("host instanceof true"));
    assert!(host.proto_calls >= 1);
    host.proto_id = None;
    assert!(!instance_of(&mut vm, &mut host, lhs, ctor).expect("host instanceof false"));
}
struct PrimitiveHost {
    to_string_fn: Value,
    get_calls: u32,
    call_calls: u32,
}
impl HostHooks<Vm> for PrimitiveHost {
    fn host_get_prop(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        self.get_calls += 1;
        if key.is_symbol() {
            return Ok(Value::UNDEFINED);
        }
        Ok(self.to_string_fn)
    }
    fn host_call(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        self.call_calls += 1;
        Ok(crate::builtins::sval(vm, "host-primitive"))
    }
}
#[test]
fn host_object_primitive_conversion_uses_active_host() {
    let mut realm = crate::realm::Realm::new().expect("realm");
    let callable = realm.vm.alloc_host_object(HostHandle::new(31), true);
    realm.vm.root_temp(callable);
    let mut host = PrimitiveHost {
        to_string_fn: callable,
        get_calls: 0,
        call_calls: 0,
    };
    let object = realm.vm.alloc_host_object(HostHandle::new(32), false);
    let atom = realm.vm.intern("hostObj");
    realm.vm.declare_global(atom, object, true);
    let add = realm
        .vm
        .eval_source(r#""prefix" + hostObj"#, &mut host)
        .expect("host add");
    let text = crate::builtins::to_text(&mut realm.vm, &mut host, add).expect("add string");
    assert_eq!(text, "prefixhost-primitive");
    let string_call = realm
        .vm
        .eval_source("String(hostObj)", &mut host)
        .expect("host String()");
    let text =
        crate::builtins::to_text(&mut realm.vm, &mut host, string_call).expect("String string");
    assert_eq!(text, "host-primitive");
    assert!(host.get_calls >= 4);
    assert!(host.call_calls >= 2);
}

#[test]
fn bit_or_with_undefined_matches_v8() {
    let source = "\
        function bor(a, b) { return a | b; } \
        const vals = [ \
          bor(undefined, 0), bor(undefined, 42), bor(undefined, -1), \
          bor(undefined, 2147483647), bor(undefined, -2147483648), \
          bor(0, undefined), bor(42, undefined), bor(-1, undefined), \
          bor(undefined, 1.5), bor(1.5, undefined), bor(undefined, undefined), \
        ]; \
        const errs = []; \
        try { bor(undefined, 1n); } catch (e) { errs.push(e.name); } \
        try { bor(1n, undefined); } catch (e) { errs.push(e.name); } \
        try { bor({ valueOf() { throw new RangeError('vof'); } }, undefined); } \
        catch (e) { errs.push(e.name + ':' + e.message); } \
        const bin = []; \
        for (let i = 0; i < 4; i++) bin[i >> 1] |= (i + 1) << ((i & 1) * 8); \
        [vals.join(), errs.join(), bin.join()].join('|')";
    assert_eq!(
        crate::eval_fresh(source).expect("bit_or"),
        "0,42,-1,2147483647,-2147483648,0,42,-1,1,1,0|\
         TypeError,TypeError,RangeError:vof|513,1027"
    );
}
