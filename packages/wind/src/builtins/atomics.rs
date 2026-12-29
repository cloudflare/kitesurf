// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Atomics` object and its static methods over integer TypedArrays.

use crate::bigint::BigInt;

use super::meta::{MethodSpec, install_methods};
use super::object::{define_data, is_callable};
use super::convert::to_primitive;
use super::prelude::{CaptureMode, PreludeSpec};
use super::symbol::SYMBOL_TO_STRING_TAG;
use super::typed_array::view;
use super::typed_array_ops::{
    OOB, TypedArrayKind, element_from_bits, number_bits, range_error, read_le, type_error, write_le,
};
use super::{
    FALSE, Host, R, TRUE, arg, bigint_ops, err, fresh_object, number_ops, set_prop, sval, to_bool,
    to_num, with_roots,
};
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::platform::math;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{Vm, get_property};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const WAIT_HELPER_GLOBAL: &str = "__ks_atomics_wait_helpers";
/// Where the install-time intrinsic captures wait for the first `waitAsync` call.
const WAIT_HELPER_CAPTURED: &str = "__ks_atomics_wait_microtask";
const WAIT_HELPER_PRELUDE: &str = r#"(function(__windQueueMicrotask, reflectApply, WeakMapCtor, MapCtor, PromiseCtor, RangeErrorCtor, weakGet, weakSet, weakDelete, mapGet, mapSet, mapDelete, promiseWithResolvers, arrayPush, arrayPop) {
  var MAX_WAITERS = 65536;
  var buckets = new WeakMapCtor();
  var liveCount = 0;
  function call(fn, self, a, b, c) {
    return reflectApply(fn, self, [a, b, c]);
  }
  function remove(waiter) {
    var bucket = waiter.bucket;
    if (!bucket) { return; }
    var list = bucket.list;
    var last = call(arrayPop, list);
    if (last !== waiter) { list[waiter.pos] = last; last.pos = waiter.pos; }
    waiter.bucket = null;
    liveCount--;
    if (list.length === 0) {
      call(mapDelete, bucket.map, bucket.index);
      bucket.owner.count--;
      if (bucket.owner.count === 0) { call(weakDelete, buckets, bucket.buffer); }
    }
  }
  function finish(waiter, outcome) {
    if (waiter.done) { return false; }
    waiter.done = true;
    waiter.resolve(outcome);
    remove(waiter);
    return true;
  }
  return {
    create: function(buffer, index, timeout) {
      if (liveCount >= MAX_WAITERS) {
        throw new RangeErrorCtor("Too many Atomics.waitAsync waiters");
      }
      var owner = call(weakGet, buckets, buffer);
      if (!owner) {
        owner = { map: new MapCtor(), count: 0 };
        call(weakSet, buckets, buffer, owner);
      }
      var bucket = call(mapGet, owner.map, index);
      if (!bucket) {
        bucket = { buffer: buffer, index: index, map: owner.map, owner: owner, list: [] };
        call(mapSet, owner.map, index, bucket);
        owner.count++;
      }
      var cap = call(promiseWithResolvers, PromiseCtor);
      var waiter = { done: false, resolve: cap.resolve, bucket: bucket, pos: bucket.list.length };
      reflectApply(arrayPush, bucket.list, [waiter]);
      liveCount++;
      if (timeout !== Infinity) {
        __windQueueMicrotask(function() {
          finish(waiter, "timed-out");
        });
      }
      return cap.promise;
    },
    notify: function(buffer, index, count) {
      var owner = call(weakGet, buckets, buffer);
      if (!owner) { return 0; }
      var bucket = call(mapGet, owner.map, index);
      if (!bucket) { return 0; }
      var woken = 0;
      while (bucket.list.length > 0 && woken < count) {
        if (finish(bucket.list[bucket.list.length - 1], "ok")) { woken++; }
      }
      return woken;
    },
    count: function() { return liveCount; }
  };
})"#;

#[rustfmt::skip]
const WAIT_INTRINSICS: [&[&str]; 15] = [
    &["queueMicrotask"],
    &["Reflect", "apply"],
    &["WeakMap"],
    &["Map"],
    &["Promise"],
    &["RangeError"],
    &["WeakMap", "prototype", "get"],
    &["WeakMap", "prototype", "set"],
    &["WeakMap", "prototype", "delete"],
    &["Map", "prototype", "get"],
    &["Map", "prototype", "set"],
    &["Map", "prototype", "delete"],
    &["Promise", "withResolvers"],
    &["Array", "prototype", "push"],
    &["Array", "prototype", "pop"],
];

#[rustfmt::skip]
const WAIT_HELPER_SPEC: PreludeSpec = PreludeSpec {
    source: WAIT_HELPER_PRELUDE,
    capture: CaptureMode::Paths { intrinsics: &WAIT_INTRINSICS, extras: &[] },
    captured: WAIT_HELPER_CAPTURED,
    prefix: &[],
    outputs: &[],
    result_name: WAIT_HELPER_GLOBAL,
    result_hidden: true,
};

#[derive(Clone, Copy)]
struct Target {
    kind: TypedArrayKind,
    buffer: ObjectId,
    offset: usize,
    length: u32,
    shared: bool,
}

#[optimize(size)]
fn require_shared(target: &Target) -> R<()> {
    if !target.shared {
        return Err(type_error("Atomics wait requires a SharedArrayBuffer"));
    }
    Ok(())
}

