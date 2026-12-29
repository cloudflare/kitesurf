// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A slow path must root the operand it is not converting: user code run for the other
//! operand can overwrite the only register that still held it, then trigger a collection.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::bigint::BigInt;

use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::SlabClass;
use crate::host::{HostHandle, HostHooks};
use crate::value::{ShapeId, Value};
use crate::vm::{OpResult, Vm, ops};

// `x` is assigned after `hit` captures it, or the upvalue cell keeps a stale copy alive.
// `pad` clears its temporary; gc_zeal roots every register, so only wind_test can fail here.
fn run_dropping_x(x: &str, converted: &str, expr: &str) -> String {
    let source = format!(
        "var n = 'n', P = {{}}; function pad() {{}} \
        function churn() {{ var big = 'w'.repeat(1048576), j; for (var i = 0; i < 64; i++) \
            {{ j = 'a' + i; j = -BigInt(i) - 1n; j = {{}}; }} }} \
        function run() {{ var x; function hit() {{ x = 0; churn(); return {converted}; }} \
            var o = {{ valueOf: hit }}; var k = {{ toString: hit }}; \
            var F = Object.defineProperty(Math.max, 'prototype', {{ get: hit }}); \
            x = {x}; pad(1, 2, 3, 4, 5, 6, 7, 8); return {expr}; }} run()"
    );
    match crate::eval_fresh(&source) {
        Ok(text) => text,
        Err(error) => format!("{:?}: {}", error.kind, error.message),
    }
}

#[test]
fn operand_root_survives_user_code_that_drops_its_variable() {
    let big = "2n ** 70n + BigInt(n.length)";
    let mut failures = Vec::new();
    for (x, converted, expr, expected) in [
        ("'m' + n", "'k'", "o + x", "kmn"),
        ("'m' + n", "'m'", "o < x", "true"),
        ("'m' + n", "'m'", "o >= x", "false"),
        (big, "5", "o > x", "false"),
        (big, "5", "o <= x", "true"),
        (big, "2n ** 71n", "o - x", "1180591620717411303423"),
        (big, "2n", "o * x", "2361183241434822606850"),
        (big, "3n", "o & x", "1"),
        ("Object.create(P)", "P", "x instanceof F", "true"),
        ("Object.create(P)", "'toString'", "k in x", "true"),
    ] {
        let actual = run_dropping_x(x, converted, expr);
        if actual != expected {
            failures.push(format!("{expr}: {actual}, expected {expected}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

struct CollectingHost {
    callable: Value,
    result: Value,
}

impl HostHooks<Vm> for CollectingHost {
    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        if key.is_symbol() {
            return Ok(Value::UNDEFINED);
        }
        vm.collect_garbage(&mut crate::DefaultHost);
        for _ in 0..4 {
            let _ = vm.heap.strings.intern_latin1(b"aa");
            let _ = vm.heap.alloc_bigint(BigInt::from(-1));
            let _ = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
        }
        Ok(self.callable)
    }

    fn host_call(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Ok(self.result)
    }
}

fn collecting_host(vm: &mut Vm, result: Value) -> (CollectingHost, Value) {
    vm.root_temp(result);
    let callable = vm.alloc_host_object(HostHandle::new(61), true);
    vm.root_temp(callable);
    let object = vm.alloc_host_object(HostHandle::new(62), false);
    vm.root_temp(object);
    (CollectingHost { callable, result }, object)
}

#[test]
fn operand_root_keeps_a_compared_string_across_a_collection() {
    let mut vm = Vm::new();
    let result = crate::builtins::sval(&mut vm, "m");
    let (mut host, object) = collecting_host(&mut vm, result);
    let half = vm.heap.strings.intern_latin1(b"mn");
    let right = Value::from_string(vm.heap.strings.rope(half, half));
    let order = ops::less_than(&mut vm, &mut host, object, right);
    assert_eq!(order.ok(), Some(Some(true)));
}

#[test]
fn operand_root_keeps_a_subtracted_bigint_across_a_collection() {
    let mut vm = Vm::new();
    let result = Value::from_bigint(vm.heap.alloc_bigint(BigInt::from(1u8) << 71));
    let (mut host, object) = collecting_host(&mut vm, result);
    let right = Value::from_bigint(vm.heap.alloc_bigint(BigInt::from(1u8) << 70));
    let OpResult::Value(value) = ops::sub_slow(&mut vm, &mut host, object, right, 0) else {
        panic!("subtraction threw");
    };
    let difference = value.as_bigint().and_then(|id| vm.heap.bigint(id));
    assert_eq!(difference, Some(&(BigInt::from(1u8) << 70)));
}

#[test]
fn operand_root_keeps_an_instance_across_a_prototype_lookup() {
    let mut vm = Vm::new();
    let (mut host, _) = collecting_host(&mut vm, Value::UNDEFINED);
    let left = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    let id = left.as_object().expect("object");
    let mut header = vm.heap.header(id);
    header.proto = host.callable.as_object();
    vm.heap.set_header(id, &header);
    let constructor = host.callable;
    let result = ops::instance_of(&mut vm, &mut host, left, constructor);
    assert_eq!(result.ok(), Some(true));
}

#[test]
fn operand_root_keeps_an_equality_operand_across_a_collection() {
    let mut vm = Vm::new();
    let result = crate::builtins::sval(&mut vm, "abab");
    let (mut host, object) = collecting_host(&mut vm, result);
    for object_left in [true, false] {
        let half = vm.heap.strings.intern_latin1(b"ab");
        let rope = Value::from_string(vm.heap.strings.rope(half, half));
        let (left, right) = if object_left {
            (object, rope)
        } else {
            (rope, object)
        };
        let equal = ops::loose_eq(&mut vm, &mut host, left, right);
        assert_eq!(equal.ok(), Some(true), "object left: {object_left}");
    }
}

struct RootedInstanceHost {
    proto: Value,
}

impl HostHooks<Vm> for RootedInstanceHost {
    fn host_instanceof(
        &mut self,
        vm: &mut Vm,
        _lhs: Value,
        _h: HostHandle,
    ) -> Option<Result<bool, JsError>> {
        let _ = vm.collect_garbage(&mut crate::DefaultHost);
        None
    }

    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
    ) -> Result<Value, JsError> {
        let _ = vm.collect_garbage(&mut crate::DefaultHost);
        Ok(self.proto)
    }

    fn host_get_proto(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
    ) -> Result<Option<crate::value::ObjectId>, JsError> {
        let _ = vm.collect_garbage(&mut crate::DefaultHost);
        Ok(self.proto.as_object())
    }
}

#[test]
fn instance_of_roots_operands_across_host_hooks() {
    let mut vm = Vm::new();
    let proto = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    vm.root_temp(proto);
    let host_obj = vm.alloc_host_object(HostHandle::new(10), false);
    vm.root_temp(host_obj);
    let ctor = vm.alloc_host_object(HostHandle::new(9), true);
    vm.root_temp(ctor);
    let left = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    let left_id = left.as_object().expect("left");
    let mut header = vm.heap.header(left_id);
    header.proto = host_obj.as_object();
    vm.heap.set_header(left_id, &header);
    let mut host = RootedInstanceHost { proto };
    let result = ops::instance_of(&mut vm, &mut host, left, ctor);
    assert_eq!(result.ok(), Some(true));
    assert_eq!(vm.heap.kind_of(left_id), crate::heap::ObjectKind::Ordinary);
}
