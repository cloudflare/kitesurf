// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Atomics` object and its static methods over integer TypedArrays.

use num_bigint::BigInt;

use super::object::{define_data, is_callable};
use super::convert::to_primitive;
use super::symbol::SYMBOL_TO_STRING_TAG;
use super::typed_array::view;
use super::typed_array_ops::{
    OOB, TypedArrayKind, TypedElement, element_from_bits, number_bits, read_le, write_le,
};
use super::{
    FALSE, Host, R, TRUE, arg, bigint_ops, err, fresh_object, number_ops, set_prop, sval, to_bool,
    to_num, with_roots,
};
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

/// Flag bit marking a SharedArrayBuffer, mirroring `typed_array/view.rs`.
const AB_SHARED_FLAG: u16 = 1 << 9;
/// Flag bit marking an immutable ArrayBuffer, mirroring `typed_array/view.rs`.
const AB_IMMUTABLE_FLAG: u16 = 1 << 13;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const WAIT_HELPER_GLOBAL: &str = "__ks_atomics_wait_helpers";
/// Where the install-time `queueMicrotask` waits for the first `waitAsync` call.
const WAIT_HELPER_CAPTURED: &str = "\0ks_atomics_wait_microtask";
const WAIT_HELPER_PRELUDE: &str = r#"(function(__windQueueMicrotask) {
  var waiters = [];
  function settle(waiter, outcome) {
    if (waiter.done) { return false; }
    waiter.done = true;
    waiter.resolve(outcome);
    return true;
  }
  return {
    create: function(buffer, index, timeout) {
      var cap = Promise.withResolvers();
      var waiter = { buffer: buffer, index: index, done: false, resolve: cap.resolve };
      waiters.push(waiter);
      if (timeout !== Infinity) {
        __windQueueMicrotask(function() { settle(waiter, "timed-out"); });
      }
      return cap.promise;
    },
    notify: function(buffer, index, count) {
      var woken = 0;
      for (var i = 0; i < waiters.length && woken < count; i++) {
        var waiter = waiters[i];
        if (!waiter.done && waiter.buffer === buffer && waiter.index === index) {
          if (settle(waiter, "ok")) { woken++; }
        }
      }
      if (woken > 0) {
        waiters = waiters.filter(function(waiter) { return !waiter.done; });
      }
      return woken;
    }
  };
})"#;

struct BuiltinHost;
impl HostHooks<Vm> for BuiltinHost {}

#[derive(Clone, Copy)]
struct Target {
    kind: TypedArrayKind,
    buffer: ObjectId,
    offset: usize,
    length: u32,
    shared: bool,
}

fn type_error(message: &str) -> crate::error::JsError {
    err(ErrorKind::TypeError, message)
}

fn range_error(message: &str) -> crate::error::JsError {
    err(ErrorKind::RangeError, message)
}

fn validate_target(
    vm: &mut Vm,
    host: Host<'_>,
    value: Value,
    wait: bool,
    write: bool,
) -> R<Target> {
    let not_view = || type_error("Atomics requires an integer TypedArray");
    let id = value
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::TypedArray)
        .ok_or_else(not_view)?;
    let header = vm.heap.header(id);
    let view = *vm
        .heap
        .typed_arrays
        .get_raw(header.payload as u32)
        .ok_or_else(not_view)?;
    let kind = TypedArrayKind::from_code(view.kind).ok_or_else(not_view)?;
    if wait && !matches!(kind, TypedArrayKind::Int32 | TypedArrayKind::BigInt64) {
        return Err(type_error(
            "Atomics wait requires Int32Array or BigInt64Array",
        ));
    }
    if !wait && !view::atomic_integer_kind(kind) {
        return Err(not_view());
    }
    let buffer = view.buffer.ok_or_else(not_view)?;
    if vm.heap.kind_of(buffer) != ObjectKind::ArrayBuffer {
        return Err(type_error("Atomics requires an ArrayBuffer-backed view"));
    }
    view::sync_external_buffer(vm, host, buffer);
    let view = *vm
        .heap
        .typed_arrays
        .get_raw(header.payload as u32)
        .ok_or_else(not_view)?;
    let buffer_header = vm.heap.header(buffer);
    let data = vm
        .heap
        .array_buffers
        .get_raw(buffer_header.payload as u32)
        .ok_or_else(not_view)?;
    if data.detached {
        return Err(type_error("cannot use Atomics on a detached buffer"));
    }
    let size = kind.elem_size() as usize;
    let span = (view.length as usize)
        .checked_mul(size)
        .ok_or_else(not_view)?;
    let start = view.byte_offset as usize;
    let end = start.checked_add(span).ok_or_else(not_view)?;
    if end > view::buffer_byte_len(vm, buffer) {
        return Err(type_error(OOB));
    }
    if write && buffer_header.flags & AB_IMMUTABLE_FLAG != 0 {
        return Err(type_error("immutable ArrayBuffer"));
    }
    Ok(Target {
        kind,
        buffer,
        offset: start,
        length: view.length,
        shared: buffer_header.flags & AB_SHARED_FLAG != 0,
    })
}

