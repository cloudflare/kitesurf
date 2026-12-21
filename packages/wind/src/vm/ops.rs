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
use crate::heap::{FLAG_CALLABLE, ObjectKind, ObjHeader, RegExpData, SlabClass};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, StringId, Value};

use super::{OpResult, Vm, exception, property};

use num_bigint::BigInt;
use std::cmp::Ordering;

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
    if value.is_object() {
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
        return vm
            .heap
            .bigint(id)
            .is_some_and(|big| big != &num_bigint::BigInt::from(0));
    }
    true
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
            return Err(type_error("toPrimitive is not a function"));
        }
        let hint_value = crate::builtins::sval(vm, hint.text());
        let result = vm.call_value(exotic, value, &[hint_value], host)?;
        if !result.is_object() {
            return Ok(result);
        }
        return Err(type_error("Cannot convert object to primitive value"));
    }
    let order = if hint == PrimitiveHint::String {
        ["toString", "valueOf"]
    } else {
        ["valueOf", "toString"]
    };
    for name in order {
        let atom = vm.atoms.intern(name);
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

/// Converts `value` to an IEEE 754 number.
pub(crate) fn to_number(vm: &mut Vm, host: Host<'_>, value: Value) -> Res<f64> {
    if value.is_object() {
        return crate::builtins::to_num_with_host(vm, host, value);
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
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(number_ops::string_to_number(&text));
    }
    if value.is_symbol() {
        return Err(type_error("cannot convert a Symbol value to a number"));
    }
    if value.is_bigint() {
        return Err(type_error("cannot convert a BigInt value to a number"));
    }
    Err(type_error("cannot convert an object value to a number"))
}

fn bigint_value(vm: &Vm, value: Value) -> Option<BigInt> {
    value.as_bigint().and_then(|id| vm.heap.bigint(id).cloned())
}

fn bigint_pair(vm: &Vm, left: Value, right: Value) -> Option<(BigInt, BigInt)> {
    Some((bigint_value(vm, left)?, bigint_value(vm, right)?))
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
    if value.is_string() {
        return Ok(value);
    }
    if value.is_object() {
        let id = crate::builtins::to_str_with_host(vm, host, value)?;
        return Ok(Value::from_string(id));
    }
    if value.is_undefined() {
        return Ok(Value::from_string(
            vm.heap.strings.intern_latin1(b"undefined"),
        ));
    }
    if value.is_null() {
        return Ok(Value::from_string(vm.heap.strings.intern_latin1(b"null")));
    }
    if value.is_bool() {
        let text: &[u8] = if value.to_bits() == Value::TRUE.to_bits() {
            b"true"
        } else {
            b"false"
        };
        return Ok(Value::from_string(vm.heap.strings.intern_latin1(text)));
    }
    if let Some(int) = value.as_i32() {
        let text = int.to_string();
        let id = vm.heap.strings.intern_latin1(text.as_bytes());
        return Ok(Value::from_string(id));
    }
    if value.is_f64() {
        let text = number_ops::number_to_string(value.as_f64_unchecked(), 10);
        let id = vm.heap.strings.intern_latin1(text.as_bytes());
        return Ok(Value::from_string(id));
    }
    if value.is_symbol() {
        return Err(type_error("cannot convert a Symbol value to a string"));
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

pub(crate) fn to_property_key(vm: &mut Vm, host: Host<'_>, key: Value) -> Res<Value> {
    if key.is_string() || key.is_symbol() {
        return Ok(key);
    }
    let key = to_primitive(vm, host, key, Hint::String)?;
    if key.is_symbol() {
        return Ok(key);
    }
    to_string_value_with_host(vm, host, key)
}

pub(crate) fn value_to_atom(vm: &mut Vm, host: Host<'_>, key: Value) -> Res<Atom> {
    let key = to_property_key(vm, host, key)?;
    if let Some(symbol) = key.as_symbol() {
        return Ok(Atom::from_symbol(symbol));
    }
    let Some(id) = key.as_string() else {
        return Err(type_error("property key is not a string or symbol"));
    };
    Ok(vm.atoms.intern(&vm.heap.strings.to_rust_string_lossy(id)))
}

fn string_eq(vm: &Vm, left: StringId, right: StringId) -> bool {
    if left == right {
        return true;
    }
    let a = vm.heap.strings.code_units(left);
    let b = vm.heap.strings.code_units(right);
    a == b
}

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
        return string_eq(vm, a, b);
    }
    if left.is_bigint() && right.is_bigint() {
        return bigint_value(vm, left) == bigint_value(vm, right);
    }
    false
}

/// Orders two primitives, one a BigInt, by exact value: f64 rounding merges BigInts past 2^53.
/// `None` is unordered: a NaN, or a string that StringToBigInt rejects.
fn bigint_order(vm: &mut Vm, host: Host<'_>, left: Value, right: Value) -> Res<Option<Ordering>> {
    let (big, other) = if left.is_bigint() {
        (left, right)
    } else {
        (right, left)
    };
    let Some(big) = bigint_value(vm, big) else {
        return Err(type_error("invalid BigInt operand"));
    };
    let order = if let Some(id) = other.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let parsed = bigint_ops::from_str_ecma(&text);
        parsed.map(|parsed| big.cmp(&parsed))
    } else if let Some(other) = bigint_value(vm, other) {
        Some(big.cmp(&other))
    } else {
        bigint_ops::cmp_f64(&big, to_number(vm, host, other)?)
    };
    if left.is_bigint() {
        return Ok(order);
    }
    Ok(order.map(Ordering::reverse))
}

