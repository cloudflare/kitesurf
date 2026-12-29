// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript conversions, arithmetic slow paths, equality, and ordering.

use crate::atom::Atom;
use crate::builtins::object::is_callable;
use crate::compiler::bytecode::Opcode;
use crate::builtins::symbol::SYMBOL_TO_PRIMITIVE;
use crate::builtins::{bigint_ops, number_ops};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, Heap, ObjectKind};
use crate::host::HostHooks;

use super::{OpResult, Vm, exception, property};

use crate::bigint::BigInt;

type Host<'a> = &'a mut dyn HostHooks<Vm>;
type Res<T> = Result<T, JsError>;
type Cmp = Res<Option<bool>>;
type OpRes<T> = Result<T, OpResult>;
type Hint = PrimitiveHint;
type Op = OpResult;

/// Returns the boolean coercion of `value`.
#[inline]
pub(crate) fn to_boolean(vm: &Vm, value: Value) -> bool {
    if value.is_bool() {
        return value.to_bits() == Value::TRUE.to_bits();
    }
        return true;
    }
    if value.is_nullish() {
        return false;
    }
    if value.is_i32() {
        return value.as_i32_unchecked() != 0;
    }
    if value.is_f64() {
        let number = value.as_f64_unchecked();
        return number != 0.0 && !number.is_nan();
    }
    if let Some(id) = value.as_string() {
        return !vm.heap.strings.is_empty(id);
    }
    if let Some(id) = value.as_bigint() {
        return bigint_is_truthy(vm, id);
    }
}

#[cold]
#[inline(never)]
fn bigint_is_truthy(vm: &Vm, id: crate::value::BigIntId) -> bool {
    vm.heap
        .bigint(id)
        .is_some_and(|big| big != &crate::bigint::BigInt::from(0))
}

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrimitiveHint {
    Default,
    Number,
    String,
}

impl PrimitiveHint {
    fn text(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Number => "number",
            Self::String => "string",
        }
    }
}

/// Applies ECMAScript ToPrimitive to `value` with the given preferred type.
fn to_primitive(vm: &mut Vm, host: Host<'_>, value: Value, hint: Hint) -> Res<Value> {
    if !value.is_object() {
        return Ok(value);
    }
    let base = vm.enter_roots();
    vm.root_temp(value);
    let result = to_primitive_object(vm, host, value, hint);
    vm.exit_roots(base);
    result
}

fn to_primitive_object(vm: &mut Vm, host: Host<'_>, value: Value, hint: Hint) -> Res<Value> {
    let exotic_key = Atom::from_symbol(SYMBOL_TO_PRIMITIVE);
    let exotic = property::get_property(vm, host, value, exotic_key)?;
    if !exotic.is_nullish() {
        if !is_callable(vm, exotic) {
            return Err(type_error(&format!(
                "{} is not a function",
                crate::builtins::describe::call_site_text(vm, exotic)
            )));
        }
        let hint_value = crate::builtins::sval(vm, hint.text());
        let result = vm.call_value(exotic, value, &[hint_value], host)?;
        if !result.is_object() {
            return Ok(result);
        }
        return Err(type_error("Cannot convert object to primitive value"));
    }
    let order = if hint == PrimitiveHint::String {
    } else {
    };
        let method = property::get_property(vm, host, value, atom)?;
        if is_callable(vm, method) {
            let result = vm.call_value(method, value, &[], host)?;
            if !result.is_object() {
                return Ok(result);
            }
        }
    }
    Err(type_error("Cannot convert object to primitive value"))
}