fn require_shared(target: &Target) -> R<()> {
    if target.shared {
        return Ok(());
    }
    Err(type_error("Atomics wait requires a SharedArrayBuffer"))
}

fn access_index(vm: &mut Vm, host: Host<'_>, target: &Target, value: Value) -> R<usize> {
    let number = if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, host, value)?
    };
    let trunc = if number.is_nan() { 0.0 } else { number.trunc() };
    if !trunc.is_finite() || !(0.0..=MAX_SAFE_INTEGER).contains(&trunc) {
        return Err(range_error("Atomics index is out of range"));
    }
    if trunc >= f64::from(target.length) {
        return Err(range_error("Atomics index is out of range"));
    }
    Ok(trunc as usize)
}

fn mask_for(kind: TypedArrayKind) -> u64 {
    let size = kind.elem_size();
    if size == 8 {
        u64::MAX
    } else {
        (1u64 << (size * 8)) - 1
    }
}

fn read_raw(vm: &mut Vm, host: Host<'_>, target: &Target, index: usize) -> R<u64> {
    let size = target.kind.elem_size() as usize;
    let start = target.offset + index * size;
    if let Some(result) = view::external_atomic_read(vm, host, target.buffer, start, size) {
        return result;
    }
    let header = vm.heap.header(target.buffer);
    let data = vm
        .heap
        .array_buffers
        .get_raw(header.payload as u32)
        .ok_or_else(|| type_error("invalid ArrayBuffer"))?;
    if data.detached {
        return Err(type_error("cannot use Atomics on a detached buffer"));
    }
    let bytes = data
        .bytes
        .get(start..start + size)
        .ok_or_else(|| type_error(OOB))?;
    Ok(read_le(bytes))
}

fn write_raw(vm: &mut Vm, host: Host<'_>, target: &Target, index: usize, raw: u64) -> R<()> {
    let size = target.kind.elem_size() as usize;
    let start = target.offset + index * size;
    if let Some(result) = view::external_atomic_write(vm, host, target.buffer, start, size, raw) {
        return result;
    }
    let header = vm.heap.header(target.buffer);
    let mut data = vm
        .heap
        .array_buffers
        .get_raw_mut(header.payload as u32)
        .ok_or_else(|| type_error("invalid ArrayBuffer"))?;
    if data.detached {
        return Err(type_error("cannot use Atomics on a detached buffer"));
    }
    let bytes = data
        .bytes
        .get_mut(start..start + size)
        .ok_or_else(|| type_error(OOB))?;
    write_le(bytes, raw);
    Ok(())
}

fn element_value(vm: &mut Vm, kind: TypedArrayKind, raw: u64) -> R<Value> {
    let big = match element_from_bits(kind, raw) {
        TypedElement::Number(number) => return Ok(Value::from_number(number)),
        TypedElement::BigInt(value) => BigInt::from(value),
        TypedElement::BigUint(value) => BigInt::from(value),
    };
    let id = vm.heap.alloc_bigint(big);
    Ok(Value::from_bigint(id))
}