#[optimize(size)]
fn validate_target(
    vm: &mut Vm,
    host: Host<'_>,
    value: Value,
    wait: bool,
    write: bool,
) -> R<Target> {
    let not_view = || type_error("Atomics requires an integer TypedArray");
    let parts = view::resolve_ta(vm, value).map_err(|_| not_view())?;
    if wait && !matches!(parts.kind, TypedArrayKind::Int32 | TypedArrayKind::BigInt64) {
        return Err(type_error(
            "Atomics wait requires Int32Array or BigInt64Array",
        ));
    }
    if !wait && !view::atomic_integer_kind(parts.kind) {
        return Err(not_view());
    }
    let buffer = parts.buf;
    if vm.heap.kind_of(buffer) != ObjectKind::ArrayBuffer {
        return Err(type_error("Atomics requires an ArrayBuffer-backed view"));
    }
    view::sync_external_buffer(vm, host, buffer);
    let parts = view::resolve_ta(vm, value).map_err(|_| not_view())?;
    if parts.oob {
        return Err(type_error(OOB));
    }
    let data = view::buffer_ref(vm, buffer).map_err(|_| not_view())?;
    if data.is_detached() {
        return Err(type_error("cannot use Atomics on a detached buffer"));
    }
    let size = parts.kind.elem_size() as usize;
    let span = (parts.view.length as usize)
        .checked_mul(size)
        .ok_or_else(not_view)?;
    let start = parts.view.byte_offset as usize;
    let end = start.checked_add(span).ok_or_else(not_view)?;
    if end > view::buffer_byte_len(vm, buffer) {
        return Err(type_error(OOB));
    }
    if write && view::buffer_is_immutable(vm, buffer) {
        return Err(type_error("immutable ArrayBuffer"));
    }
    Ok(Target {
        kind: parts.kind,
        buffer,
        offset: start,
        length: parts.view.length,
        shared: view::buffer_is_shared(vm, buffer),
    })
}

#[optimize(size)]
fn access_index(vm: &mut Vm, host: Host<'_>, target: &Target, value: Value) -> R<usize> {
    let number = if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, host, value)?
    };
    let trunc = if number.is_nan() {
        0.0
    } else {
        math::trunc(number)
    };
    if !trunc.is_finite() || !(0.0..=MAX_SAFE_INTEGER).contains(&trunc) {
        return Err(range_error("Atomics index is out of range"));
    }
    if trunc >= f64::from(target.length) {
        return Err(range_error("Atomics index is out of range"));
    }
    Ok(trunc as usize)
}

/// Revalidates the view after argument conversions, which may have resized or detached it.
fn revalidate_access(
    vm: &mut Vm,
    host: Host<'_>,
    value: Value,
    wait: bool,
    write: bool,
    index: usize,
) -> R<Target> {
    let target = validate_target(vm, host, value, wait, write)?;
    if index >= target.length as usize {
        return Err(range_error("Atomics index is out of range"));
    }
    Ok(target)
}

#[optimize(size)]
fn mask_for(kind: TypedArrayKind) -> u64 {
    let size = kind.elem_size();
    if size == 8 {
        u64::MAX
    } else {
        (1u64 << (size * 8)) - 1
    }
}

#[optimize(size)]
fn read_raw(vm: &mut Vm, host: Host<'_>, target: &Target, index: usize) -> R<u64> {
    let size = target.kind.elem_size() as usize;
    let start = target.offset + index * size;
    if let Some(result) = view::external_atomic_read(vm, host, target.buffer, start, size) {
        return result;
    }
    let data = view::buffer_ref(vm, target.buffer)?;
    if data.is_detached() {
        return Err(type_error("cannot use Atomics on a detached buffer"));
    }
    if !data.is_local() {
        return Err(type_error("TypedArray view is out of bounds"));
    }
    let mut raw = [0u8; 8];
    if !data.read_bytes(start, &mut raw[..size]) {
        return Err(type_error(OOB));
    }
    Ok(read_le(&raw[..size]))
}

#[optimize(size)]
fn write_raw(vm: &mut Vm, host: Host<'_>, target: &Target, index: usize, raw: u64) -> R<()> {
    let size = target.kind.elem_size() as usize;
    let start = target.offset + index * size;
    if let Some(result) = view::external_atomic_write(vm, host, target.buffer, start, size, raw) {
        return result;
    }
    {
        let data = view::buffer_ref(vm, target.buffer)?;
        if data.is_detached() {
            return Err(type_error("cannot use Atomics on a detached buffer"));
        }
        if !data.is_local() {
            return Err(type_error("TypedArray view is out of bounds"));
        }
    }
    if view::buffer_is_immutable(vm, target.buffer) {
        return Err(type_error("immutable ArrayBuffer"));
    }
    let mut bytes = [0u8; 8];
    write_le(&mut bytes[..size], raw);
    let slot = vm.heap.header(target.buffer).payload as u32;
    match vm
        .heap
        .write_array_buffer_bytes(slot, start, &bytes[..size])
    {
        Some(true) => Ok(()),
        Some(false) => Err(range_error("ArrayBuffer allocation failed")),
        None => Err(type_error(OOB)),
    }
}

fn element_value(vm: &mut Vm, kind: TypedArrayKind, raw: u64) -> R<Value> {
    view::element_to_value(vm, kind, element_from_bits(kind, raw))
}

