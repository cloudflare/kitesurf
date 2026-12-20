// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript conversions, arithmetic slow paths, equality, and ordering.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, ObjectKind, ObjHeader, RegExpData, SlabClass};
use crate::host::HostHooks;
use crate::value::{ChunkId, StringId, Value};

use super::{OpResult, Vm, exception, property};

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

/// Converts `value` to an IEEE 754 number.
pub(crate) fn to_number(vm: &Vm, value: Value) -> Result<f64, JsError> {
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
        return Ok(parse_number_string(
            &vm.heap.strings.to_rust_string_lossy(id),
        ));
    }
    if value.is_symbol() {
        return Err(type_error("cannot convert a Symbol value to a number"));
    }
    if value.is_bigint() {
        return Err(type_error("cannot convert a BigInt value to a number"));
    }
    Err(type_error("cannot convert an object value to a number"))
}

fn bigint_value(vm: &Vm, value: Value) -> Option<num_bigint::BigInt> {
    value.as_bigint().and_then(|id| vm.heap.bigint(id).cloned())
}

fn store_bigint(vm: &mut Vm, big: num_bigint::BigInt) -> Value {
    let id = vm.heap.alloc_bigint(big);
    Value::from_bigint(id)
}

fn bigint_to_f64(big: &num_bigint::BigInt) -> f64 {
    big.to_string().parse::<f64>().unwrap_or(f64::NAN)
}

fn bigint_shift(big: &num_bigint::BigInt) -> Result<usize, JsError> {
    if big.sign() == num_bigint::Sign::Minus {
        return Err(JsError::new(
            ErrorKind::RangeError,
            "BigInt shift count is negative",
        ));
    }
    if *big > num_bigint::BigInt::from(65_536usize) {
        return Err(JsError::new(
            ErrorKind::RangeError,
            "BigInt shift count is too large",
        ));
    }
    Ok(big.to_string().parse::<usize>().unwrap_or(0))
}