fn low_bits(big: &BigInt) -> u64 {
    bigint_ops::as_uint_n(64, big)
        .map(|masked| masked.to_u64_digits().1.first().copied().unwrap_or(0))
        .unwrap_or(0)
}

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
    let parsed = bigint_ops::from_str_ecma(&text)
        .ok_or_else(|| err(ErrorKind::SyntaxError, "invalid BigInt string"))?;
    let id = vm.heap.alloc_bigint(parsed);
    Ok(Value::from_bigint(id))
}

fn bigint_bits(vm: &Vm, value: Value) -> R<u64> {
    let id = value
        .as_bigint()
        .ok_or_else(|| type_error("invalid BigInt value"))?;
    let big = vm
        .heap
        .bigint(id)
        .ok_or_else(|| type_error("invalid BigInt value"))?;
    Ok(low_bits(big))
}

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

fn atomics_load(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = validate_target(vm, host, arg(args, 0), false, false)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let raw = read_raw(vm, host, &target, index)?;
    element_value(vm, target.kind, raw)
}

fn atomics_store(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = validate_target(vm, host, arg(args, 0), false, true)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let value = arg(args, 2);
    if target.kind.is_bigint() {
        let converted = to_bigint_primitive(vm, host, value)?;
        let raw = bigint_bits(vm, converted)?;
        write_raw(vm, host, &target, index, raw)?;
        return Ok(converted);
    }
    let number = to_num(vm, host, value)?;
    let integer = number_ops::to_integer_or_infinity(number);
    write_raw(vm, host, &target, index, number_bits(target.kind, integer)?)?;
    Ok(Value::from_number(integer))
}

fn atomic_modify(vm: &mut Vm, host: Host<'_>, args: &[Value], op: ModifyOp) -> R<Value> {
    let target = validate_target(vm, host, arg(args, 0), false, true)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let mask = mask_for(target.kind);
    let operand = value_bits(vm, host, target.kind, arg(args, 2))?;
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

fn atomics_compare_exchange(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = validate_target(vm, host, arg(args, 0), false, true)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let expected = value_bits(vm, host, target.kind, arg(args, 2))?;
    let replacement = value_bits(vm, host, target.kind, arg(args, 3))?;
    let old = read_raw(vm, host, &target, index)?;
    if old == expected {
        write_raw(vm, host, &target, index, replacement)?;
    }
    element_value(vm, target.kind, old)
}

fn atomics_is_lock_free(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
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

fn prepare_wait(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<WaitParams> {
    let target = validate_target(vm, host, arg(args, 0), true, false)?;
    require_shared(&target)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let expected = value_bits(vm, host, target.kind, arg(args, 2))?;
    let timeout_number = to_num(vm, host, arg(args, 3))?;
    let timeout = if timeout_number.is_nan() {
        f64::INFINITY
    } else {
        timeout_number.max(0.0)
    };
    let old = read_raw(vm, host, &target, index)?;
    Ok(WaitParams {
        target,
        index,
        equal: old == expected,
        timeout,
    })
}

fn call_wait_helper(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    method: &str,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        for &value in args {
            vm.root_temp(value);
        }
        let helper_atom = vm.atoms.intern(WAIT_HELPER_GLOBAL);
        if vm.global_binding(helper_atom).is_none() {
            let captured_atom = vm.atoms.intern(WAIT_HELPER_CAPTURED);
            let microtask = vm
                .global_binding(captured_atom)
                .map_or(Value::UNDEFINED, |binding| binding.value);
            vm.root_temp(microtask);
            let factory = super::install::evaluate_late_builtin(vm, host, WAIT_HELPER_PRELUDE)?;
            vm.root_temp(factory);
            let helper = vm.call_value(factory, Value::UNDEFINED, &[microtask], host)?;
            vm.root_temp(helper);
            vm.declare_global(helper_atom, helper, true);
        }
        let helper = vm
            .global_binding(helper_atom)
            .map_or(Value::UNDEFINED, |binding| binding.value);
        let method_atom = vm.atoms.intern(method);
        let function = get_property(vm, host, helper, method_atom)?;
        if !is_callable(vm, function) {
            return Err(err(
                ErrorKind::InternalError,
                "Atomics wait helper is missing",
            ));
        }
        vm.root_temp(helper);
        vm.root_temp(function);
        vm.call_value(function, helper, args, host)
    })
}

fn atomics_wait(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let wait = prepare_wait(vm, host, args)?;
    let outcome = if wait.equal { "timed-out" } else { "not-equal" };
    vm.can_block
        .then(|| sval(vm, outcome))
        .ok_or_else(|| type_error("Atomics.wait cannot be called in this context"))
}

fn wait_async_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    is_async: bool,
    value: Value,
) -> R<Value> {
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

fn atomics_wait_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let wait = prepare_wait(vm, host, args)?;
    if !wait.equal {
        let value = sval(vm, "not-equal");
        return wait_async_result(vm, host, false, value);
    }
    if wait.timeout == 0.0 {
        let value = sval(vm, "timed-out");
        return wait_async_result(vm, host, false, value);
    }
    let buffer = Value::from_object(wait.target.buffer);
    let index = Value::from_number(wait.index as f64);
    let timeout = Value::from_number(wait.timeout);
    let promise = call_wait_helper(vm, host, "create", &[buffer, index, timeout])?;
    wait_async_result(vm, host, true, promise)
}