/// Loose equality (`==`).
pub(crate) fn loose_eq(vm: &mut Vm, host: Host<'_>, left: Value, right: Value) -> Res<bool> {
    if left.to_bits() == right.to_bits() {
        return Ok(strict_eq(vm, left, right));
    }
    if left.is_nullish() || right.is_nullish() {
        return Ok(left.is_nullish() && right.is_nullish());
    }
    if type_of(left) == type_of(right) {
        return Ok(strict_eq(vm, left, right));
    }
    if left.is_object() || right.is_object() {
        let (object, other) = if left.is_object() {
            (left, right)
        } else {
            (right, left)
        };
        let base = vm.enter_roots();
        vm.root_temp(other);
        let result = loose_eq_object(vm, host, object, other);
        vm.exit_roots(base);
        return result;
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
        return Ok(false);
    }
    if left.is_bigint() || right.is_bigint() {
        let order = bigint_order(vm, host, left, right)?;
        return Ok(order == Some(Ordering::Equal));
    }
    let (number, id) = if let Some(number) = left.as_f64() {
        let Some(id) = right.as_string() else {
            return Ok(false);
        };
        (number, id)
    } else {
        let Some(number) = right.as_f64() else {
            return Ok(false);
        };
        let Some(id) = left.as_string() else {
            return Ok(false);
        };
        (number, id)
    };
    let text = vm.heap.strings.to_rust_string_lossy(id);
    Ok(number == number_ops::string_to_number(&text))
}

/// The caller roots `other`: user code in ToPrimitive can drop the register that held it.
/// One conversion suffices, since distinct objects and nullish pairs were settled already.
fn loose_eq_object(vm: &mut Vm, host: Host<'_>, object: Value, other: Value) -> Res<bool> {
    let primitive = to_primitive(vm, host, object, PrimitiveHint::Default)?;
    vm.root_temp(primitive);
    loose_eq(vm, host, primitive, other)
}

fn string_compare(vm: &Vm, left: StringId, right: StringId) -> std::cmp::Ordering {
    if left == right {
        return std::cmp::Ordering::Equal;
    }
    let a = vm.heap.strings.code_units(left);
    let b = vm.heap.strings.code_units(right);
    a.cmp(&b)
}

/// Compares two values for `left < right`; returns `None` for unordered NaN.
pub(crate) fn less_than(vm: &mut Vm, host: Host<'_>, left: Value, right: Value) -> Cmp {
    compare_order(vm, host, left, right, false)
}

