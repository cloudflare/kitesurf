// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time constant folding helpers shared by the destination emitter.

use crate::parser::ast::{BinaryOp, UnaryOp};
use crate::value::Value;

fn const_number(value: Value) -> Option<f64> {
    if value.is_i32() {
        return Some(f64::from(value.as_i32_unchecked()));
    }
    if value.is_f64() {
        return Some(value.as_f64_unchecked());
    }
    None
}

fn const_to_i32(value: Value) -> Option<i32> {
    if value.is_i32() {
        return Some(value.as_i32_unchecked());
    }
    let number = const_number(value)?;
    if !number.is_finite() || number == 0.0 {
        return Some(0);
    }
    let modulo = number.trunc().rem_euclid(4_294_967_296.0);
    Some(modulo as u32 as i32)
}

pub(crate) fn eval_const_unary(op: UnaryOp, value: Value) -> Option<Value> {
    match op {
        UnaryOp::Plus => Some(Value::from_number(const_number(value)?)),
        UnaryOp::Minus => Some(Value::from_number(-const_number(value)?)),
        UnaryOp::Not => Some(if const_truthy(value) {
            Value::FALSE
        } else {
            Value::TRUE
        }),
        UnaryOp::BitNot => Some(Value::from_i32(!const_to_i32(value)?)),
        _ => None,
    }
}

fn const_truthy(value: Value) -> bool {
    if value.is_i32() {
        return value.as_i32_unchecked() != 0;
    }
    if value.is_f64() {
        let number = value.as_f64_unchecked();
        return number != 0.0 && !number.is_nan();
    }
    if let Some(flag) = value.as_bool() {
        return flag;
    }
    !value.is_nullish()
}

pub(crate) fn eval_const_binary(op: BinaryOp, left: Value, right: Value) -> Option<Value> {
    if let (Some(a), Some(b)) = (const_number(left), const_number(right)) {
        return match op {
            BinaryOp::Add => Some(Value::from_number(a + b)),
            BinaryOp::Sub => Some(Value::from_number(a - b)),
            BinaryOp::Mul => Some(Value::from_number(a * b)),
            BinaryOp::Div => Some(Value::from_number(a / b)),
            BinaryOp::Mod => Some(Value::from_number(a % b)),
            BinaryOp::Shl => Some(Value::from_i32(
                const_to_i32(left)? << (const_to_i32(right)? as u32 & 31),
            )),
            BinaryOp::Shr => Some(Value::from_i32(
                const_to_i32(left)? >> (const_to_i32(right)? as u32 & 31),
            )),
            BinaryOp::Ushr => {
                let shift = const_to_i32(right)? as u32 & 31;
                Some(Value::from_i32(
                    ((const_to_i32(left)? as u32) >> shift) as i32,
                ))
            }
            BinaryOp::BitAnd => Some(Value::from_i32(const_to_i32(left)? & const_to_i32(right)?)),
            BinaryOp::BitOr => Some(Value::from_i32(const_to_i32(left)? | const_to_i32(right)?)),
            BinaryOp::BitXor => Some(Value::from_i32(const_to_i32(left)? ^ const_to_i32(right)?)),
            BinaryOp::StrictEq => Some(if a == b { Value::TRUE } else { Value::FALSE }),
            BinaryOp::StrictNeq => Some(if a != b { Value::TRUE } else { Value::FALSE }),
            BinaryOp::Lt => Some(if a < b { Value::TRUE } else { Value::FALSE }),
            BinaryOp::Le => Some(if a <= b { Value::TRUE } else { Value::FALSE }),
            BinaryOp::Gt => Some(if a > b { Value::TRUE } else { Value::FALSE }),
            BinaryOp::Ge => Some(if a >= b { Value::TRUE } else { Value::FALSE }),
            _ => None,
        };
    }
    if op == BinaryOp::StrictEq {
        return Some(if left.to_bits() == right.to_bits() {
            Value::TRUE
        } else {
            Value::FALSE
        });
    }
    None
}