#[optimize(size)]
fn to_bigint_primitive(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    let primitive = to_primitive(vm, host, value, false)?;
    if primitive.is_bigint() {
        return Ok(primitive);
    }
    if primitive.is_bool() {
        let integer = if to_bool(vm, primitive) { 1i32 } else { 0i32 };
        let id = vm.heap.alloc_bigint(BigInt::from(integer));
        return Ok(Value::from_bigint(id));
    }
    let Some(string) = primitive.as_string() else {
        return Err(type_error("cannot convert value to BigInt"));
    };
    let text = vm.heap.strings.to_rust_string_lossy(string);
    let parsed = bigint_ops::from_str_ecma_checked(vm, &text)?
        .ok_or_else(|| err(ErrorKind::SyntaxError, "invalid BigInt string"))?;
    let id = vm.heap.alloc_bigint(parsed);
    Ok(Value::from_bigint(id))
}

#[optimize(size)]
fn bigint_bits(vm: &Vm, value: Value) -> R<u64> {
    let id = value
        .as_bigint()
        .ok_or_else(|| type_error("invalid BigInt value"))?;
    let big = vm
        .heap
        .bigint(id)
        .ok_or_else(|| type_error("invalid BigInt value"))?;
    Ok(view::bigint_low_bits(big))
}

#[optimize(size)]
fn value_bits(vm: &mut Vm, host: Host<'_>, kind: TypedArrayKind, value: Value) -> R<u64> {
    if kind.is_bigint() {
        let converted = to_bigint_primitive(vm, host, value)?;
        return bigint_bits(vm, converted);
    }
    let number = to_num(vm, host, value)?;
    let integer = number_ops::to_integer_or_infinity(number);
    number_bits(kind, integer)
}

#[derive(Clone, Copy)]
enum ModifyOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Exchange,
}

#[optimize(size)]
fn apply_op(op: ModifyOp, old: u64, operand: u64, mask: u64) -> u64 {
    let result = match op {
        ModifyOp::Add => old.wrapping_add(operand),
        ModifyOp::Sub => old.wrapping_sub(operand),
        ModifyOp::And => old & operand,
        ModifyOp::Or => old | operand,
        ModifyOp::Xor => old ^ operand,
        ModifyOp::Exchange => operand,
    };
    result & mask
}

#[optimize(size)]
fn atomics_load(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let typed = arg(args, 0);
    let target = validate_target(vm, host, typed, false, false)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let target = revalidate_access(vm, host, typed, false, false, index)?;
    let raw = read_raw(vm, host, &target, index)?;
    element_value(vm, target.kind, raw)
}

#[optimize(size)]
fn atomics_store(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let typed = arg(args, 0);
    let target = validate_target(vm, host, typed, false, true)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let value = arg(args, 2);
    if target.kind.is_bigint() {
        return with_roots(vm, |vm| {
            let converted = to_bigint_primitive(vm, host, value)?;
            vm.root_temp(converted);
            let raw = bigint_bits(vm, converted)?;
            let target = revalidate_access(vm, host, typed, false, true, index)?;
            write_raw(vm, host, &target, index, raw)?;
            Ok(converted)
        });
    }
    let number = to_num(vm, host, value)?;
    let integer = number_ops::to_integer_or_infinity(number);
    let target = revalidate_access(vm, host, typed, false, true, index)?;
    write_raw(vm, host, &target, index, number_bits(target.kind, integer)?)?;
    Ok(Value::from_number(integer))
}

#[optimize(size)]
fn atomic_modify(vm: &mut Vm, host: Host<'_>, args: &[Value], op: ModifyOp) -> R<Value> {
    let typed = arg(args, 0);
    let target = validate_target(vm, host, typed, false, true)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let mask = mask_for(target.kind);
    let operand = value_bits(vm, host, target.kind, arg(args, 2))?;
    let target = revalidate_access(vm, host, typed, false, true, index)?;
    let old = read_raw(vm, host, &target, index)?;
    write_raw(vm, host, &target, index, apply_op(op, old, operand, mask))?;
    element_value(vm, target.kind, old)
}

macro_rules! atomics_modify {
    ($($native:ident => $op:ident),* $(,)?) => {
        $(
            fn $native(
                vm: &mut Vm,
                host: &mut dyn HostHooks<Vm>,
                _this: Value,
                args: &[Value],
            ) -> R<Value> {
                atomic_modify(vm, host, args, ModifyOp::$op)
            }
        )*
    };
}

atomics_modify! {
    atomics_add => Add,
    atomics_sub => Sub,
    atomics_and => And,
    atomics_or => Or,
    atomics_xor => Xor,
    atomics_exchange => Exchange,
}

#[optimize(size)]
fn atomics_compare_exchange(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let typed = arg(args, 0);
    let target = validate_target(vm, host, typed, false, true)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let expected = value_bits(vm, host, target.kind, arg(args, 2))?;
    let replacement = value_bits(vm, host, target.kind, arg(args, 3))?;
    let target = revalidate_access(vm, host, typed, false, true, index)?;
    let old = read_raw(vm, host, &target, index)?;
    if old == expected {
        write_raw(vm, host, &target, index, replacement)?;
    }
    element_value(vm, target.kind, old)
}

#[optimize(size)]
fn atomics_is_lock_free(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let number = to_num(vm, host, arg(args, 0))?;
    let size = number_ops::to_integer_or_infinity(number);
    let locked = matches!(size, 1.0 | 2.0 | 4.0 | 8.0);
    Ok(if locked { TRUE } else { FALSE })
}

struct WaitParams {
    target: Target,
    index: usize,
    equal: bool,
    timeout: f64,
}