fn parse_number_string(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    match trimmed {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

/// Converts `value` to a signed 32-bit integer per ECMAScript ToInt32.
pub(crate) fn to_int32(vm: &Vm, value: Value) -> Result<i32, JsError> {
    if let Some(int) = value.as_i32() {
        return Ok(int);
    }
    let number = to_number(vm, value)?;
    if !number.is_finite() || number == 0.0 {
        return Ok(0);
    }
    let truncated = number.trunc();
    let modulo = truncated.rem_euclid(4_294_967_296.0);
    Ok(modulo as u32 as i32)
}

/// Converts `value` to a string value, interning the result.
pub(crate) fn to_string_value(vm: &mut Vm, value: Value) -> Result<Value, JsError> {
    if value.is_string() {
        return Ok(value);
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
        let text = format_number(value.as_f64_unchecked());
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

fn format_number(number: f64) -> String {
    if number.is_nan() {
        return "NaN".to_owned();
    }
    if number == 0.0 {
        return "0".to_owned();
    }
    if number.is_infinite() {
        return if number.is_sign_negative() {
            "-Infinity".to_owned()
        } else {
            "Infinity".to_owned()
        };
    }
    format!("{number}")
}

/// Converts a runtime property key value into an interned atom.
pub(crate) fn value_to_atom(vm: &mut Vm, key: Value) -> Result<Atom, JsError> {
    if let Some(symbol) = key.as_symbol() {
        return Ok(Atom::from_symbol(symbol));
    }
    if let Some(id) = key.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(vm.atoms.intern(&text));
    }
    let string_value = to_string_value(vm, key)?;
    let Some(id) = string_value.as_string() else {
        return Err(type_error("property key is not a string or symbol"));
    };
    let text = vm.heap.strings.to_rust_string_lossy(id);
    Ok(vm.atoms.intern(&text))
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

fn primitive_number(vm: &Vm, value: Value) -> Result<Option<f64>, JsError> {
    if value.is_number() {
        return Ok(value.as_f64());
    }
    if value.is_null() {
        return Ok(Some(0.0));
    }
    if value.is_undefined() {
        return Ok(Some(f64::NAN));
    }
    if value.is_bool() {
        return Ok(Some(if value.to_bits() == Value::TRUE.to_bits() {
            1.0
        } else {
            0.0
        }));
    }
    if value.is_string() {
        return to_number(vm, value).map(Some);
    }
    Ok(None)
}

/// Loose equality (`==`).
pub(crate) fn loose_eq(vm: &Vm, left: Value, right: Value) -> bool {
    if left.to_bits() == right.to_bits() {
        return strict_eq(vm, left, right);
    }
    if left.is_nullish() && right.is_nullish() {
        return true;
    }
    if left.is_number() && right.is_number() {
        return strict_eq(vm, left, right);
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return string_eq(vm, a, b);
    }
    if left.is_bigint() || right.is_bigint() {
        if left.is_bigint() && right.is_bigint() {
            return bigint_value(vm, left) == bigint_value(vm, right);
        }
        let (big, other) = if left.is_bigint() {
            (bigint_value(vm, left), right)
        } else {
            (bigint_value(vm, right), left)
        };
        if let Some(big) = big {
            if other.is_nullish() {
                return false;
            }
            if other.is_string() {
                let Some(id) = other.as_string() else {
                    return false;
                };
                let text = vm.heap.strings.to_rust_string_lossy(id);
                return text.trim().parse::<num_bigint::BigInt>().ok() == Some(big);
            }
            if let Ok(number) = to_number(vm, other) {
                return !number.is_nan() && bigint_to_f64(&big) == number;
            }
        }
        return false;
    }
    if let Some(a) = primitive_number(vm, left).ok().flatten() {
        if let Some(b) = primitive_number(vm, right).ok().flatten() {
            return a == b;
        }
        if right.is_object() && left.is_nullish() {
            return false;
        }
        if let Ok(b) = to_number(vm, right) {
            return a == b;
        }
    }
    if let Some(b) = primitive_number(vm, right).ok().flatten()
        && let Ok(a) = to_number(vm, left)
    {
        return a == b;
    }
    false
}

fn string_compare(vm: &Vm, left: StringId, right: StringId) -> Option<std::cmp::Ordering> {
    if left == right {
        return Some(std::cmp::Ordering::Equal);
    }
    let a = vm.heap.strings.code_units(left);
    let b = vm.heap.strings.code_units(right);
    Some(a.cmp(&b))
}

/// Compares two values for `left < right`; returns `None` for unordered NaN.
pub(crate) fn less_than(vm: &Vm, left: Value, right: Value) -> Result<Option<bool>, JsError> {
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return Ok(string_compare(vm, a, b).map(|order| order.is_lt()));
    }
    if left.is_symbol() || right.is_symbol() {
        return Err(type_error("cannot compare a Symbol value"));
    }
    if left.is_bigint() || right.is_bigint() {
        return bigint_compare(vm, left, right, false);
    }
    let a = to_number(vm, left)?;
    let b = to_number(vm, right)?;
    if a.is_nan() || b.is_nan() {
        return Ok(None);
    }
    Ok(Some(a < b))
}

fn bigint_compare(
    vm: &Vm,
    left: Value,
    right: Value,
    inclusive: bool,
) -> Result<Option<bool>, JsError> {
    if left.is_bigint() && right.is_bigint() {
        let (Some(a), Some(b)) = (bigint_value(vm, left), bigint_value(vm, right)) else {
            return Err(type_error("invalid BigInt operand"));
        };
        return Ok(Some(if inclusive { a <= b } else { a < b }));
    }
    let left_is_big = left.is_bigint();
    let (big, other) = if left_is_big {
        (bigint_value(vm, left), right)
    } else {
        (bigint_value(vm, right), left)
    };
    let Some(big) = big else {
        return Err(type_error("invalid BigInt operand"));
    };
    let number = to_number(vm, other)?;
    if number.is_nan() {
        return Ok(None);
    }
    let value = bigint_to_f64(&big);
    Ok(Some(if left_is_big {
        if inclusive {
            value <= number
        } else {
            value < number
        }
    } else if inclusive {
        number <= value
    } else {
        number < value
    }))
}

/// Compares two values for `left <= right`; returns `None` for unordered NaN.
pub(crate) fn less_equal(vm: &Vm, left: Value, right: Value) -> Result<Option<bool>, JsError> {
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return Ok(string_compare(vm, a, b).map(|order| order.is_le()));
    }
    if left.is_symbol() || right.is_symbol() {
        return Err(type_error("cannot compare a Symbol value"));
    }
    if left.is_bigint() || right.is_bigint() {
        return bigint_compare(vm, left, right, true);
    }
    let a = to_number(vm, left)?;
    let b = to_number(vm, right)?;
    if a.is_nan() || b.is_nan() {
        return Ok(None);
    }
    Ok(Some(a <= b))
}

/// Computes `left + right` for non-fast-path operands.
pub(crate) fn add_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    if left.is_string() || right.is_string() {
        let a = match to_string_value(vm, left) {
            Ok(value) => value,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        let b = match to_string_value(vm, right) {
            Ok(value) => value,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        let (Some(a), Some(b)) = (a.as_string(), b.as_string()) else {
            return exception::raise_error(vm, instr_pc, type_error("invalid string operand"));
        };
        let id = vm.heap.strings.rope(a, b);
        return OpResult::Value(Value::from_string(id));
    }
    if left.is_bigint() || right.is_bigint() {
        let (Some(a), Some(b)) = (bigint_value(vm, left), bigint_value(vm, right)) else {
            return exception::raise_error(
                vm,
                instr_pc,
                type_error("cannot mix BigInt and other types"),
            );
        };
        return OpResult::Value(store_bigint(vm, a + b));
    }
    let a = match to_number(vm, left) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    let b = match to_number(vm, right) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    OpResult::Value(Value::from_number(a + b))
}

pub(crate) fn sub_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    if left.is_bigint() || right.is_bigint() {
        let (Some(a), Some(b)) = (bigint_value(vm, left), bigint_value(vm, right)) else {
            return exception::raise_error(
                vm,
                instr_pc,
                type_error("cannot mix BigInt and other types"),
            );
        };
        return OpResult::Value(store_bigint(vm, a - b));
    }
    let a = match to_number(vm, left) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    let b = match to_number(vm, right) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    OpResult::Value(Value::from_number(a - b))
}

pub(crate) fn mul_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    if left.is_bigint() || right.is_bigint() {
        let (Some(a), Some(b)) = (bigint_value(vm, left), bigint_value(vm, right)) else {
            return exception::raise_error(
                vm,
                instr_pc,
                type_error("cannot mix BigInt and other types"),
            );
        };
        return OpResult::Value(store_bigint(vm, a * b));
    }
    let a = match to_number(vm, left) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    let b = match to_number(vm, right) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    OpResult::Value(Value::from_number(a * b))
}

pub(crate) fn div_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    if left.is_bigint() || right.is_bigint() {
        let (Some(a), Some(b)) = (bigint_value(vm, left), bigint_value(vm, right)) else {
            return exception::raise_error(
                vm,
                instr_pc,
                type_error("cannot mix BigInt and other types"),
            );
        };
        if b == num_bigint::BigInt::from(0) {
            return exception::raise_error(
                vm,
                instr_pc,
                JsError::new(ErrorKind::RangeError, "division by zero"),
            );
        }
        return OpResult::Value(store_bigint(vm, a / b));
    }
    let a = match to_number(vm, left) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    let b = match to_number(vm, right) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    OpResult::Value(Value::from_number(a / b))
}