fn compare_order(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, inclusive: bool) -> Cmp {
    let left = to_primitive(vm, host, left, PrimitiveHint::Number)?;
    let right = vm.with_root(left, |vm| {
        to_primitive(vm, host, right, PrimitiveHint::Number)
    })?;
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        let order = string_compare(vm, a, b);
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
        let Some(order) = bigint_order(vm, host, left, right)? else {
            return Ok(None);
        };
        return Ok(Some(order.is_lt() || (inclusive && order.is_eq())));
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
    let left = primitive_arg(vm, host, left, hint, pc)?;
    // ToNumeric rejects a left Symbol before it converts the right operand; `+` does not.
    if hint == PrimitiveHint::Number && left.is_symbol() {
        number_arg(vm, host, left, pc)?;
    }
    let right = vm.with_root(left, |vm| primitive_arg(vm, host, right, hint, pc))?;
    Ok((left, right))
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
    exception::raise_error(vm, pc, type_error("cannot mix BigInt and other types"))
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
        let id = match vm.heap.strings.try_rope(a, b) {
            Ok(id) => id,
            Err(error) => return exception::raise_error(vm, pc, error),
        };
        return OpResult::Value(Value::from_string(id));
    }
    if left.is_bigint() || right.is_bigint() {
        let Some((a, b)) = bigint_pair(vm, left, right) else {
            return bigint_mix_error(vm, pc);
        };
        return OpResult::Value(store_bigint(vm, a + b));
    }
    let (a, b) = match number_pair(vm, host, left, right, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    OpResult::Value(Value::from_number(a + b))
}