fn notify_count(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    if value.is_undefined() {
        return Ok(f64::INFINITY);
    }
    let number = to_num(vm, host, value)?;
    Ok(number_ops::to_integer_or_infinity(number).max(0.0))
}

fn atomics_notify(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = validate_target(vm, host, arg(args, 0), true, false)?;
    let index = access_index(vm, host, &target, arg(args, 1))?;
    let count = notify_count(vm, host, arg(args, 2))?;
    if !target.shared {
        return Ok(Value::from_i32(0));
    }
    let buffer = Value::from_object(target.buffer);
    let index = Value::from_number(index as f64);
    let count = Value::from_number(count);
    call_wait_helper(vm, host, "notify", &[buffer, index, count])
}

fn atomics_pause(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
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

fn set_function_metadata(
    vm: &mut Vm,
    host: &mut BuiltinHost,
    func: Value,
    name: &str,
    length: u32,
) {
    super::set_prop(vm, host, func, "length", Value::from_i32(length as i32));
    let name_value = sval(vm, name);
    vm.root_temp(name_value);
    super::set_prop(vm, host, func, "name", name_value);
}

fn add_method(
    vm: &mut Vm,
    host: &mut BuiltinHost,
    target: Value,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    super::set_prop(vm, host, target, name, native);
    set_function_metadata(vm, host, native, name, length);
}

/// Installs the global `Atomics` object and its static methods.
pub(crate) fn install_atomics_builtins(vm: &mut Vm) {
    let mut host = BuiltinHost;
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
        let methods: [(&str, NativeFnPtr, u32); 14] = [
            ("add", atomics_add, 3),
            ("and", atomics_and, 3),
            ("compareExchange", atomics_compare_exchange, 4),
            ("exchange", atomics_exchange, 3),
            ("isLockFree", atomics_is_lock_free, 1),
            ("load", atomics_load, 2),
            ("notify", atomics_notify, 3),
            ("or", atomics_or, 3),
            ("pause", atomics_pause, 0),
            ("store", atomics_store, 3),
            ("sub", atomics_sub, 3),
            ("wait", atomics_wait, 4),
            ("waitAsync", atomics_wait_async, 4),
            ("xor", atomics_xor, 3),
        ];
        for (name, func, length) in methods {
            add_method(vm, &mut host, value, name, func, length);
        }
        let microtask_atom = vm.atoms.intern("queueMicrotask");
        let microtask = vm
            .global_binding(microtask_atom)
            .map_or(Value::UNDEFINED, |binding| binding.value);
        vm.root_temp(microtask);
        let captured_atom = vm.atoms.intern(WAIT_HELPER_CAPTURED);
        vm.declare_hidden(captured_atom, microtask);
        Ok(())
    });
}

#[cfg(test)]
#[path = "atomics_tests.rs"]
mod tests;