pub(crate) fn mod_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    if left.is_bigint() || right.is_bigint() {
        let (Some(a), Some(b)) = (bigint_value(vm, left), bigint_value(vm, right)) else {
            return exception::raise_error(
                vm,
                instr_pc,
                type_error("cannot mix BigInt and other types"),
            );
        };
        if b == num_bigint::BigInt::from(0) {
            return exception::raise_error(
                vm,
                instr_pc,
                JsError::new(ErrorKind::RangeError, "division by zero"),
            );
        }
        return OpResult::Value(store_bigint(vm, a % b));
    }
    let a = match to_number(vm, left) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    let b = match to_number(vm, right) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    OpResult::Value(Value::from_number(a % b))
}

/// Applies a binary bitwise opcode after ToInt32 coercion.
pub(crate) fn bitwise_slow(
    vm: &mut Vm,
    op: crate::compiler::bytecode::Opcode,
    left: Value,
    right: Value,
    instr_pc: u32,
) -> OpResult {
    if left.is_bigint() || right.is_bigint() {
        let (Some(a), Some(b)) = (bigint_value(vm, left), bigint_value(vm, right)) else {
            return exception::raise_error(
                vm,
                instr_pc,
                type_error("cannot mix BigInt and other types"),
            );
        };
        use crate::compiler::bytecode::Opcode;
        let result = match op {
            Opcode::BitAnd => a & b,
            Opcode::BitOr => a | b,
            Opcode::BitXor => a ^ b,
            Opcode::Shl => match bigint_shift(&b) {
                Ok(shift) => a << shift,
                Err(error) => return exception::raise_error(vm, instr_pc, error),
            },
            Opcode::Shr => match bigint_shift(&b) {
                Ok(shift) => a >> shift,
                Err(error) => return exception::raise_error(vm, instr_pc, error),
            },
            _ => {
                return exception::raise_error(
                    vm,
                    instr_pc,
                    type_error("unsigned shift is not supported for BigInt"),
                );
            }
        };
        return OpResult::Value(store_bigint(vm, result));
    }
    let a = match to_int32(vm, left) {
        Ok(value) => value,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    let b = match to_int32(vm, right) {
        Ok(value) => value,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    use crate::compiler::bytecode::Opcode;
    let result = match op {
        Opcode::BitAnd => a & b,
        Opcode::BitOr => a | b,
        Opcode::BitXor => a ^ b,
        Opcode::Shl => a.wrapping_shl(b as u32 & 31),
        Opcode::Shr => a.wrapping_shr(b as u32 & 31),
        Opcode::Ushr => ((a as u32) >> (b as u32 & 31)) as i32,
        _ => 0,
    };
    OpResult::Value(Value::from_i32(result))
}

pub(crate) fn neg_slow(vm: &mut Vm, value: Value, instr_pc: u32) -> OpResult {
    if let Some(bigint) = value.as_bigint() {
        let negated = vm.heap.bigint(bigint).map(|big| -big);
        let Some(big) = negated else {
            return exception::raise_error(vm, instr_pc, type_error("invalid BigInt operand"));
        };
        let id = vm.heap.alloc_bigint(big);
        return OpResult::Value(Value::from_bigint(id));
    }
    let number = match to_number(vm, value) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    OpResult::Value(Value::from_number(-number))
}

pub(crate) fn pow_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    let a = match to_number(vm, left) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    let b = match to_number(vm, right) {
        Ok(number) => number,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    let result = js_pow(a, b);
    OpResult::Value(Value::from_number(result))
}

fn js_pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() {
        return f64::NAN;
    }
    if exponent == 0.0 {
        return 1.0;
    }
    if base.is_nan() {
        return f64::NAN;
    }
    if exponent.abs() % 2.0 == 1.0 && base == 0.0 {
        return if base.is_sign_negative() { -0.0 } else { 0.0 };
    }
    base.powf(exponent)
}

pub(crate) fn lt_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    match less_than(vm, left, right) {
        Ok(Some(result)) => OpResult::Value(if result { Value::TRUE } else { Value::FALSE }),
        Ok(None) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

pub(crate) fn le_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    match less_equal(vm, left, right) {
        Ok(Some(result)) => OpResult::Value(if result { Value::TRUE } else { Value::FALSE }),
        Ok(None) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

pub(crate) fn gt_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    match less_than(vm, right, left) {
        Ok(Some(result)) => OpResult::Value(if result { Value::TRUE } else { Value::FALSE }),
        Ok(None) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

pub(crate) fn ge_slow(vm: &mut Vm, left: Value, right: Value, instr_pc: u32) -> OpResult {
    match less_equal(vm, right, left) {
        Ok(Some(result)) => OpResult::Value(if result { Value::TRUE } else { Value::FALSE }),
        Ok(None) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

pub(crate) fn strict_eq_value(vm: &Vm, left: Value, right: Value) -> bool {
    strict_eq(vm, left, right)
}

pub(crate) fn instance_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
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
    let mut current = left.as_object().and_then(|id| vm.heap.header(id).proto);
    while let Some(id) = current {
        if id == proto_id {
            return Ok(true);
        }
        current = vm.heap.header(id).proto;
    }
    Ok(false)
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
    let data = RegExpData {
        source,
        flags: flag_id,
        flags_bits: 0,
    };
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
mod tests {
    use super::*;
    use crate::host::HostHandle;
    use crate::value::{ObjectId, ShapeId};

    struct InstanceHost {
        hook: Option<bool>,
        proto: Value,
        hook_calls: u32,
        get_calls: u32,
        last_atom: Option<Atom>,
    }

    impl InstanceHost {
        fn new(hook: Option<bool>, proto: Value) -> Self {
            Self {
                hook,
                proto,
                hook_calls: 0,
                get_calls: 0,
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
}
