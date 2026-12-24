// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constant folding and RegExp flag helpers shared by the module/expression compiler.

use smallvec::SmallVec;

use crate::builtins::{math_ops, number_ops::to_int32};
use crate::compiler::const_fold::const_equals;
use crate::parser::ast::{BinaryOp, RegExpFlags};
use crate::value::Value;

pub(crate) enum Folded {
    Number(f64),
    Bool(bool),
    Null,
    Undefined,
    Str(SmallVec<[u16; 16]>),
}

#[optimize(size)]
fn const_value(value: &Folded) -> Option<Value> {
    Some(match value {
        Folded::Number(n) => Value::from_number(*n),
        Folded::Bool(true) => Value::TRUE,
        Folded::Bool(false) => Value::FALSE,
        Folded::Null => Value::NULL,
        Folded::Undefined => Value::UNDEFINED,
        Folded::Str(_) => return None,
    })
}

#[optimize(size)]
pub(super) fn const_number(value: &Folded) -> Option<f64> {
    match value {
        Folded::Number(n) => Some(*n),
        Folded::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Folded::Null => Some(0.0),
        Folded::Undefined => Some(f64::NAN),
        Folded::Str(_) => None,
    }
}

#[optimize(size)]
pub(super) fn apply_binary_const(op: BinaryOp, left: &Folded, right: &Folded) -> Option<Folded> {
    use BinaryOp::*;
    if let (Folded::Str(a), Folded::Str(b)) = (left, right) {
        return match op {
            Add => {
                let mut out = a.clone();
                out.extend_from_slice(b);
                Some(Folded::Str(out))
            }
            StrictEq => Some(Folded::Bool(a == b)),
            StrictNeq => Some(Folded::Bool(a != b)),
            Lt => Some(Folded::Bool(a < b)),
            Le => Some(Folded::Bool(a <= b)),
            Gt => Some(Folded::Bool(a > b)),
            Ge => Some(Folded::Bool(a >= b)),
            _ => None,
        };
    }
    if matches!(op, Eq | Neq | StrictEq | StrictNeq) {
        let strict = matches!(op, StrictEq | StrictNeq);
        let equal = const_equals(const_value(left)?, const_value(right)?, strict);
        return Some(Folded::Bool(equal == matches!(op, Eq | StrictEq)));
    }
    let (Some(a), Some(b)) = (const_number(left), const_number(right)) else {
        return None;
    };
    let value = match op {
        Add => a + b,
        Sub => a - b,
        Mul => a * b,
        Div => a / b,
        Mod => a % b,
        Exp => math_ops::pow(a, b),
        Shl => (to_int32(a).wrapping_shl(to_int32(b) as u32 & 31)) as f64,
        Shr => (to_int32(a).wrapping_shr(to_int32(b) as u32 & 31)) as f64,
        Ushr => ((to_int32(a) as u32).wrapping_shr(to_int32(b) as u32 & 31)) as f64,
        BitAnd => (to_int32(a) & to_int32(b)) as f64,
        BitOr => (to_int32(a) | to_int32(b)) as f64,
        BitXor => (to_int32(a) ^ to_int32(b)) as f64,
        Lt => return Some(Folded::Bool(a < b)),
        Le => return Some(Folded::Bool(a <= b)),
        Gt => return Some(Folded::Bool(a > b)),
        Ge => return Some(Folded::Bool(a >= b)),
        Eq | Neq | StrictEq | StrictNeq | In | Instanceof => return None,
    };
    Some(Folded::Number(value))
}

#[optimize(size)]
pub(super) fn regexp_flag_units(flags: RegExpFlags) -> SmallVec<[u16; 8]> {
    let mut out = SmallVec::new();
    let table = [
        (RegExpFlags::HAS_INDICES, u16::from(b'd')),
        (RegExpFlags::GLOBAL, u16::from(b'g')),
        (RegExpFlags::IGNORE_CASE, u16::from(b'i')),
        (RegExpFlags::MULTILINE, u16::from(b'm')),
        (RegExpFlags::DOT_ALL, u16::from(b's')),
        (RegExpFlags::UNICODE, u16::from(b'u')),
        (RegExpFlags::UNICODE_SETS, u16::from(b'v')),
        (RegExpFlags::STICKY, u16::from(b'y')),
    ];
    for (bit, ch) in table {
        if flags.0 & bit != 0 {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).expect("eval")
    }

    #[test]
    fn computed_object_accessors_and_proto_key_define_own_data() {
        let computed = r#"(() => {
          const key = "v";
          const o = { [key]: 3, get [key + "2"]() { return this[key] * 2; } };
          const p = {
            _v: 0,
            set [key](value) { this._v = value; },
            get [key]() { return this._v; },
          };
          p.v = 5;
          return [o.v, o.v2, p.v].join();
        })()"#;
        assert_eq!(eval(computed), "3,6,5");
        assert_eq!(
            eval(r#"Object.keys({ ["__proto__"]: null }).join()"#),
            "__proto__"
        );
    }

    #[test]
    fn tagged_template_exposes_raw_strings() {
        let source = r#"(() => {
          function tag(s) {
            const d = Object.getOwnPropertyDescriptor(s, "raw");
            return [s.raw[0], s[0].length, d.enumerable, d.writable, d.configurable].join("|");
          }
          return tag`a\nb`;
        })()"#;
        assert_eq!(eval(source), "a\\nb|3|false|false|false");
    }

    #[test]
    fn for_loop_let_binding_is_fresh_per_iteration() {
        let source = r#"(() => {
          const fns = [];
          for (let i = 0; i < 3; i++) fns.push(() => i);
          return fns.map((f) => f()).join();
        })()"#;
        assert_eq!(eval(source), "0,1,2");
        let fallback = r#"(() => {
          const fns = [];
          try {
            for (let i = 0; i < 3; i++) fns.push(() => i);
          } catch (e) {}
          return fns.map((f) => f()).join();
        })()"#;
        assert_eq!(eval(fallback), "0,1,2");
    }

    #[test]
    fn spread_calls_flatten_arguments_and_keep_receiver() {
        let source = r#"(() => {
          const o = { x: 5, m(...a) { return this.x + a.length; } };
          return [Math.max(...[1, 3, 2]), o.m(...[1, 2])].join();
        })()"#;
        assert_eq!(eval(source), "3,7");
    }

    #[test]
    fn invalid_regex_literal_throws_syntax_error() {
        let error = crate::eval_fresh("/(").expect_err("invalid regex");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        assert_eq!(eval("(/a/g).source"), "a");
    }

    #[test]
    fn bigint_bit_not_and_zero_shift_follow_ecma() {
        let result = eval("String([~0n, ~(-1n), 1n << 0n, 1n >> 128n])");
        assert_eq!(result, "-1,0,1,0");
    }
}