#[cold]
#[inline(never)]
fn convert_operands(
/// Converts `value` to an IEEE 754 number.
pub(crate) fn to_number(vm: &mut Vm, host: Host<'_>, value: Value) -> Res<f64> {
    if value.is_object() {
    }
    if value.is_f64() {
        return Ok(value.as_f64_unchecked());
    }
    if value.is_i32() {
        return Ok(f64::from(value.as_i32_unchecked()));
    }
    if value.is_bool() {
        return Ok(if value.to_bits() == Value::TRUE.to_bits() {
            1.0
        } else {
            0.0
        });
    }
    if value.is_null() {
        return Ok(0.0);
    }
    if value.is_undefined() {
        return Ok(f64::NAN);
    }
    if let Some(id) = value.as_string() {
        return strings.try_with_text(id, number_ops::string_to_number);
    }
    if value.is_symbol() {
        return Err(type_error("Cannot convert a Symbol value to a number"));
    }
    if value.is_bigint() {
        return Err(type_error("Cannot convert a BigInt value to a number"));
    }
    Err(type_error("cannot convert an object value to a number"))
}

fn bigint_value(heap: &Heap, value: Value) -> Option<&BigInt> {
    value.as_bigint().and_then(|id| heap.bigint(id))
}

fn bigint_pair(heap: &Heap, left: Value, right: Value) -> Option<(&BigInt, &BigInt)> {
    Some((bigint_value(heap, left)?, bigint_value(heap, right)?))
}

fn store_bigint(vm: &mut Vm, big: BigInt) -> Value {
    let id = vm.heap.alloc_bigint(big);
    Value::from_bigint(id)
}

fn bigint_result(vm: &mut Vm, pc: u32, result: Result<BigInt, JsError>) -> OpResult {
    match result {
        Ok(value) => OpResult::Value(store_bigint(vm, value)),
        Err(error) => exception::raise_error(vm, pc, error),
    }
}

/// Converts `value` to a signed 32-bit integer per ECMAScript ToInt32.
pub(crate) fn to_int32_with_host(vm: &mut Vm, host: Host<'_>, value: Value) -> Res<i32> {
    if let Some(int) = value.as_i32() {
        return Ok(int);
    }
    to_number(vm, host, value).map(crate::builtins::number_ops::to_int32)
}

/// Converts `value` to a string value, interning the result.
pub(crate) fn to_string_value_with_host(vm: &mut Vm, host: Host<'_>, value: Value) -> Res<Value> {
    }
    if value.is_object() {
        let id = crate::builtins::to_str(vm, host, value)?;
        return Ok(Value::from_string(id));
    }
    if value.is_symbol() {
        return Err(type_error("Cannot convert a Symbol value to a string"));
    }
    if value.is_bigint() {
        let id = value
            .as_bigint()
            .and_then(|bigint| vm.heap.bigint(bigint))
            .map(|big| big.to_string());
        let Some(text) = id else {
            return Err(type_error("invalid BigInt value"));
        };
        let id = vm.heap.strings.intern_latin1(text.as_bytes());
        return Ok(Value::from_string(id));
    }
    Err(type_error("cannot convert an object value to a string"))
}

}

pub(crate) fn value_to_atom(vm: &mut Vm, host: Host<'_>, key: Value) -> Res<Atom> {
    if let Some(symbol) = key.as_symbol() {
        return Ok(Atom::from_symbol(symbol));
    }
        return Err(type_error("property key is not a string or symbol"));
    };
fn strict_eq(vm: &Vm, left: Value, right: Value) -> bool {
    if left.to_bits() == right.to_bits() {
        if left.is_f64() {
            return !left.as_f64_unchecked().is_nan();
        }
        return true;
    }
    if left.is_number() && right.is_number() {
        let a = left.as_f64().unwrap_or(f64::NAN);
        let b = right.as_f64().unwrap_or(f64::NAN);
        return a == b;
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
    }
    if left.is_bigint() && right.is_bigint() {
        return bigint_value(&vm.heap, left) == bigint_value(&vm.heap, right);
    }
    false
}

/// Work charged for comparing long strings; short comparisons stay free for catch blocks.
#[inline]
pub(crate) fn string_compare_work(left: u32, right: u32) -> u64 {
    let min = left.min(right);
    if min <= 256 { 0 } else { u64::from(min) }
}

/// Charges fuel before comparing two string texts, then returns whether they are equal.
pub(crate) fn string_eq_checked(
    vm: &mut Vm,
    left: StringId,
    right: StringId,
) -> Result<bool, JsError> {
    }
    }
    Ok(vm.heap.strings.same_text(left, right))
}

/// Strict equality that charges fuel when it compares string text. Infallible callers use
/// strict_eq_value, which runs no allocation and charges nothing.
pub(crate) fn strict_eq_checked(vm: &mut Vm, left: Value, right: Value) -> Result<bool, JsError> {
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return string_eq_checked(vm, a, b);
    }
    Ok(strict_eq(vm, left, right))
}

    let (big, other) = if left.is_bigint() {
    } else {
    };
    let invalid = || type_error("invalid BigInt operand");
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let parsed = bigint_ops::from_str_ecma_checked(vm, &text)?;
        let big = bigint_value(&vm.heap, big).ok_or_else(invalid)?;
        parsed.map(|parsed| big.cmp(&parsed))
    } else if let Some(other) = bigint_value(&vm.heap, other) {
        Some(bigint_value(&vm.heap, big).ok_or_else(invalid)?.cmp(other))
        let number = to_number(vm, host, other)?;
        bigint_ops::cmp_f64(bigint_value(&vm.heap, big).ok_or_else(invalid)?, number)
    }
}