pub(crate) fn sub_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    let (left, right) = match primitive_pair(vm, host, left, right, PrimitiveHint::Number, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    if left.is_bigint() || right.is_bigint() {
        let Some((a, b)) = bigint_pair(vm, left, right) else {
            return bigint_mix_error(vm, pc);
        };
        return OpResult::Value(store_bigint(vm, a - b));
    }
    let (a, b) = match number_pair(vm, host, left, right, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    OpResult::Value(Value::from_number(a - b))
}

pub(crate) fn add_imm_slow(
    vm: &mut Vm,
    host: Host<'_>,
    op: Opcode,
    source: Value,
    imm: i32,
    pc: u32,
) -> Op {
    if matches!(op, Opcode::UpdateNumeric | Opcode::UpdateNumericJmp) {
        return numeric_sub_slow(vm, host, source, Value::from_i32(-imm), pc);
    }
    add_slow(vm, host, source, Value::from_i32(imm), pc)
}

pub(crate) fn numeric_sub_slow(
    vm: &mut Vm,
    host: Host<'_>,
    left: Value,
    right: Value,
    pc: u32,
) -> Op {
    let left = match primitive_arg(vm, host, left, PrimitiveHint::Number, pc) {
        Ok(value) => value,
        Err(result) => return result,
    };
    if let Some(id) = left.as_bigint() {
        let Some(step) = right.as_i32() else {
            return bigint_mix_error(vm, pc);
        };
        if step == 0 {
            return OpResult::Value(left);
        }
        let Some(big) = vm.heap.bigint(id) else {
            return bigint_mix_error(vm, pc);
        };
        let result = big - step;
        return OpResult::Value(store_bigint(vm, result));
    }
    let (a, b) = match number_pair(vm, host, left, right, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    OpResult::Value(Value::from_number(a - b))
}

pub(crate) fn mul_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    let (left, right) = match primitive_pair(vm, host, left, right, PrimitiveHint::Number, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    if left.is_bigint() || right.is_bigint() {
        let Some((a, b)) = bigint_pair(vm, left, right) else {
            return bigint_mix_error(vm, pc);
        };
        return OpResult::Value(store_bigint(vm, a * b));
    }
    let (a, b) = match number_pair(vm, host, left, right, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    OpResult::Value(Value::from_number(a * b))
}

pub(crate) fn div_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    let (left, right) = match primitive_pair(vm, host, left, right, PrimitiveHint::Number, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    if left.is_bigint() || right.is_bigint() {
        let Some((a, b)) = bigint_pair(vm, left, right) else {
            return bigint_mix_error(vm, pc);
        };
        return bigint_result(vm, pc, bigint_ops::div(&a, &b));
    }
    let (a, b) = match number_pair(vm, host, left, right, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    OpResult::Value(Value::from_number(a / b))
}

pub(crate) fn mod_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    let (left, right) = match primitive_pair(vm, host, left, right, PrimitiveHint::Number, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    if left.is_bigint() || right.is_bigint() {
        let Some((a, b)) = bigint_pair(vm, left, right) else {
            return bigint_mix_error(vm, pc);
        };
        return bigint_result(vm, pc, bigint_ops::rem(&a, &b));
    }
    let (a, b) = match number_pair(vm, host, left, right, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    OpResult::Value(Value::from_number(a % b))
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
        let Some((a, b)) = bigint_pair(vm, left, right) else {
            return bigint_mix_error(vm, pc);
        };
        let result = match op {
            Opcode::BitAnd => Ok(bigint_ops::and(&a, &b)),
            Opcode::BitOr => Ok(bigint_ops::or(&a, &b)),
            Opcode::BitXor => Ok(bigint_ops::xor(&a, &b)),
            Opcode::Shl => bigint_ops::shl(&a, &b),
            Opcode::Shr => bigint_ops::shr(&a, &b),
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
    let (left, right) = match primitive_pair(vm, host, left, right, PrimitiveHint::Number, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    if left.is_bigint() || right.is_bigint() {
        let Some((a, b)) = bigint_pair(vm, left, right) else {
            return bigint_mix_error(vm, pc);
        };
        return bigint_result(vm, pc, bigint_ops::pow(&a, &b));
    }
    let (a, b) = match number_pair(vm, host, left, right, pc) {
        Ok(pair) => pair,
        Err(result) => return result,
    };
    OpResult::Value(Value::from_number(crate::builtins::math_ops::pow(a, b)))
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

// Reversing the operands would reverse valueOf calls. Negate only an ordered
// result: NaN and invalid BigInt strings make both directions false.
pub(crate) fn gt_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    match less_equal(vm, host, left, right) {
        Ok(Some(false)) => OpResult::Value(Value::TRUE),
        Ok(_) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, pc, error),
    }
}

pub(crate) fn ge_slow(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    match less_than(vm, host, left, right) {
        Ok(Some(false)) => OpResult::Value(Value::TRUE),
        Ok(_) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, pc, error),
    }
}

pub(crate) fn strict_eq_value(vm: &Vm, left: Value, right: Value) -> bool {
    strict_eq(vm, left, right)
}

pub(crate) fn instance_of(
    vm: &mut Vm,
    host: Host<'_>,
    left: Value,
    right: Value,
) -> Result<bool, JsError> {
    let Some(ctor) = right.as_object() else {
        return Err(type_error("right-hand side of instanceof is not callable"));
    };
    let header = vm.heap.header(ctor);
    let callable = header.kind == ObjectKind::Closure
        || header.kind == ObjectKind::NativeFn
        || (header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0);
    if !callable {
        return Err(type_error("right-hand side of instanceof is not callable"));
    }
    if header.kind == ObjectKind::Host
        && let Some(result) = host.host_instanceof(vm, left, header.host_handle())
    {
        return result;
    }
    let proto_atom = vm.atoms.intern("prototype");
    let proto_value = property::get_property(vm, host, right, proto_atom)?;
    let Some(proto_id) = proto_value.as_object() else {
        return Err(type_error("instanceof prototype is not an object"));
    };
    let mut current = match left.as_object() {
        Some(id) => prototype_of(vm, host, id)?,
        None => None,
    };
    // Bound cyclic host prototype chains.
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

pub(crate) fn new_regexp_object(
    vm: &mut Vm,
    chunk: ChunkId,
    pattern_index: u16,
    flags_index: u16,
) -> Result<crate::value::ObjectId, JsError> {
    let body = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "chunk is not resident"))?;
    let pattern = body
        .consts
        .get(usize::from(pattern_index))
        .copied()
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "const index out of range"))?;
    let flags = body
        .consts
        .get(usize::from(flags_index))
        .copied()
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "const index out of range"))?;
    let (Some(source), Some(flag_id)) = (pattern.as_string(), flags.as_string()) else {
        return Err(type_error("invalid RegExp"));
    };
    let bits = crate::builtins::regexp_cache::parse_regexp_flags_from_heap(&vm.heap, flag_id)?;
    let data = RegExpData::new(source, flag_id, bits.0);
    let index = vm.heap.regexps.alloc_raw(data);
    let mut header = ObjHeader::new(ObjectKind::RegExp);
    header.proto = vm.intrinsics.regexp_proto;
    header.payload = u64::from(index);
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    Ok(id)
}

pub(crate) fn typeof_value(vm: &mut Vm, value: Value) -> Value {
    if let Some(id) = value.as_object() {
        let header = vm.heap.header(id);
        let callable = header.kind == ObjectKind::Closure
            || header.kind == ObjectKind::NativeFn
            || (header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0);
        if callable {
            let id = vm.heap.strings.intern_latin1(b"function");
            return Value::from_string(id);
        }
    }
    let text = type_of(value);
    let id = vm.heap.strings.intern_latin1(text.as_bytes());
    Value::from_string(id)
}

