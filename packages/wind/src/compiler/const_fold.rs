// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time constant folding helpers shared by the destination emitter.

use smallvec::SmallVec;

use crate::builtins::{math_ops, number_ops::to_int32};
use crate::atom::Atom;
use crate::compiler::bytecode::{Opcode, PrimKind};
use crate::compiler::emit::{Compiler, const_reg, set_const_reg};
use crate::compiler::scope::BindingKind;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{BinaryOp, ExprId, ExprKind, PatKind, StmtKind, UnaryOp, VarKind};
use crate::value::Value;

pub(crate) enum Folded {
    Number(f64),
    Bool(bool),
    Null,
    Undefined,
    Str(SmallVec<[u16; 16]>),
}

#[optimize(size)]
fn folded_value(value: &Folded) -> Option<Value> {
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
pub(crate) fn folded_number(value: &Folded) -> Option<f64> {
    match value {
        Folded::Number(n) => Some(*n),
        Folded::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Folded::Null => Some(0.0),
        Folded::Undefined => Some(f64::NAN),
        Folded::Str(_) => None,
    }
}

#[optimize(size)]
pub(crate) fn apply_binary_const(op: BinaryOp, left: &Folded, right: &Folded) -> Option<Folded> {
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
        let equal = const_equals(folded_value(left)?, folded_value(right)?, strict);
        return Some(Folded::Bool(equal == matches!(op, Eq | StrictEq)));
    }
    let (Some(a), Some(b)) = (folded_number(left), folded_number(right)) else {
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

pub(crate) const fn const_i32(value: Value) -> Option<i32> {
    value.as_i32()
}

fn const_number(value: Value) -> Option<f64> {
    if let Some(int) = const_i32(value) {
        return Some(f64::from(int));
    }
    if value.is_f64() {
        return Some(value.as_f64_unchecked());
    }
    None
}

fn const_to_i32(value: Value) -> Option<i32> {
    const_i32(value).or_else(|| const_number(value).map(to_int32))
}

pub(crate) fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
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
        UnaryOp::Not => Some(bool_value(!const_truthy(value))),
        UnaryOp::BitNot => Some(Value::from_i32(!const_to_i32(value)?)),
        _ => None,
    }
}

pub(crate) fn const_truthy(value: Value) -> bool {
    if let Some(int) = const_i32(value) {
        return int != 0;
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
        let (li, ri) = (const_to_i32(left)?, const_to_i32(right)?);
        return match op {
            BinaryOp::Add => Some(Value::from_number(a + b)),
            BinaryOp::Sub => Some(Value::from_number(a - b)),
            BinaryOp::Mul => Some(Value::from_number(a * b)),
            BinaryOp::Div => Some(Value::from_number(a / b)),
            BinaryOp::Mod => Some(Value::from_number(a % b)),
            BinaryOp::Shl => Some(Value::from_i32(li << (ri as u32 & 31))),
            BinaryOp::Shr => Some(Value::from_i32(li >> (ri as u32 & 31))),
            BinaryOp::Ushr => Some(Value::from_number(f64::from(
                (li as u32) >> (ri as u32 & 31),
            ))),
            BinaryOp::BitAnd => Some(Value::from_i32(li & ri)),
            BinaryOp::BitOr => Some(Value::from_i32(li | ri)),
            BinaryOp::BitXor => Some(Value::from_i32(li ^ ri)),
            BinaryOp::StrictEq => Some(bool_value(a == b)),
            BinaryOp::StrictNeq => Some(bool_value(a != b)),
            BinaryOp::Lt => Some(bool_value(a < b)),
            BinaryOp::Le => Some(bool_value(a <= b)),
            BinaryOp::Gt => Some(bool_value(a > b)),
            BinaryOp::Ge => Some(bool_value(a >= b)),
            _ => None,
        };
    }
    if op == BinaryOp::StrictEq {
        return Some(bool_value(const_equals(left, right, true)));
    }
    None
}

const MAX_FOLD_DEPTH: u32 = 512;

impl<'a> Compiler<'a> {
    /// Returns the primitive value of a statically known leading `const` binding.
    pub(crate) fn const_binding_value(&mut self, atom: Atom, at: u32) -> Option<Value> {
        let cur = self.cur;
        self.const_binding_value_from(cur, atom, at)
    }