/// Loose equality (`==`).
    if left.to_bits() == right.to_bits() {
    }
    }
        if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
            return string_eq_checked(vm, a, b);
        }
    }
        };
    }
    if let Some(flag) = left.as_bool() {
        let number = Value::from_number(if flag { 1.0 } else { 0.0 });
        return loose_eq(vm, host, number, right);
    }
    if let Some(flag) = right.as_bool() {
        let number = Value::from_number(if flag { 1.0 } else { 0.0 });
        return loose_eq(vm, host, left, number);
    }
    if left.is_symbol() || right.is_symbol() {
    }
    if left.is_bigint() || right.is_bigint() {
    }
    let (number, id) = if let Some(number) = left.as_f64() {
        let Some(id) = right.as_string() else {
        };
        (number, id)
    } else {
        let Some(number) = right.as_f64() else {
        };
        let Some(id) = left.as_string() else {
        };
        (number, id)
    };
}

/// Compares two values for `left < right`; returns `None` for unordered NaN.
pub(crate) fn less_than(vm: &mut Vm, host: Host<'_>, left: Value, right: Value) -> Cmp {
    compare_order(vm, host, left, right, false)
}

fn compare_order(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, inclusive: bool) -> Cmp {
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        let order = if a == b {
            Ordering::Equal
        } else {
            let len = vm.heap.strings.len(a);
            let rlen = vm.heap.strings.len(b);
            vm.charge_work(string_compare_work(len, rlen))?;
            vm.heap.strings.compare(a, b)
        };
        return Ok(Some(if inclusive {
            order.is_le()
        } else {
            order.is_lt()
        }));
    }
    if left.is_symbol() || right.is_symbol() {
        return Err(type_error("cannot compare a Symbol value"));
    }
    if left.is_bigint() || right.is_bigint() {
    }
    let a = to_number(vm, host, left)?;
    let b = to_number(vm, host, right)?;
    if a.is_nan() || b.is_nan() {
        return Ok(None);
    }
    Ok(Some(if inclusive { a <= b } else { a < b }))
}

/// Compares two values for `left <= right`; returns `None` for unordered NaN.
pub(crate) fn less_equal(vm: &mut Vm, host: Host<'_>, left: Value, right: Value) -> Cmp {
    compare_order(vm, host, left, right, true)
}

fn primitive_arg(vm: &mut Vm, host: Host<'_>, value: Value, hint: Hint, pc: u32) -> OpRes<Value> {
    to_primitive(vm, host, value, hint).map_err(|e| exception::raise_error(vm, pc, e))
}

fn primitive_pair(
    vm: &mut Vm,
    host: Host<'_>,
    left: Value,
    right: Value,
    hint: Hint,
    pc: u32,
) -> OpRes<(Value, Value)> {
    super::call::store_pc(vm, pc + 1);
}

fn number_arg(vm: &mut Vm, host: Host<'_>, value: Value, pc: u32) -> OpRes<f64> {
    to_number(vm, host, value).map_err(|e| exception::raise_error(vm, pc, e))
}

fn number_pair(
    vm: &mut Vm,
    host: Host<'_>,
    left: Value,
    right: Value,
    pc: u32,
) -> OpRes<(f64, f64)> {
    Ok((
        number_arg(vm, host, left, pc)?,
        number_arg(vm, host, right, pc)?,
    ))
}

fn int32_arg(vm: &mut Vm, host: Host<'_>, value: Value, pc: u32) -> OpRes<i32> {
    to_int32_with_host(vm, host, value).map_err(|e| exception::raise_error(vm, pc, e))
}

fn string_arg(vm: &mut Vm, host: Host<'_>, value: Value, pc: u32) -> OpRes<StringId> {
    let text = to_string_value_with_host(vm, host, value)
        .map_err(|e| exception::raise_error(vm, pc, e))?;
    text.as_string()
        .ok_or_else(|| exception::raise_error(vm, pc, type_error("invalid string operand")))
}

fn bigint_mix_error(vm: &mut Vm, pc: u32) -> OpResult {
    exception::raise_error(
        vm,
        pc,
        type_error("Cannot mix BigInt and other types, use explicit conversions"),
    )
}