#[optimize(size)]
fn prepare_wait(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<WaitParams> {
    let typed = arg(args, 0);
    let target = validate_target(vm, host, typed, true, false)?;
    require_shared(&target)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let expected = value_bits(vm, host, target.kind, arg(args, 2))?;
    let timeout_number = to_num(vm, host, arg(args, 3))?;
    let timeout = if timeout_number.is_nan() {
        f64::INFINITY
    } else {
        timeout_number.max(0.0)
    };
    let target = revalidate_access(vm, host, typed, true, false, index)?;
    require_shared(&target)?;
    let old = read_raw(vm, host, &target, index)?;
    Ok(WaitParams {
        target,
        index,
        equal: old == expected,
        timeout,
    })
}

#[rustfmt::skip]
#[optimize(size)]
fn call_wait_helper(vm: &mut Vm, host: Host<'_>, method: &str, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        for &value in args {
            vm.root_temp(value);
        }
        let helper = WAIT_HELPER_SPEC.ensure(vm, host)?;
        vm.root_temp(helper);
        let method_atom = vm.atoms.intern(method);
        let function = get_property(vm, host, helper, method_atom)?;
        if !is_callable(vm, function) {
            return Err(err(
                ErrorKind::InternalError,
                "Atomics wait helper is missing",
            ));
        }
        vm.root_temp(function);
        vm.call_value(function, helper, args, host)
    })
}

#[optimize(size)]
fn atomics_wait(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let wait = prepare_wait(vm, host, args)?;
    let outcome = if wait.equal { "timed-out" } else { "not-equal" };
    vm.can_block
        .then(|| sval(vm, outcome))
        .ok_or_else(|| type_error("Atomics.wait cannot be called in this context"))
}

#[optimize(size)]
fn wait_async_result(vm: &mut Vm, host: Host<'_>, is_async: bool, value: Value) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let object = Value::from_object(id);
        vm.root_temp(object);
        set_prop(
            vm,
            host,
            object,
            "async",
            if is_async { TRUE } else { FALSE },
        );
        set_prop(vm, host, object, "value", value);
        Ok(object)
    })
}

#[optimize(size)]
fn atomics_wait_async(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let wait = prepare_wait(vm, host, args)?;
    if !wait.equal || wait.timeout == 0.0 {
        let outcome = if wait.equal { "timed-out" } else { "not-equal" };
        let value = sval(vm, outcome);
        return wait_async_result(vm, host, false, value);
    }
    let buffer = Value::from_object(wait.target.buffer);
    let byte_offset = wait.target.offset + wait.index * wait.target.kind.elem_size() as usize;
    let index = Value::from_number(byte_offset as f64);
    let timeout = Value::from_number(wait.timeout);
    let promise = call_wait_helper(vm, host, "create", &[buffer, index, timeout])?;
    wait_async_result(vm, host, true, promise)
}

#[optimize(size)]
fn atomics_notify(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let typed = arg(args, 0);
    let target = validate_target(vm, host, typed, true, false)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let count_arg = arg(args, 2);
    let count = if count_arg.is_undefined() {
        f64::INFINITY
    } else {
        let number = to_num(vm, host, count_arg)?;
        number_ops::to_integer_or_infinity(number).max(0.0)
    };
    if !target.shared {
        return Ok(Value::from_i32(0));
    }
    let target = revalidate_access(vm, host, typed, true, false, index)?;
    let buffer = Value::from_object(target.buffer);
    let byte_offset = target.offset + index * target.kind.elem_size() as usize;
    let index = Value::from_number(byte_offset as f64);
    let count = Value::from_number(count);
    call_wait_helper(vm, host, "notify", &[buffer, index, count])
}

#[optimize(size)]
fn atomics_pause(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let count = arg(args, 0);
    if count.is_undefined() {
        return Ok(Value::UNDEFINED);
    }
    let number = to_num(vm, host, count)?;
    let value = number_ops::to_integer_or_infinity(number);
    if !(0.0..=MAX_SAFE_INTEGER).contains(&value) {
        return Err(range_error("Atomics.pause count is out of range"));
    }
    Ok(Value::UNDEFINED)
}

#[rustfmt::skip]
const ATOMICS_METHODS: [MethodSpec; 14] = [
    MethodSpec::named("add", atomics_add, 3),
    MethodSpec::named("and", atomics_and, 3),
    MethodSpec::named("compareExchange", atomics_compare_exchange, 4),
    MethodSpec::named("exchange", atomics_exchange, 3),
    MethodSpec::named("isLockFree", atomics_is_lock_free, 1),
    MethodSpec::named("load", atomics_load, 2),
    MethodSpec::named("notify", atomics_notify, 3),
    MethodSpec::named("or", atomics_or, 3),
    MethodSpec::named("pause", atomics_pause, 0),
    MethodSpec::named("store", atomics_store, 3),
    MethodSpec::named("sub", atomics_sub, 3),
    MethodSpec::named("wait", atomics_wait, 4),
    MethodSpec::named("waitAsync", atomics_wait_async, 4),
    MethodSpec::named("xor", atomics_xor, 3),
];