pub(crate) fn type_of(value: Value) -> &'static str {
    if value.is_undefined() {
        return "undefined";
    }
    if value.is_null() {
        return "object";
    }
    if value.is_bool() {
        return "boolean";
    }
    if value.is_number() {
        return "number";
    }
    if value.is_string() {
        return "string";
    }
    if value.is_symbol() {
        return "symbol";
    }
    if value.is_bigint() {
        return "bigint";
    }
    if value.is_object() {
        return "object";
    }
    "undefined"
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::host::HostHandle;
    use crate::value::{ObjectId, ShapeId};

    struct InstanceHost { hook: Option<bool>, proto: Value, proto_id: Option<ObjectId>, hook_calls: u32, get_calls: u32, proto_calls: u32, last_atom: Option<Atom> }
    impl InstanceHost {
        fn new(hook: Option<bool>, proto: Value) -> Self { Self { hook, proto, proto_id: None, hook_calls: 0, get_calls: 0, proto_calls: 0, last_atom: None } }
    }
    impl HostHooks<Vm> for InstanceHost {
        fn host_instanceof(&mut self, _vm: &mut Vm, _lhs: Value, _h: HostHandle) -> Option<Result<bool, JsError>> { self.hook_calls += 1; self.hook.map(Ok) }
        fn host_get_prop(&mut self, _vm: &mut Vm, _h: HostHandle, _recv: Value, key: Atom) -> Result<Value, JsError> { self.get_calls += 1; self.last_atom = Some(key); Ok(self.proto) }
        fn host_get_proto(&mut self, _vm: &mut Vm, _h: HostHandle) -> Result<Option<ObjectId>, JsError> { self.proto_calls += 1; Ok(self.proto_id) }
    }

    fn object_with_proto(vm: &mut Vm, proto: Option<ObjectId>) -> Value {
        let value = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY); vm.root_temp(value);
        let id = value.as_object().expect("object id"); let mut header = vm.heap.header(id);
        header.proto = proto; vm.heap.set_header(id, &header); value
    }
    #[test] fn instance_of_prefers_host_hook_and_skips_prototype_lookup() {
        let mut vm = Vm::new(); let lhs = object_with_proto(&mut vm, None); let ctor = vm.alloc_host_object(HostHandle::new(9), true); vm.root_temp(ctor);
        let mut host = InstanceHost::new(Some(true), Value::UNDEFINED);
        assert!(instance_of(&mut vm, &mut host, lhs, ctor).expect("host instanceof")); assert_eq!((host.hook_calls, host.get_calls), (1, 0));
        host.hook = Some(false); assert!(!instance_of(&mut vm, &mut host, lhs, ctor).expect("host instanceof false")); assert_eq!((host.hook_calls, host.get_calls), (2, 0));
    }
    #[test] fn instance_of_falls_back_to_prototype_walk_when_host_returns_none() {
        let mut vm = Vm::new(); let proto = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY); vm.root_temp(proto); let proto_id = proto.as_object().expect("proto id");
        let lhs = object_with_proto(&mut vm, Some(proto_id)); let ctor = vm.alloc_host_object(HostHandle::new(9), true); vm.root_temp(ctor); let mut host = InstanceHost::new(None, proto);
        assert!(instance_of(&mut vm, &mut host, lhs, ctor).expect("fallback instanceof")); assert_eq!((host.hook_calls, host.get_calls), (1, 1)); assert_eq!(host.last_atom, Some(vm.intern("prototype")));
        let other = object_with_proto(&mut vm, None); assert!(!instance_of(&mut vm, &mut host, other, ctor).expect("fallback false")); assert_eq!((host.hook_calls, host.get_calls), (2, 2));
    }
    #[test] fn instance_of_non_callable_host_still_throws() {
        let mut vm = Vm::new(); let lhs = object_with_proto(&mut vm, None); let ctor = vm.alloc_host_object(HostHandle::new(9), false); vm.root_temp(ctor); let mut host = InstanceHost::new(Some(true), Value::UNDEFINED);
        let error = instance_of(&mut vm, &mut host, lhs, ctor).expect_err("not callable"); assert_eq!(error.kind, ErrorKind::TypeError); assert_eq!((host.hook_calls, host.get_calls), (0, 0));
    }
    #[test] fn instance_of_walks_host_prototype_chain() {
        let mut vm = Vm::new(); let proto = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY); vm.root_temp(proto); let proto_id = proto.as_object().expect("proto id");
        let lhs = vm.alloc_host_object(HostHandle::new(11), false); vm.root_temp(lhs); let ctor = vm.alloc_host_object(HostHandle::new(9), true); vm.root_temp(ctor);
        let mut host = InstanceHost::new(None, proto); host.proto_id = Some(proto_id);
        assert!(instance_of(&mut vm, &mut host, lhs, ctor).expect("host instanceof true")); assert!(host.proto_calls >= 1);
        host.proto_id = None; assert!(!instance_of(&mut vm, &mut host, lhs, ctor).expect("host instanceof false"));
    }
    struct PrimitiveHost { to_string_fn: Value, get_calls: u32, call_calls: u32 }
    impl HostHooks<Vm> for PrimitiveHost {
        fn host_get_prop(&mut self, _vm: &mut Vm, _h: HostHandle, _recv: Value, key: Atom) -> Result<Value, JsError> {
            self.get_calls += 1; if key.is_symbol() { return Ok(Value::UNDEFINED); } Ok(self.to_string_fn)
        }
        fn host_call(&mut self, vm: &mut Vm, _h: HostHandle, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
            self.call_calls += 1; Ok(crate::builtins::sval(vm, "host-primitive"))
        }
    }
    #[test] fn host_object_primitive_conversion_uses_active_host() {
        let mut realm = crate::realm::Realm::new().expect("realm"); let callable = realm.vm.alloc_host_object(HostHandle::new(31), true); realm.vm.root_temp(callable);
        let mut host = PrimitiveHost { to_string_fn: callable, get_calls: 0, call_calls: 0 };
        let object = realm.vm.alloc_host_object(HostHandle::new(32), false); let atom = realm.vm.intern("hostObj"); realm.vm.declare_global(atom, object, true);
        let add = realm.vm.eval_source(r#""prefix" + hostObj"#, &mut host).expect("host add");
        let text = crate::builtins::to_text_with_host(&mut realm.vm, &mut host, add).expect("add string"); assert_eq!(text, "prefixhost-primitive");
        let string_call = realm.vm.eval_source("String(hostObj)", &mut host).expect("host String()");
        let text = crate::builtins::to_text_with_host(&mut realm.vm, &mut host, string_call).expect("String string"); assert_eq!(text, "host-primitive");
        assert!(host.get_calls >= 4); assert!(host.call_calls >= 2);
    }
    struct CollectingHost { callable: Value }
    impl HostHooks<Vm> for CollectingHost {
        fn host_get_prop(&mut self, vm: &mut Vm, _h: HostHandle, _recv: Value, key: Atom) -> Result<Value, JsError> {
            if key.is_symbol() { return Ok(Value::UNDEFINED); }
            vm.collect_garbage(&mut crate::DefaultHost); for _ in 0..4 { vm.heap.strings.intern_latin1(b"zz"); } Ok(self.callable)
        }
        fn host_call(&mut self, vm: &mut Vm, _h: HostHandle, _this: Value, _args: &[Value]) -> Result<Value, JsError> { Ok(crate::builtins::sval(vm, "abab")) }
    }
    #[test] fn loose_equality_keeps_the_other_operand_alive_across_to_primitive() {
        let mut vm = Vm::new(); let callable = vm.alloc_host_object(HostHandle::new(51), true); vm.root_temp(callable);
        let object = vm.alloc_host_object(HostHandle::new(52), false); vm.root_temp(object); let mut host = CollectingHost { callable };
        for object_left in [true, false] {
            let half = vm.heap.strings.intern_latin1(b"ab"); let rope = Value::from_string(vm.heap.strings.rope(half, half));
            let (left, right) = if object_left { (object, rope) } else { (rope, object) };
            assert_eq!(loose_eq(&mut vm, &mut host, left, right).ok(), Some(true), "object left: {object_left}");
        }
    }
}

#[cfg(test)]
mod shift_tests {
    #[test]
    fn unsigned_shift_results_are_unsigned() {
        let source = "((x, y, s) => { let z = x; z >>>= 0; \
            return [x >>> 0, x >>> y, x >>> 1, x >>> 32, s >>> 0, s >>> y, z, (x >>> 0) | 0].join() \
            })(-1, 0, '-2')";
        let expected =
            "4294967295,4294967295,2147483647,4294967295,4294967294,4294967294,4294967295,-1";
        for prefix in ["", "[...[]]; "] {
            let got = crate::eval_fresh(&format!("{prefix}{source}")).expect("eval");
            assert_eq!(got, expected, "{prefix:?}");
        }
    }
}