/// Computes `left + right` for non-fast-path operands.
pub(crate) fn add_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    let (left, right) = match primitive_pair(vm, host, left, right, PrimitiveHint::Default, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    if left.is_string() || right.is_string() {
        let a = match string_arg(vm, host, left, pc) {
            Ok(id) => id,
            Err(result) => return result,
        };
        let b = match string_arg(vm, host, right, pc) {
            Ok(id) => id,
            Err(result) => return result,
        };
    }
    if left.is_bigint() || right.is_bigint() {
    }
    let (a, b) = match number_pair(vm, host, left, right, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    OpResult::Value(Value::from_number(a + b))
}

#[derive(Clone, Copy)]
enum NumBinOp {
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
}

fn binary_numeric_slow(
    vm: &mut Vm,
    host: Host<'_>,
    left: Value,
    right: Value,
    pc: u32,
    op: NumBinOp,
) -> Op {
    let (left, right) = match primitive_pair(vm, host, left, right, PrimitiveHint::Number, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    if left.is_bigint() || right.is_bigint() {
        let Some((a, b)) = bigint_pair(&vm.heap, left, right) else {
            return bigint_mix_error(vm, pc);
        };
        let result = match op {
            NumBinOp::Sub => bigint_ops::sub(a, b),
            NumBinOp::Mul => bigint_ops::mul(a, b),
            NumBinOp::Div => bigint_ops::div(&mut vm.bigint_scratch, a, b),
            NumBinOp::Mod => bigint_ops::rem(&mut vm.bigint_scratch, a, b),
            NumBinOp::Pow => bigint_ops::pow(a, b),
        };
        return bigint_result(vm, pc, result);
    }
    let (a, b) = match number_pair(vm, host, left, right, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    let value = match op {
        NumBinOp::Sub => a - b,
        NumBinOp::Mul => a * b,
        NumBinOp::Div => a / b,
        NumBinOp::Mod => a % b,
        NumBinOp::Pow => crate::builtins::math_ops::pow(a, b),
    };
    OpResult::Value(Value::from_number(value))
}

pub(crate) fn sub_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    binary_numeric_slow(vm, host, left, right, pc, NumBinOp::Sub)
}

pub(crate) fn mul_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    binary_numeric_slow(vm, host, left, right, pc, NumBinOp::Mul)
}

pub(crate) fn div_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    binary_numeric_slow(vm, host, left, right, pc, NumBinOp::Div)
}

pub(crate) fn mod_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    binary_numeric_slow(vm, host, left, right, pc, NumBinOp::Mod)
}

/// Applies a binary bitwise opcode after ToNumeric coercion.
pub(crate) fn bitwise_slow(
    vm: &mut Vm,
    host: Host<'_>,
    op: Opcode,
    left: Value,
    right: Value,
    pc: u32,
) -> Op {
    let (left, right) = match primitive_pair(vm, host, left, right, PrimitiveHint::Number, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    if left.is_bigint() || right.is_bigint() {
        let Some((a, b)) = bigint_pair(&vm.heap, left, right) else {
            return bigint_mix_error(vm, pc);
        };
        let result = match op {
            Opcode::BitAnd => bigint_ops::checked_and(a, b),
            Opcode::BitOr => bigint_ops::checked_or(a, b),
            Opcode::BitXor => bigint_ops::checked_xor(a, b),
            Opcode::Shl => bigint_ops::shl(a, b),
            Opcode::Shr => bigint_ops::shr(a, b),
            _ => Err(type_error("unsigned shift is not supported for BigInt")),
        };
        return bigint_result(vm, pc, result);
    }
    let a = match int32_arg(vm, host, left, pc) {
        Ok(value) => value,
        Err(result) => return result,
    };
    let b = match int32_arg(vm, host, right, pc) {
        Ok(value) => value,
        Err(result) => return result,
    };
    let result = match op {
        Opcode::BitAnd => a & b,
        Opcode::BitOr => a | b,
        Opcode::BitXor => a ^ b,
        Opcode::Shl => a.wrapping_shl(b as u32 & 31),
        Opcode::Shr => a.wrapping_shr(b as u32 & 31),
        Opcode::Ushr => {
            return OpResult::Value(Value::from_u32((a as u32) >> (b as u32 & 31)));
        }
        _ => 0,
    };
    OpResult::Value(Value::from_i32(result))
}

pub(crate) fn neg_slow(vm: &mut Vm, host: Host<'_>, value: Value, pc: u32) -> Op {
    let value = match primitive_arg(vm, host, value, PrimitiveHint::Number, pc) {
        Ok(value) => value,
        Err(result) => return result,
    };
    if let Some(bigint) = value.as_bigint() {
        let negated = vm.heap.bigint(bigint).map(|big| -big);
        let Some(big) = negated else {
            return exception::raise_error(vm, pc, type_error("invalid BigInt operand"));
        };
        return OpResult::Value(store_bigint(vm, big));
    }
    let number = match number_arg(vm, host, value, pc) {
        Ok(number) => number,
        Err(result) => return result,
    };
    OpResult::Value(Value::from_number(-number))
}

pub(crate) fn pow_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    binary_numeric_slow(vm, host, left, right, pc, NumBinOp::Pow)
}

