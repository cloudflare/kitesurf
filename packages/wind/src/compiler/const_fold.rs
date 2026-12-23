// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time constant folding helpers shared by the destination emitter.

use crate::builtins::number_ops::to_int32;
use crate::atom::Atom;
use crate::compiler::bytecode::{Opcode, PrimKind};
use crate::compiler::emit::Compiler;
use crate::compiler::scope::BindingKind;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{BinaryOp, ExprId, ExprKind, PatKind, StmtKind, UnaryOp, VarKind};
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
                    .and_then(|ctx| ctx.const_regs.get(&binding.reg).copied());
            }
            func = self.funcs.get(func)?.parent?;
        }
    }

    /// Evaluates a leading pure-declaration prefix for `owner`'s const bindings.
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
                    self.funcs[owner].const_regs.insert(binding.reg, value);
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
            ExprKind::Boolean(value) => Some(if value { Value::TRUE } else { Value::FALSE }),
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
        if value.is_i32() {
            let int = value.as_i32_unchecked();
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