    fn const_binding_value_from(&mut self, mut func: usize, atom: Atom, at: u32) -> Option<Value> {
        if !self.const_atoms.contains(&atom) || self.dynamic_shadows(atom) {
            return None;
        }
        loop {
            let found = self.find_in_func_scopes(func, atom);
            if let Some(binding) = found {
                if binding.global
                    || !matches!(binding.kind, BindingKind::Const | BindingKind::FunctionName)
                    || binding.wide_slot.is_some()
                {
                    return None;
                }
                if binding.needs_tdz && at < binding.init_pos {
                    return None;
                }
                let owner = binding.owner;
                self.scan_owner_consts(owner);
                return self
                    .funcs
                    .get(owner)
                    .and_then(|ctx| const_reg(&ctx.const_regs, binding.reg));
            }
            func = self.funcs.get(func)?.parent?;
        }
    }

    /// Evaluates a leading pure-declaration prefix for `owner`'s const bindings.
    #[optimize(size)]
    pub(crate) fn scan_owner_consts(&mut self, owner: usize) {
        if self.funcs.get(owner).is_none_or(|ctx| ctx.const_scan_done) {
            return;
        }
        self.funcs[owner].const_scan_done = true;
        let arena = self.arena;
        for &stmt_id in arena.stmt_items(self.funcs[owner].body) {
            let (kind, decls) = match &arena.stmt(stmt_id).kind {
                StmtKind::FunctionDecl { .. } | StmtKind::Empty => continue,
                StmtKind::VarDecl { kind, decls } => (*kind, *decls),
                _ => break,
            };
            let mut pure = true;
            for decl in arena.declarators(decls) {
                let (pat, init) = (decl.pat, decl.init);
                let PatKind::Ident(atom) = arena.pat(pat).kind else {
                    pure = false;
                    break;
                };
                if init.is_none() {
                    continue;
                }
                let Some(value) = self.eval_const_expr(init, owner) else {
                    pure = false;
                    break;
                };
                let owner_scope = self.funcs[owner].func_scope;
                if kind == VarKind::Const
                    && let Some(binding) = self.funcs[owner]
                        .scopes
                        .get(owner_scope)
                        .and_then(|frame| frame.find(atom))
                    && matches!(binding.kind, BindingKind::Const | BindingKind::FunctionName)
                    && !binding.global
                    && binding.wide_slot.is_none()
                {
                    set_const_reg(&mut self.funcs[owner].const_regs, binding.reg, value);
                    self.invalidate_snapshot(owner);
                }
            }
            if !pure {
                break;
            }
        }
    }

    /// Evaluates a side-effect-free constant expression for `owner`.
    pub(crate) fn eval_const_expr(&mut self, expr: ExprId, owner: usize) -> Option<Value> {
        self.eval_const_expr_depth(expr, owner, 0)
    }

    fn eval_const_expr_depth(&mut self, expr: ExprId, owner: usize, depth: u32) -> Option<Value> {
        if depth > MAX_FOLD_DEPTH {
            return None;
        }
        let arena = self.arena;
        let node = arena.expr(expr);
        let at = node.span.start;
        match node.kind {
            ExprKind::Number(number) => Some(Value::from_number(number)),
            ExprKind::Boolean(value) => Some(bool_value(value)),
            ExprKind::Null => Some(Value::NULL),
            ExprKind::Paren { inner } => self.eval_const_expr_depth(inner, owner, depth + 1),
            ExprKind::Identifier(atom) => self.const_binding_value_from(owner, atom, at),
            ExprKind::Unary { op, arg } => {
                let value = self.eval_const_expr_depth(arg, owner, depth + 1)?;
                eval_const_unary(op, value)
            }
            ExprKind::Binary { op, left, right } => {
                let left = self.eval_const_expr_depth(left, owner, depth + 1)?;
                let right = self.eval_const_expr_depth(right, owner, depth + 1)?;
                eval_const_binary(op, left, right)
            }
            _ => None,
        }
    }

    /// Loads a primitive constant directly without a register copy.
    pub(crate) fn emit_plain_const(
        &mut self,
        dst: u8,
        value: Value,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(int) = const_i32(value) {
            if (-32768..=32767).contains(&int) {
                self.emit_abx(Opcode::LoadSmi, dst, int as i16 as u16, span);
                return Ok(());
            }
            return self.emit_const_value(dst, value, span);
        }
        if value.is_f64() {
            return self.emit_const_value(dst, value, span);
        }
        if let Some(flag) = value.as_bool() {
            self.emit_bool(flag, dst, span);
        } else if value.is_null() {
            self.emit_load_prim(PrimKind::Null, dst, span);
        } else {
            self.emit_undefined(dst, span);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;

    use crate::error::ErrorKind;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).expect("eval")
    }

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