pub(crate) fn lt_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    match less_than(vm, host, left, right) {
        Ok(Some(result)) => OpResult::Value(if result { Value::TRUE } else { Value::FALSE }),
        Ok(None) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, pc, error),
    }
}

pub(crate) fn le_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    match less_equal(vm, host, left, right) {
        Ok(Some(result)) => OpResult::Value(if result { Value::TRUE } else { Value::FALSE }),
        Ok(None) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, pc, error),
    }
}

pub(crate) fn gt_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
        Err(error) => exception::raise_error(vm, pc, error),
    }
}

pub(crate) fn ge_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
        Err(error) => exception::raise_error(vm, pc, error),
    }
}

/// Infallible strict equality for callers without mutable fuel; VM comparisons charge instead.
pub(crate) fn strict_eq_value(vm: &Vm, left: Value, right: Value) -> bool {
    strict_eq(vm, left, right)
}

pub(crate) fn instance_of(
    vm: &mut Vm,
    host: Host<'_>,
    left: Value,
    right: Value,
) -> Result<bool, JsError> {
    let base = vm.enter_roots();
    vm.root_temp(left);
    vm.root_temp(right);
    let outcome = instance_of_rooted(vm, host, left, right);
    vm.exit_roots(base);
    outcome
}

fn instance_of_rooted(
    vm: &mut Vm,
    host: Host<'_>,
    left: Value,
    right: Value,
) -> Result<bool, JsError> {
    let Some(ctor) = right.as_object() else {
        return Err(type_error(
            "Right-hand side of 'instanceof' is not an object",
        ));
    };
    let header = vm.heap.header(ctor);
    if header.kind != ObjectKind::Host {
        let value = crate::builtins::function::instance_of_operator(vm, host, left, right)?;
        return Ok(value.as_bool().unwrap_or(false));
    }
    let callable = header.flags & FLAG_CALLABLE != 0;
    if !callable {
        return Err(type_error(
            "Right-hand side of 'instanceof' is not callable",
        ));
    }
    if let Some(result) = host.host_instanceof(vm, left, header.host_handle()) {
        return result;
    }
    let proto_atom = vm.atoms.intern("prototype");
    let proto_value = property::get_property(vm, host, right, proto_atom)?;
    vm.root_temp(proto_value);
    let Some(proto_id) = proto_value.as_object() else {
        return Err(type_error("instanceof prototype is not an object"));
    };
    let mut current = match left.as_object() {
        Some(id) => prototype_of(vm, host, id)?,
        None => None,
    };
    let mut steps = 0u32;
    while let Some(id) = current {
        if id == proto_id {
            return Ok(true);
        }
        if steps >= 256 {
            break;
        }
        steps += 1;
        current = prototype_of(vm, host, id)?;
    }
    Ok(false)
}

fn prototype_of(vm: &mut Vm, host: Host<'_>, id: ObjectId) -> Result<Option<ObjectId>, JsError> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        host.host_get_proto(vm, header.host_handle())
    } else {
        Ok(header.proto)
    }
}

pub(crate) fn typeof_value(vm: &mut Vm, value: Value) -> Value {
}

pub(crate) fn type_of(value: Value) -> &'static str {
    if value.is_undefined() {
    }
    if value.is_bool() {
    }
    if value.is_number() {
    }
    if value.is_string() {
    }
    if value.is_symbol() {
    }
    if value.is_bigint() {
    }
}

#[cfg(test)]
#[path = "ops_operator_tests.rs"]
mod operator_tests;

#[cfg(test)]
#[rustfmt::skip]
#[path = "ops_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ops_shift_tests.rs"]
mod shift_tests;
