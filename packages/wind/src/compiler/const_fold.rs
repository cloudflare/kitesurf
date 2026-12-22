// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time constant folding helpers shared by the destination emitter.

use crate::builtins::number_ops::to_int32;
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
    const_number(value).map(to_int32)
}

/// Whether two constants that are not strings are equal under `==`, or `===` when `strict`.
pub(crate) fn const_equals(left: Value, right: Value, strict: bool) -> bool {
    if left.is_nullish() || right.is_nullish() {
        return if strict {
            left == right
        } else {
            left.is_nullish() && right.is_nullish()
        };
    }
    if strict && left.as_bool().is_some() != right.as_bool().is_some() {
        return false;
    }
    let number = |value: Value| match value.as_bool() {
        Some(flag) => Some(f64::from(u8::from(flag))),
        None => const_number(value),
    };
    number(left) == number(right)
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

pub(crate) fn const_truthy(value: Value) -> bool {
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
                Some(Value::from_number(f64::from(
                    (const_to_i32(left)? as u32) >> shift,
                )))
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
        return Some(if const_equals(left, right, true) {
            Value::TRUE
        } else {
            Value::FALSE
        });
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn folded_operators_match_the_language() {
        let source = "[0==null, null==undefined, 0===false, 1===true, 1==true, null!==0, \
            NaN===NaN, -1>>>0, -1>>>28, 0**-1, (-0)**-1, (-0)**-2, 1**(1/0), 2**10].join()";
        let expected = "false,true,false,false,true,true,false,4294967295,15,\
            Infinity,-Infinity,Infinity,NaN,1024";
        for prefix in ["", "[...[]]; "] {
            let got = crate::eval_fresh(&format!("{prefix}{source}")).expect("eval");
            assert_eq!(got, expected, "{prefix:?}");
        }
    }
}