/// Installs the global `Atomics` object and its static methods.
#[rustfmt::skip]
#[optimize(size)]
#[inline(never)]
pub(crate) fn install_atomics_builtins(vm: &mut Vm) {
    let atomics_atom = vm.atoms.intern("Atomics");
    let existing = vm.global_binding(atomics_atom).map(|binding| binding.value);
    let object_proto = vm.intrinsics.object_proto;
    let _ = with_roots(vm, |vm| -> R<()> {
        let atomics = existing.and_then(Value::as_object).unwrap_or_else(|| {
            fresh_object(
                vm,
                ObjectKind::Ordinary,
                SlabClass::Class3,
                ShapeId::EMPTY,
                object_proto,
            )
        });
        let value = Value::from_object(atomics);
        vm.root_temp(value);
        vm.declare_global(atomics_atom, value, true);
        let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
        let tag = sval(vm, "Atomics");
        vm.root_temp(tag);
        let _ = define_data(vm, atomics, tag_atom, tag, PropertyFlags::CONFIGURABLE)?;
        let mut host = crate::DefaultHost;
        install_methods(vm, &mut host, value, &ATOMICS_METHODS);
        WAIT_HELPER_SPEC.capture(vm, &mut host)?;
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

    use crate::error::ErrorKind;

    fn eval(source: &str) -> String {
        crate::eval_fresh_with_options(source, crate::RealmOptions::with_proposals())
            .unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn failure(source: &str) -> ErrorKind {
        match crate::eval_fresh_with_options(source, crate::RealmOptions::with_proposals()) {
            Ok(value) => panic!("{source}: expected error, got {value}"),
            Err(error) => error.kind,
        }
    }

    fn assert_failure(sources: &[&str], kind: ErrorKind) {
        for source in sources {
            assert_eq!(failure(source), kind, "{source}");
        }
    }

    #[test]
    fn atomics_object_shape_and_descriptors() {
        assert_eq!(eval("typeof Atomics"), "object");
        let tag_checks = r#"
            var tag = Object.getOwnPropertyDescriptor(Atomics, Symbol.toStringTag);
            var global = Object.getOwnPropertyDescriptor(globalThis, "Atomics");
            var load = Object.getOwnPropertyDescriptor(Atomics, "load");
            [(Object.getPrototypeOf(Atomics) === Object.prototype), tag.value, tag.writable,
             tag.enumerable, tag.configurable, global.writable, global.enumerable,
             global.configurable, load.enumerable, load.writable, load.configurable].join(",");
        "#;
        assert_eq!(
            eval(tag_checks),
            "true,Atomics,false,false,true,true,false,true,false,true,true"
        );
        let names = "[Atomics.add.length, Atomics.compareExchange.length, Atomics.load.length, \
                     Atomics.isLockFree.length, Atomics.notify.length, Atomics.wait.length, \
                     Atomics.waitAsync.length, Atomics.pause.length].join(':');";
        assert_eq!(eval(names), "3:4:2:1:3:4:4:0");
        assert_eq!(eval("Atomics.load.name + Atomics.pause.name"), "loadpause");
        assert_failure(&["Atomics()", "new Atomics()"], ErrorKind::TypeError);
        assert_eq!(eval("typeof Atomics.pause()"), "undefined");
        assert_eq!(
            eval("typeof Atomics.pause(3) === typeof Atomics.pause(NaN)"),
            "true"
        );
        assert_failure(&["Atomics.pause(Symbol())"], ErrorKind::TypeError);
        assert_failure(
            &["Atomics.pause(-1)", "Atomics.pause(Infinity)"],
            ErrorKind::RangeError,
        );
    }

    #[test]
    fn atomics_load_and_store_across_integer_views() {
        let src = r#"
            var a = new Int32Array(new SharedArrayBuffer(16));
            var loaded = [Atomics.store(a, 0, 42), Atomics.load(a, 0), a[0]].join(",");
            Atomics.store(a, 1, 0x7fffffff); var wrapped = [Atomics.add(a, 1, 1), Atomics.load(a, 1)].join(",");
            var b = new Uint8Array(new ArrayBuffer(4)); var closed = [Atomics.store(b, 0, 300), Atomics.load(b, 0)].join(",");
            var c = new Int8Array(new SharedArrayBuffer(4)); var signed = [Atomics.store(c, 0, -1), Atomics.load(c, 0)].join(",");
            var d = new Uint16Array(new SharedArrayBuffer(4)); var sixteen = [Atomics.store(d, 0, -2), Atomics.load(d, 0)].join(",");
            [loaded, wrapped, closed, signed, sixteen].join("|");
        "#;
        assert_eq!(
            eval(src),
            "42,42,42|2147483647,-2147483648|300,44|-1,-1|-2,65534"
        );
        let src = r#"
            var a = new Int32Array(new SharedArrayBuffer(8)); [Object.is(Atomics.store(a, 0, -0), 0),
             a[0], Atomics.store(a, 1, 3.9), a[1], Atomics.store(a, 0, undefined), a[0]].join(",");
        "#;
        assert_eq!(eval(src), "true,0,3,3,0,0");
    }

    #[test]
    fn atomics_bitwise_rmw_exchange_and_compare_exchange() {
        let src = r#"
            var a = new Int32Array(new SharedArrayBuffer(8));
            Atomics.store(a, 0, 0x33333333); var and = [Atomics.and(a, 0, 0x55555555), a[0]].join(",");
            Atomics.store(a, 0, 0x33333333); var xor = [Atomics.xor(a, 0, 0x55555555), a[0] === (0x33333333 ^ 0x55555555)].join(",");
            Atomics.store(a, 0, 10); var sub = [Atomics.sub(a, 0, 3), a[0]].join(",");
            var exchange = [Atomics.exchange(a, 0, 99), a[0]].join(",");
            var b = new Uint8Array(new SharedArrayBuffer(2)); Atomics.store(b, 0, 0x0f);
            var or = [Atomics.or(b, 0, 0x30), b[0]].join(",");
            [and, xor, sub, exchange, or].join("|");
        "#;
        assert_eq!(
            eval(src),
            "858993459,286331153|858993459,true|10,7|7,99|15,63"
        );
        let src = r#"
            var a = new Int32Array(new SharedArrayBuffer(8)); Atomics.store(a, 0, 7);
            var hit = [Atomics.compareExchange(a, 0, 7, 11), Atomics.load(a, 0)].join(",");
            Atomics.store(a, 0, 7); var miss = [Atomics.compareExchange(a, 0, 8, 11), Atomics.load(a, 0)].join(",");
            [hit, miss].join("|");
        "#;
        assert_eq!(eval(src), "7,11|7,7");
    }

    #[test]
    fn atomics_bigint64_and_biguint64_views() {
        let src = r#"
            var a = new BigInt64Array(new SharedArrayBuffer(16));
            [String(Atomics.store(a, 0, 5n)), String(Atomics.add(a, 0, 10n)), String(Atomics.load(a, 0)),
             String(Atomics.sub(a, 0, 3n)), String(Atomics.and(a, 0, 0xfn)), String(Atomics.load(a, 0))].join(",");
        "#;
        assert_eq!(eval(src), "5,5,15,15,12,12");
        let src = r#"
            var a = new BigUint64Array(new SharedArrayBuffer(16)); String(Atomics.store(a, 0, -1n));
            [String(Atomics.load(a, 0)), String(Atomics.compareExchange(a, 0, -1n, 42n)),
             String(Atomics.load(a, 0)), String(Atomics.exchange(a, 0, 7n)), String(Atomics.load(a, 0))].join(",");
        "#;
        assert_eq!(
            eval(src),
            "18446744073709551615,18446744073709551615,42,42,7"
        );
        let src = r#"
            var a = new BigInt64Array(new SharedArrayBuffer(16));
            var object = { valueOf: function() { return 7n; } };
            var primitive = { [Symbol.toPrimitive]: function() { return 9n; } };
            [String(Atomics.store(a, 0, object)), String(Atomics.store(a, 1, primitive)),
             String(Atomics.load(a, 0)), String(Atomics.load(a, 1)), String(Atomics.store(a, 0, "3"))].join(",");
        "#;
        assert_eq!(eval(src), "7,9,7,9,3");
    }

    #[test]
    fn atomics_validation_rejects_bad_views_and_indices() {
        assert_failure(
            &[
                "Atomics.load(new Float32Array(new SharedArrayBuffer(4)), 0)",
                "Atomics.store(new Float64Array(new SharedArrayBuffer(8)), 0, 1)",
                "Atomics.add(new Uint8ClampedArray(new SharedArrayBuffer(4)), 0, 1)",
                "Atomics.load(new DataView(new ArrayBuffer(4)), 0)",
                "Atomics.load({}, 0)",
                "var b = new ArrayBuffer(4); var a = new Int32Array(b); b.transfer(); Atomics.load(a, 0)",
                "var a = new Float32Array(new SharedArrayBuffer(4)); \
                 var i = { valueOf: function() { throw new Error('coerced'); } }; Atomics.load(a, i)",
                "var a = new BigInt64Array(new SharedArrayBuffer(8)); Atomics.store(a, 0, 1)",
                "var a = new Int32Array(new SharedArrayBuffer(8)); Atomics.store(a, 0, Symbol())",
            ],
            ErrorKind::TypeError,
        );
        assert_failure(
            &[
                "Atomics.load(new Int32Array(new SharedArrayBuffer(8)), 2)",
                "Atomics.load(new Int32Array(new SharedArrayBuffer(8)), -1)",
                "Atomics.load(new Int32Array(new SharedArrayBuffer(8)), Infinity)",
                "Atomics.load(new Int32Array(new SharedArrayBuffer(0)), NaN)",
            ],
            ErrorKind::RangeError,
        );
    }

    #[test]
    fn atomics_is_lock_free_reports_supported_sizes() {
        let src = "[1, 2, 4, 8].map(function(n) { return Atomics.isLockFree(n); }).join(',')";
        assert_eq!(eval(src), "true,true,true,true");
        let cases = "[Atomics.isLockFree(0), Atomics.isLockFree(3), Atomics.isLockFree(3.14), \
                     Atomics.isLockFree('2'), Atomics.isLockFree(true), \
                     Atomics.isLockFree(NaN), Atomics.isLockFree(Infinity)].join(',')";
        assert_eq!(eval(cases), "false,false,false,true,true,false,false");
    }

    #[test]
    fn atomics_wait_wait_async_and_notify() {
        let src = r#"
            var a = new Int32Array(new SharedArrayBuffer(8)); Atomics.store(a, 0, 5);
            var equal = Atomics.wait(a, 0, 5, 0); var different = Atomics.wait(a, 0, 4, 0);
            var b = new BigInt64Array(new SharedArrayBuffer(8)); var bigEqual = Atomics.wait(b, 0, 0n, 0);
            Atomics.store(b, 0, 1n); var bigDifferent = Atomics.wait(b, 0, 0n, 0);
            [equal, different, bigEqual, bigDifferent].join(",");
        "#;
        assert_eq!(eval(src), "timed-out,not-equal,timed-out,not-equal");
        assert_failure(
            &[
                "Atomics.wait(new Int32Array(new ArrayBuffer(8)), 0, 0, 0)",
                "Atomics.wait(new Int16Array(new SharedArrayBuffer(8)), 0, 0, 0)",
                "Atomics.wait(new BigUint64Array(new SharedArrayBuffer(8)), 0, 0, 0)",
                "Atomics.waitAsync(new Int32Array(new ArrayBuffer(8)), 0, 0)",
                "Atomics.notify(new Int16Array(new SharedArrayBuffer(8)), 0, 0)",
                "Atomics.notify(new Int32Array(new SharedArrayBuffer(8)), 0, Symbol())",
            ],
            ErrorKind::TypeError,
        );
        let async_src = r#"
            var a = new Int32Array(new SharedArrayBuffer(8)); var one = Atomics.waitAsync(a, 0, 1);
            var two = Atomics.waitAsync(a, 0, 0, 0); var b = new BigInt64Array(new SharedArrayBuffer(8));
            var three = Atomics.waitAsync(b, 0, 1n);
            [one.async, one.value, Object.keys(one).join("+"), two.async, two.value, three.value].join(",");
        "#;
        assert_eq!(
            eval(async_src),
            "false,not-equal,async+value,false,timed-out,not-equal"
        );
        let notify_src = r#"
            var a = new Int32Array(new SharedArrayBuffer(8)); var b = new Int32Array(new ArrayBuffer(8));
            [Atomics.notify(a, 0), Atomics.notify(a, 0, 1), Atomics.notify(a, 0, undefined), Atomics.notify(b, 0, 0)].join(",");
        "#;
        assert_eq!(eval(notify_src), "0,0,0,0");
        let gsab = r#"
            var gsab = new SharedArrayBuffer(0, { maxByteLength: 4 }); var ta = new Int32Array(gsab);
            var index = { valueOf: function() { gsab.grow(4); return 0; } };
            Atomics.wait(ta, index, 0, 0);
        "#;
        let bad_index = "var a = new Int32Array(new SharedArrayBuffer(8)); \
                         Atomics.wait(a, { valueOf: function() { throw new RangeError('x'); } }, 0, 0)";
        assert_failure(
            &[
                "Atomics.notify(new Int32Array(new SharedArrayBuffer(8)), 2, 0)",
                gsab,
                bad_index,
            ],
            ErrorKind::RangeError,
        );
    }

    #[test]
    fn atomics_wait_async_promises_and_notify_counts() {
        let mut engine = crate::Engine::new().expect("engine");
        let setup = r#"
            var i32a = new Int32Array(new SharedArrayBuffer(8));
            var big = new BigInt64Array(new SharedArrayBuffer(8));
            var outcomes = [];
            var first = Atomics.waitAsync(i32a, 0, 0);
            var second = Atomics.waitAsync(i32a, 0, 0);
            first.value.then(function(value) { outcomes.push("i32:" + value); });
            second.value.then(function(value) { outcomes.push("i32b:" + value); });
            var bigWait = Atomics.waitAsync(big, 0, 0n);
            bigWait.value.then(function(value) { outcomes.push("big:" + value); });
            [first.async, second.async, bigWait.async].join(",");
        "#;
        assert_eq!(engine.eval_script(setup).expect("setup"), "true,true,true");
        assert_eq!(
            engine
                .eval_script("Atomics.notify(i32a, 0, 1)")
                .expect("one"),
            "1"
        );
        assert_eq!(
            engine.eval_script("Atomics.notify(i32a, 0)").expect("rest"),
            "1"
        );
        assert_eq!(
            engine.eval_script("Atomics.notify(big, 0)").expect("big"),
            "1"
        );
        assert_eq!(
            engine
                .eval_script("outcomes.sort().join(',')")
                .expect("outcomes"),
            "big:ok,i32:ok,i32b:ok"
        );
        engine
            .eval_script(
                "var timed = null; \
                 Atomics.waitAsync(i32a, 0, 0, 10).value.then(function(value) { timed = value; });",
            )
            .expect("timer");
        assert_eq!(engine.eval_script("timed").expect("timed"), "timed-out");
    }

    fn pending_waiters(engine: &mut crate::Engine) -> i32 {
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.atoms.intern(super::WAIT_HELPER_GLOBAL);
        let helper = vm.hidden_global(atom).expect("wait helper");
        let count_atom = vm.atoms.intern("count");
        let mut host = crate::DefaultHost;
        let count_fn =
            crate::vm::get_property(vm, &mut host, helper, count_atom).expect("count helper");
        vm.call_value(count_fn, helper, &[], &mut host)
            .expect("count waiters")
            .as_i32()
            .expect("integer count")
    }

    #[test]
    fn atomics_wait_async_timeout_compacts_settled_waiters() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var a = new Int32Array(new SharedArrayBuffer(8)); \
                 Atomics.waitAsync(a, 0, 0, 10); Atomics.waitAsync(a, 0, 0, 10);",
            )
            .expect("timed waiters");
        assert_eq!(pending_waiters(&mut engine), 0);
        engine
            .eval_script("var live = Atomics.waitAsync(a, 0, 0);")
            .expect("live waiter");
        assert_eq!(pending_waiters(&mut engine), 1);
        assert_eq!(
            engine
                .eval_script("Atomics.notify(a, 0, 5)")
                .expect("notify"),
            "1"
        );
        assert_eq!(pending_waiters(&mut engine), 0);
    }

    #[test]
    fn the_first_wait_async_uses_the_microtask_of_the_fresh_realm() {
        let mut engine = crate::Engine::new().expect("engine");
        let setup = r#"
            var outcome = 'pending';
            var a = new Int32Array(new SharedArrayBuffer(8));
            globalThis.queueMicrotask = function () { throw new Error('page microtask'); };
            Atomics.waitAsync(a, 0, 0, 1).value.then(function (value) { outcome = value; });
        "#;
        engine.eval_script(setup).expect("setup");
        assert_eq!(engine.eval_script("outcome").expect("outcome"), "timed-out");
    }

    #[test]
    fn atomics_write_methods_reject_immutable_buffers() {
        let make = "var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());";
        let writes = [
            "Atomics.store(a,0,1)",
            "Atomics.add(a,0,1)",
            "Atomics.sub(a,0,1)",
            "Atomics.and(a,0,1)",
            "Atomics.or(a,0,1)",
            "Atomics.xor(a,0,1)",
            "Atomics.exchange(a,0,1)",
            "Atomics.compareExchange(a,0,0,1)",
        ];
        let mut sources = Vec::new();
        for call in writes {
            sources.push(format!("{make}{call}"));
        }
        let coercion = [
            "var calls=[];var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());\
             try{Atomics.add(a,{valueOf(){calls.push('i');return 0}},\
             {valueOf(){calls.push('v');return 1}})}catch(e){calls.push(e.constructor.name)}\
             calls.join(',')",
            "var calls=[];var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());\
             try{Atomics.compareExchange(a,{valueOf(){calls.push('i');return 0}},\
             {valueOf(){calls.push('e');return 0}},\
             {valueOf(){calls.push('r');return 1}})}catch(e){calls.push(e.constructor.name)}\
             calls.join(',')",
            "var calls=[];var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());\
             try{Atomics.store(a,{valueOf(){calls.push('i');return 0}},\
             {valueOf(){calls.push('v');return 1}})}catch(e){calls.push(e.constructor.name)}\
             calls.join(',')",
            "var b=(new ArrayBuffer(8)).transferToImmutable();var a=new Int32Array(b);\
             try{Atomics.store(a,0,1);'no'}catch(e){e.constructor.name}",
        ];
        for src in &coercion {
            assert_eq!(eval(src), "TypeError", "{src}");
        }
        for src in &sources {
            assert_eq!(failure(src), ErrorKind::TypeError, "{src}");
        }
        assert_eq!(
            eval(
                "var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());Atomics.load(a,0)"
            ),
            "0"
        );
        assert_eq!(
            eval(
                "var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());Atomics.notify(a,0)"
            ),
            "0"
        );
        assert_eq!(
            eval(
                "var calls=[];var a=new Int32Array((new ArrayBuffer(8)).transferToImmutable());\
                  Atomics.notify(a,{valueOf(){calls.push('i');return 0}},\
                  {valueOf(){calls.push('c');return 1}});calls.join(',')"
            ),
            "i,c"
        );
        assert_eq!(
            eval("var a=new Int32Array(new ArrayBuffer(8));Atomics.store(a,0,5)"),
            "5"
        );
        assert_eq!(
            eval("var a=new Int32Array(new SharedArrayBuffer(8));Atomics.add(a,0,2)"),
            "0"
        );
    }

    #[test]
    fn wait_helper_is_hidden_and_waiter_keys_use_byte_offsets() {
        let checks = r#"
            (function () {
              var out = [];
              var names = Object.getOwnPropertyNames(globalThis);
              out.push(names.indexOf("__ks_atomics_wait_helpers") === -1);
              out.push(names.indexOf("__ks_atomics_wait_microtask") === -1);
              out.push(globalThis["__ks_atomics_wait_helpers"] === undefined);
              out.push(globalThis["__ks_atomics_wait_microtask"] === undefined);
              try { __ks_atomics_wait_helpers; out.push("read"); }
              catch (e) { out.push(e.name); }
              try { __ks_atomics_wait_microtask; out.push("read"); }
              catch (e) { out.push(e.name); }
              try {
                (function () { "use strict";
                  __ks_atomics_wait_helpers = { create: function () { throw new Error("h"); } };
                })();
                out.push("wrote");
              } catch (e) { out.push(e.name); }
              try {
                (function () { "use strict";
                  __ks_atomics_wait_microtask = function () { throw new Error("h"); };
                })();
                out.push("wrote");
              } catch (e) { out.push(e.name); }
              return out.join(",");
            })()
        "#;
        assert_eq!(
            eval(checks),
            "true,true,true,true,ReferenceError,ReferenceError,ReferenceError,ReferenceError"
        );
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var sab = new SharedArrayBuffer(16); var a = new Int32Array(sab, 0); \
                 var b = new Int32Array(sab, 4); var w = Atomics.waitAsync(a, 1, 0);",
            )
            .expect("setup");
        assert_eq!(
            engine
                .eval_script("Atomics.notify(b, 0, 1)")
                .expect("notify"),
            "1"
        );
        assert_eq!(
            engine
                .eval_script("Atomics.notify(a, 0, 1)")
                .expect("other"),
            "0"
        );
        engine
            .eval_script(
                "globalThis['__ks_atomics_wait_helpers'] = \
                 { create: function () { throw new Error('hijack'); } }; \
                 globalThis['__ks_atomics_wait_microtask'] = function () { \
                   throw new Error('hijack'); }; \
                 var w2 = Atomics.waitAsync(a, 0, 0);",
            )
            .expect("hidden");
        assert_eq!(
            engine
                .eval_script("Atomics.notify(a, 0, 1)")
                .expect("notify2"),
            "1"
        );
    }

    #[test]
    fn wait_async_uses_captured_reflect_apply() {
        let source = "var sab = new SharedArrayBuffer(4); \
            var saved = Function.prototype.call; \
            Function.prototype.call = function () { return 0; }; \
            var result = Atomics.waitAsync(new Int32Array(sab), 0, 0); \
            Function.prototype.call = saved; \
            [result.async, typeof result.value.then].join(',')";
        assert_eq!(eval(source), "true,function");
    }
}
