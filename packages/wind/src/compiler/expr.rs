// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Expression dispatch, destination-driven operands, and binary fusion.

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::dynamic_scope::dynamic_error;
use crate::compiler::emit::Compiler;
use crate::compiler::module::Folded;
use crate::compiler::scope::{BindingKind, Resolved};
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::parser::ast::*;
use crate::tuning;
use crate::value::Value;

pub(crate) mod branches;
mod call;
mod chains;
mod numeric;
mod ops;
mod optional;

pub(crate) use numeric::TargetUse;
pub(crate) use ops::{
    ImmutableAssign, LargeCall, LValue, compound_binary, logical_assign, unwrap_paren,
};
pub(crate) mod super_ops;

const CHAIN_LOOP_THRESHOLD: usize = 32;
pub(crate) const MAX_LOGICAL_BRANCH_TERMS: usize = 512;

pub(crate) fn is_boolean_expr(arena: &AstArena, expr: ExprId) -> bool {
    is_boolean_expr_depth(arena, expr, 0)
}

fn is_boolean_expr_depth(arena: &AstArena, expr: ExprId, depth: u8) -> bool {
    if expr.is_none() || depth >= 32 {
        return false;
    }
    let id = unwrap_paren(arena, expr);
    match arena.expr(id).kind {
        ExprKind::Boolean(_) => true,
        ExprKind::Unary {
            op: UnaryOp::Not | UnaryOp::Delete,
            ..
        } => true,
        ExprKind::Binary { op, .. } => matches!(
            op,
            BinaryOp::Eq
                | BinaryOp::Neq
                | BinaryOp::StrictEq
                | BinaryOp::StrictNeq
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge
                | BinaryOp::In
                | BinaryOp::Instanceof
        ),
        ExprKind::Logical {
            op: LogicalOp::And | LogicalOp::Or,
            ..
        } => {
            let mut cur = id;
            let mut count = 0usize;
            loop {
                let node = unwrap_paren(arena, cur);
                match arena.expr(node).kind {
                    ExprKind::Logical {
                        op: LogicalOp::And | LogicalOp::Or,
                        left,
                        right,
                    } => {
                        count += 1;
                        if count > MAX_LOGICAL_BRANCH_TERMS
                            || !is_boolean_expr_depth(arena, right, depth + 1)
                        {
                            return false;
                        }
                        cur = left;
                    }
                    _ => return is_boolean_expr_depth(arena, node, depth + 1),
                }
            }
        }
        ExprKind::Conditional {
            consequent,
            alternate,
            ..
        } => {
            is_boolean_expr_depth(arena, consequent, depth + 1)
                && is_boolean_expr_depth(arena, alternate, depth + 1)
        }
        _ => false,
    }
}

fn binary_opcode(op: BinaryOp) -> Option<Opcode> {
    Some(match op {
        BinaryOp::Add => Opcode::Add,
        BinaryOp::Sub => Opcode::Sub,
        BinaryOp::Mul => Opcode::Mul,
        BinaryOp::Div => Opcode::Div,
        BinaryOp::Mod => Opcode::Mod,
        BinaryOp::Shl => Opcode::Shl,
        BinaryOp::Shr => Opcode::Shr,
        BinaryOp::Ushr => Opcode::Ushr,
        BinaryOp::BitAnd => Opcode::BitAnd,
        BinaryOp::BitOr => Opcode::BitOr,
        BinaryOp::BitXor => Opcode::BitXor,
        BinaryOp::StrictEq => Opcode::StrictEq,
        BinaryOp::Lt => Opcode::Lt,
        BinaryOp::Le => Opcode::Le,
        _ => return None,
    })
}

#[optimize(size)]
fn binary_const_op(op: BinaryOp) -> Option<BinaryConstOp> {
    Some(match op {
        BinaryOp::Add => BinaryConstOp::Add,
        BinaryOp::Sub => BinaryConstOp::Sub,
        BinaryOp::Mul => BinaryConstOp::Mul,
        BinaryOp::Div => BinaryConstOp::Div,
        BinaryOp::Mod => BinaryConstOp::Mod,
        BinaryOp::Shl => BinaryConstOp::Shl,
        BinaryOp::Shr => BinaryConstOp::Shr,
        BinaryOp::Ushr => BinaryConstOp::Ushr,
        BinaryOp::BitAnd => BinaryConstOp::BitAnd,
        BinaryOp::BitOr => BinaryConstOp::BitOr,
        BinaryOp::BitXor => BinaryConstOp::BitXor,
        BinaryOp::StrictEq => BinaryConstOp::StrictEq,
        BinaryOp::Lt => BinaryConstOp::Lt,
        BinaryOp::Le => BinaryConstOp::Le,
        BinaryOp::Gt if tuning::COMPARISONS => BinaryConstOp::Gt,
        BinaryOp::Ge if tuning::COMPARISONS => BinaryConstOp::Ge,
        BinaryOp::Eq if tuning::COMPARISONS => BinaryConstOp::Eq,
        BinaryOp::Neq if tuning::COMPARISONS => BinaryConstOp::NotEq,
        BinaryOp::StrictNeq if tuning::COMPARISONS => BinaryConstOp::StrictNotEq,
        _ => return None,
    })
}

fn imm_opcode(spec: BinaryConstOp) -> Option<Opcode> {
    Some(match spec {
        BinaryConstOp::Mul => Opcode::MulImm,
        BinaryConstOp::Shl => Opcode::ShlImm,
        BinaryConstOp::Shr => Opcode::ShrImm,
        BinaryConstOp::Ushr => Opcode::UshrImm,
        BinaryConstOp::BitAnd => Opcode::BitAndImm,
        BinaryConstOp::BitOr => Opcode::BitOrImm,
        BinaryConstOp::BitXor => Opcode::BitXorImm,
        _ => return None,
    })
}

fn const_u8(value: Value) -> Option<u32> {
    if !value.is_i32() {
        return None;
    }
    let int = value.as_i32_unchecked();
    if (0..=255).contains(&int) {
        Some(int as u32)
    } else {
        None
    }
}

fn folded_to_value(folded: Folded) -> Option<Value> {
    match folded {
        Folded::Number(number) => Some(Value::from_number(number)),
        Folded::Bool(value) => Some(crate::compiler::const_fold::bool_value(value)),
        Folded::Null => Some(Value::NULL),
        Folded::Undefined => Some(Value::UNDEFINED),
        Folded::Str(_) => None,
    }
}

fn binary_ext(op: BinaryOp) -> Option<ExtOp> {
    Some(match op {
        BinaryOp::Exp => ExtOp::Pow,
        BinaryOp::Eq => ExtOp::Eq,
        BinaryOp::Neq => ExtOp::NotEq,
        BinaryOp::StrictNeq => ExtOp::StrictNotEq,
        BinaryOp::Gt => ExtOp::Gt,
        BinaryOp::Ge => ExtOp::Ge,
        BinaryOp::In => ExtOp::In,
        BinaryOp::Instanceof => ExtOp::InstanceOf,
        _ => return None,
    })
}

impl<'a> Compiler<'a> {
    pub(crate) fn emit_check_tdz(&mut self, reg: u8, span: Span) {
        self.emit_ext(ExtOp::CheckTdz, reg as u16, 0, span);
    }

    pub(crate) fn emit_check_upval_tdz(&mut self, index: u16, span: Span) -> Result<(), JsError> {
        if index < 64 && self.ctx().checked_upval_tdz & (1u64 << index) != 0 {
            return Ok(());
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.emit_abx(Opcode::GetUpval, tmp, index, span);
        self.emit_check_tdz(tmp, span);
        self.free_temps(mark);
        if index < 64 {
            self.ctx_mut().checked_upval_tdz |= 1u64 << index;
        }
        Ok(())
    }

    pub(crate) fn maybe_check_tdz(
        &mut self,
        kind: BindingKind,
        init_pos: u32,
        needs_tdz: bool,
        at: u32,
        reg: u8,
        span: Span,
    ) {
        if needs_tdz && kind.has_tdz() && at < init_pos {
            self.emit_check_tdz(reg, span);
        }
    }

    pub(crate) fn emit_this(&mut self, dst: u8, span: Span) -> Result<(), JsError> {
        let atom = self.atom_this;
        self.emit_static_identifier(atom, 0, span, dst)?;
        if self.ctx().checks_uninitialized_this && !self.ctx().this_initialized {
            self.emit_ext(ExtOp::CheckTdz, u16::from(dst), 0, span);
        }
        Ok(())
    }

    fn emit_identifier_into(
        &mut self,
        atom: Atom,
        at: u32,
        span: Span,
        dst: u8,
    ) -> Result<(), JsError> {
        match self.resolve_name(atom)? {
            Resolved::Dynamic { depth } => self.emit_dynamic_read(atom, depth, dst, at, span),
            _ => self.emit_static_identifier(atom, at, span, dst),
        }
    }

    #[optimize(size)]
    pub(crate) fn emit_static_identifier(
        &mut self,
        atom: Atom,
        at: u32,
        span: Span,
        dst: u8,
    ) -> Result<(), JsError> {
        match self.resolve_static(atom)? {
            Resolved::Local {
                reg,
                kind,
                init_pos,
                needs_tdz,
            } => {
                if let Some(rest) = self.ctx().virtual_rest
                    && rest.atom == atom
                    && !rest.length_only
                {
                    let header = u16::from(rest.obj_reg) | (u16::from(REST_MATERIALIZE) << 8);
                    self.emit_ext(ExtOp::RestParams, header, u32::from(rest.leading), span);
                    if dst != rest.obj_reg {
                        self.emit_mov(dst, rest.obj_reg, span);
                    }
                    return Ok(());
                }
                self.maybe_check_tdz(kind, init_pos, needs_tdz, at, reg, span);
                self.emit_mov(dst, reg, span);
            }
            Resolved::WideLocal {
                slot,
                kind,
                init_pos,
                needs_tdz,
            } => {
                self.emit_get_wide_local(dst, slot, span);
                self.maybe_check_tdz(kind, init_pos, needs_tdz, at, dst, span);
            }
            Resolved::Upval {
                index,
                kind,
                init_pos,
                needs_tdz,
            } => {
                if kind == BindingKind::Const
                    && !(needs_tdz && at < init_pos)
                    && let Some(value) = self.const_binding_value(atom, at)
                {
                    return self.emit_plain_const(dst, value, span);
                }
                self.emit_abx(Opcode::GetUpval, dst, index, span);
                if needs_tdz && kind.has_tdz() && at < init_pos {
                    let bit = (index < 64).then_some(1u64 << (index & 63));
                    if bit.is_none_or(|b| self.ctx().checked_upval_tdz & b == 0) {
                        self.emit_check_tdz(dst, span);
                        if let Some(b) = bit {
                            self.ctx_mut().checked_upval_tdz |= b;
                        }
                    }
                }
            }
            Resolved::Global if self.atoms.resolve(atom) == Some("undefined") => {
                self.emit_undefined(dst, span);
            }
            Resolved::Global => {
                let target = self.global_atom(atom);
                let idx = self.chunk_atom_idx(target)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
            }
            Resolved::Dynamic { .. } => return Err(dynamic_error()),
        }
        Ok(())
    }

    /// Whether `atom` is the global `undefined`, which no page can change or redeclare.
    pub(super) fn is_global_undefined(&mut self, atom: Atom) -> Result<bool, JsError> {
        Ok(self.atoms.resolve(atom) == Some("undefined")
            && matches!(self.resolve_name(atom)?, Resolved::Global))
    }

    /// Emits a folded constant out of line so `Option<Folded>` stays off
    /// `compile_expr_to`'s recursive stack frame in both native and Wasm builds.
    #[inline(never)]
    fn try_emit_folded(&mut self, dst: u8, expr: ExprId, span: Span) -> Result<bool, JsError> {
        if let Some(folded) = self.fold_expr(expr) {
            self.emit_folded(dst, &folded, span)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Compiles `expr` directly into register `dst`.
    pub(crate) fn compile_expr_to(&mut self, expr: ExprId, dst: u8) -> Result<(), JsError> {
        if expr.is_none() {
            let span = Span::default();
            self.emit_undefined(dst, span);
            return Ok(());
        }
        let node = self.arena.expr(expr);
        let span = node.span;
        let start = span.start;
        match &node.kind {
            ExprKind::Number(n) => return self.emit_number(dst, *n, span),
            ExprKind::Boolean(b) => {
                self.emit_bool(*b, dst, span);
                return Ok(());
            }
            ExprKind::Null => {
                self.emit_load_prim(PrimKind::Null, dst, span);
                return Ok(());
            }
            ExprKind::String(id) => return self.emit_pool_str(dst, *id, span),
            ExprKind::Identifier(atom) => {
                return self.emit_identifier_into(*atom, start, span, dst);
            }
            ExprKind::This => return self.emit_this(dst, span),
            _ => {}
        }
        let _guard = crate::nesting::guard()?;
        if self.must_spill(expr) {
            return self.compile_expr_spilled(expr, dst);
        }
        match &node.kind {
            ExprKind::Paren { inner } => {
                let inner = *inner;
                if self.try_emit_folded(dst, expr, span)? {
                    return Ok(());
                }
                self.compile_expr_to(inner, dst)
            }
            ExprKind::BigInt(id) => self.emit_bigint(dst, *id, span),
            ExprKind::RegExp { pattern, flags } => self.emit_regexp(dst, *pattern, *flags, span),
            ExprKind::Super => self.emit_this(dst, span),
            ExprKind::Array { elems } => self.emit_array_expr(dst, *elems, span),
            ExprKind::ConstArray(index) => self.emit_const_array_expr(dst, *index, span),
            ExprKind::Object { props } => self.emit_object_literal(dst, *props, span),
            ExprKind::Template { parts } => self.emit_template_ast(dst, *parts, span),
            ExprKind::TaggedTemplate { tag, parts } => {
                self.emit_tagged_template(dst, *tag, *parts, span)
            }
            ExprKind::Function(func) => self.emit_function_expr(expr, *func, dst, span),
            ExprKind::Arrow(func) => {
                self.compile_closure_into(*func, dst, span)?;
                self.emit_closure_default_name(expr, dst, span)
            }
            ExprKind::Class(class) => {
                self.compile_class_into(*class, dst, span)?;
                self.emit_closure_default_name(expr, dst, span)
            }
            ExprKind::Unary { op, arg } => {
                let (op, arg) = (*op, *arg);
                if self.try_emit_folded(dst, expr, span)? {
                    return Ok(());
                }
                if matches!(self.arena.expr(arg).kind, ExprKind::Unary { .. })
                    && self.chain_length(expr, chains::ChainLink::Unary) > CHAIN_LOOP_THRESHOLD
                {
                    self.emit_unary_chain(dst, expr)
                } else {
                    self.emit_unary(dst, op, arg, span)
                }
            }
            ExprKind::Update { op, prefix, arg } => {
                self.emit_update_ast(dst, *op, *prefix, *arg, span)
            }
            ExprKind::Binary { op, left, right } => {
                let (op, left, right) = (*op, *left, *right);
                if self.try_emit_folded(dst, expr, span)? {
                    return Ok(());
                }
                if op == BinaryOp::Add && self.try_emit_add_chain(dst, expr, span)? {
                    return Ok(());
                }
                if op == BinaryOp::Exp
                    && self.chain_length(expr, chains::ChainLink::Exp) > CHAIN_LOOP_THRESHOLD
                {
                    return self.emit_exp_chain(dst, expr);
                }
                if matches!(self.arena.expr(left).kind, ExprKind::Binary { .. })
                    && self.chain_length(expr, chains::ChainLink::Binary) > CHAIN_LOOP_THRESHOLD
                {
                    return self.emit_binary_chain(dst, expr, span);
                }
                self.emit_binary(dst, op, left, right, span)
            }
            ExprKind::Logical { op, left, right } => {
                if (*op == LogicalOp::Nullish || !is_boolean_expr(self.arena, *left))
                    && matches!(self.arena.expr(*left).kind, ExprKind::Logical { .. })
                    && self.chain_length(expr, chains::ChainLink::Logical) > CHAIN_LOOP_THRESHOLD
                {
                    return self.emit_logical_chain(dst, expr, span);
                }
                self.emit_logical(dst, *op, *left, *right, span)
            }
            ExprKind::Assign { op, target, value } => {
                self.emit_assign(dst, *op, *target, *value, span)
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                if matches!(
                    self.arena.expr(*alternate).kind,
                    ExprKind::Conditional { .. }
                ) && self.chain_length(expr, chains::ChainLink::Conditional)
                    > CHAIN_LOOP_THRESHOLD
                {
                    self.emit_conditional_chain(dst, expr)
                } else {
                    self.emit_conditional(dst, *test, *consequent, *alternate, span)
                }
            }
            ExprKind::Sequence { items } => self.emit_sequence(dst, *items, span),
            ExprKind::Member {
                object,
                property,
                optional,
            } => {
                let plain = !*optional
                    && !matches!(
                        self.arena.expr(*object).kind,
                        ExprKind::Member { .. } | ExprKind::Call { .. }
                    );
                if plain {
                    self.emit_member_into(dst, *object, *property, span)
                } else if *optional || self.chain_needs_optional(expr) {
                    self.emit_optional_chain(expr, dst)
                } else if self.chain_length(expr, chains::ChainLink::Member) > CHAIN_LOOP_THRESHOLD
                {
                    self.emit_member_chain(dst, expr, span)
                } else {
                    self.emit_member_into(dst, *object, *property, span)
                }
            }
            ExprKind::Call {
                callee,
                args,
                optional,
            } => {
                let span = self.arena.expr(*callee).span;
                if self.call_needs_optional(expr, *callee, *optional) {
                    self.emit_optional_chain(expr, dst)
                } else if let ExprKind::Member {
                    object,
                    property,
                    optional: false,
                } = self.arena.expr(*callee).kind
                    && matches!(self.arena.expr(object).kind, ExprKind::Super)
                {
                    self.emit_super_call_method(dst, property, *args, span)
                } else if let ExprKind::Member {
                    object,
                    property: MemberProp::Expr(key_expr),
                    optional: false,
                } = self.arena.expr(*callee).kind
                    && !self.args_have_spread(*args)
                {
                    self.emit_computed_method_call(dst, object, key_expr, *args, span)
                } else if let ExprKind::Member {
                    object,
                    property: MemberProp::Private(raw),
                    optional: false,
                } = self.arena.expr(*callee).kind
                    && !self.args_have_spread(*args)
                {
                    self.emit_private_method_call(dst, object, raw, *args, span)
                } else {
                    self.emit_call_into(dst, *callee, *args, span)
                }
            }
            ExprKind::New { callee, args } => {
                let span = Span::new(span.start, self.arena.expr(*callee).span.end);
                self.emit_new(dst, *callee, *args, span)
            }
            ExprKind::Spread { arg } => self.compile_expr_to(*arg, dst),
            ExprKind::Yield { arg, delegate } => self.emit_yield(dst, *arg, *delegate, span),
            ExprKind::Await { arg } => self.emit_await(dst, *arg, span),
            ExprKind::ImportCall { args } => self.emit_import_call(dst, *args, span),
            ExprKind::MetaProperty { property, .. } => self.emit_meta(dst, *property, span),
            ExprKind::PrivateName(_) => {
                self.emit_undefined(dst, span);
                Ok(())
            }
            _ => unreachable!(),
        }
    }

    /// Compiles an expression whose value is discarded.
    #[optimize(size)]
    pub(crate) fn emit_discard_expr(&mut self, expr: ExprId) -> Result<(), JsError> {
        if expr.is_none() {
            return Ok(());
        }
        let node = self.arena.expr(expr);
        let span = node.span;
        match &node.kind {
            ExprKind::Paren { inner } => return self.emit_discard_expr(*inner),
            ExprKind::Update { op, arg, .. } => {
                if self.emit_update_discard_maybe(*op, *arg, span)? {
                    return Ok(());
                }
                // Without a use for the old value, `x++` is `++x` and converts it only once.
                let mark = self.temp_mark();
                let dst = self.alloc_temp(span)?;
                self.emit_update_ast(dst, *op, true, *arg, span)?;
                self.free_temps(mark);
                return Ok(());
            }
            ExprKind::Assign { op, target, value } => {
                return self.emit_discard_assign(*target, *op, *value, span);
            }
            ExprKind::Call {
                callee,
                args,
                optional: false,
            } if self.is_method_call(*callee) && !self.chain_needs_optional(*callee) => {
                let mark = self.temp_mark();
                let span = self.arena.expr(*callee).span;
                self.emit_method_window(*callee, *args, span)?;
                self.free_temps(mark);
                return Ok(());
            }
            _ => {}
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.compile_expr_to(expr, dst)?;
        self.free_temps(mark);
        Ok(())
    }

    fn emit_sequence(&mut self, dst: u8, items: Range, span: Span) -> Result<(), JsError> {
        let list = self.arena.expr_items(items);
        let Some((last, rest)) = list.split_last() else {
            self.emit_undefined(dst, span);
            return Ok(());
        };
        for &item in rest {
            self.emit_discard_expr(item)?;
        }
        self.compile_expr_to(*last, dst)
    }
    fn emit_conditional(
        &mut self,
        dst: u8,
        test: ExprId,
        consequent: ExprId,
        alternate: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let else_label = self.new_label();
        let end_label = self.new_label();
        self.emit_branch_false(test, else_label, span)?;
        self.compile_expr_to(consequent, dst)?;
        self.emit_jmp_label(end_label, span);
        self.bind_label(else_label);
        self.compile_expr_to(alternate, dst)?;
        self.bind_label(end_label);
        Ok(())
    }
    pub(crate) fn emit_logical(
        &mut self,
        dst: u8,
        op: LogicalOp,
        left: ExprId,
        right: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        if op != LogicalOp::Nullish && is_boolean_expr(self.arena, left) {
            let decided = op == LogicalOp::Or;
            let decided_label = self.new_label();
            let end_label = self.new_label();
            self.emit_branch(left, decided_label, decided, span)?;
            if is_boolean_expr(self.arena, right) {
                self.emit_branch(right, decided_label, decided, span)?;
                self.emit_bool(!decided, dst, span);
            } else {
                self.compile_expr_to(right, dst)?;
            }
            self.emit_jmp_label(end_label, span);
            self.bind_label(decided_label);
            self.emit_bool(decided, dst, span);
            self.bind_label(end_label);
            return Ok(());
        }
        let end = self.new_label();
        self.compile_expr_to(left, dst)?;
        self.emit_logical_jump(op, dst, end, span);
        self.compile_expr_to(right, dst)?;
        self.bind_label(end);
        Ok(())
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn emit_unary_chain(&mut self, dst: u8, root: ExprId) -> Result<(), JsError> {
        let span = self.arena.expr(root).span;
        let mark = self.temp_mark();
        let work = if self.is_scratch_reg(dst) {
            dst
        } else {
            self.alloc_temp(span)?
        };
        let result = (|| -> Result<(), JsError> {
            let mut ops: Vec<(UnaryOp, Span)> = Vec::new();
            let mut cur = root;
            loop {
                let node = self.arena.expr(cur);
                let ExprKind::Unary { op, arg } = node.kind else {
                    break;
                };
                if !matches!(self.arena.expr(arg).kind, ExprKind::Unary { .. }) {
                    self.emit_unary(work, op, arg, node.span)?;
                    break;
                }
                ops.push((op, node.span));
                cur = arg;
            }
            for &(op, span) in ops.iter().rev() {
                self.emit_unary_in_place(work, op, span);
            }
            Ok(())
        })();
        if result.is_ok() && work != dst {
            self.emit_mov(dst, work, span);
        }
        self.free_temps(mark);
        result
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn emit_unary_in_place(&mut self, dst: u8, op: UnaryOp, span: Span) {
        match op {
            UnaryOp::Plus => self.emit_ext(ExtOp::Pos, u16::from(dst), u32::from(dst), span),
            UnaryOp::Minus => self.emit_abx(Opcode::Neg, dst, u16::from(dst), span),
            UnaryOp::BitNot => self.emit_ext(ExtOp::BitNot, u16::from(dst), u32::from(dst), span),
            UnaryOp::Not => self.emit_abx(Opcode::Not, dst, u16::from(dst), span),
            UnaryOp::Void => self.emit_undefined(dst, span),
            UnaryOp::Typeof => self.emit_ext(ExtOp::TypeOf, u16::from(dst), u32::from(dst), span),
            UnaryOp::Delete => self.emit_bool(true, dst, span),
        }
    }

    #[optimize(size)]
    fn emit_unary(&mut self, dst: u8, op: UnaryOp, arg: ExprId, span: Span) -> Result<(), JsError> {
        match op {
            UnaryOp::Delete => self.emit_delete(dst, arg, span),
            UnaryOp::Void => {
                self.emit_discard_expr(arg)?;
                self.emit_undefined(dst, span);
                Ok(())
            }
            UnaryOp::Typeof => self.emit_typeof(dst, arg, span),
            UnaryOp::Not => {
                let inner = unwrap_paren(self.arena, arg);
                match self.arena.expr(inner).kind {
                    ExprKind::Unary {
                        op: UnaryOp::Not,
                        arg: inner2,
                    } if is_boolean_expr(self.arena, inner2) => {
                        return self.compile_expr_to(inner2, dst);
                    }
                    ExprKind::Binary {
                        op: bin_op,
                        left,
                        right,
                    } if matches!(
                        bin_op,
                        BinaryOp::StrictEq | BinaryOp::StrictNeq | BinaryOp::Eq | BinaryOp::Neq
                    ) =>
                    {
                        let inverted = match bin_op {
                            BinaryOp::StrictEq => BinaryOp::StrictNeq,
                            BinaryOp::StrictNeq => BinaryOp::StrictEq,
                            BinaryOp::Eq => BinaryOp::Neq,
                            _ => BinaryOp::Eq,
                        };
                        return self.emit_binary(dst, inverted, left, right, span);
                    }
                    ExprKind::Logical {
                        op: log_op @ (LogicalOp::And | LogicalOp::Or),
                        left,
                        right,
                    } if is_boolean_expr(self.arena, left)
                        && is_boolean_expr(self.arena, right) =>
                    {
                        let decided = log_op == LogicalOp::Or;
                        let decided_label = self.new_label();
                        let end_label = self.new_label();
                        self.emit_branch(left, decided_label, decided, span)?;
                        self.emit_branch(right, decided_label, decided, span)?;
                        self.emit_bool(decided, dst, span);
                        self.emit_jmp_label(end_label, span);
                        self.bind_label(decided_label);
                        self.emit_bool(!decided, dst, span);
                        self.bind_label(end_label);
                        return Ok(());
                    }
                    _ => {}
                }
                let mark = self.temp_mark();
                let reg = self.operand_reg_or_scratch(arg, dst)?;
                self.emit_abx(Opcode::Not, dst, reg as u16, span);
                self.free_temps(mark);
                Ok(())
            }
            UnaryOp::Plus | UnaryOp::Minus | UnaryOp::BitNot => {
                let mark = self.temp_mark();
                let reg = self.operand_reg_or_scratch(arg, dst)?;
                if op == UnaryOp::Minus {
                    self.emit_abx(Opcode::Neg, dst, reg as u16, span);
                } else {
                    let ext = if op == UnaryOp::Plus {
                        ExtOp::Pos
                    } else {
                        ExtOp::BitNot
                    };
                    self.emit_ext(ext, dst as u16, reg as u32, span);
                }
                self.free_temps(mark);
                Ok(())
            }
        }
    }
    #[optimize(size)]
    fn emit_delete(&mut self, dst: u8, arg: ExprId, span: Span) -> Result<(), JsError> {
        let node = self.arena.expr(arg);
        match &node.kind {
            ExprKind::Member {
                object,
                property,
                optional: false,
            } if matches!(self.arena.expr(*object).kind, ExprKind::Super) => {
                self.emit_delete_super(dst, *property, span)
            }
            ExprKind::Member {
                object,
                property,
                optional,
            } => {
                let mark = self.temp_mark();
                let obj = self.alloc_temp(span)?;
                let short = self.chain_needs_optional(arg).then(|| self.new_label());
                if let Some(label) = short {
                    self.emit_chain_node(*object, obj, None, label)?;
                    if *optional {
                        self.emit_ext_nullish_jump(ExtOp::JmpIfNullish, obj, label, span);
                    }
                } else {
                    self.compile_expr_to(*object, obj)?;
                }
                let result = match property {
                    MemberProp::Ident(atom) | MemberProp::Private(atom) => {
                        let atom_idx = self.chunk_atom_idx(*atom)?;
                        let payload = obj as u32 | ((atom_idx as u32) << 8);
                        self.emit_ext(ExtOp::DeleteProp, dst as u16, payload, span);
                        Ok(())
                    }
                    MemberProp::Expr(key) => {
                        let key_reg = self.alloc_temp(span)?;
                        self.compile_expr_to(*key, key_reg)?;
                        self.emit_ext(
                            ExtOp::DeleteElem,
                            dst as u16,
                            obj as u32 | ((key_reg as u32) << 8),
                            span,
                        );
                        Ok(())
                    }
                };
                if let Some(label) = short {
                    let end = self.new_label();
                    self.emit_jmp_label(end, span);
                    self.bind_label(label);
                    self.emit_bool(true, dst, span);
                    self.bind_label(end);
                }
                self.free_temps(mark);
                result
            }
            ExprKind::Identifier(atom) => self.emit_delete_name(*atom, dst, span),
            ExprKind::Paren { inner } => self.emit_delete(dst, *inner, span),
            _ => {
                self.emit_discard_expr(arg)?;
                self.emit_bool(true, dst, span);
                Ok(())
            }
        }
    }
    #[optimize(size)]
    fn emit_typeof(&mut self, dst: u8, arg: ExprId, span: Span) -> Result<(), JsError> {
        let inner = unwrap_paren(self.arena, arg);
        if let ExprKind::Identifier(atom) = &self.arena.expr(inner).kind {
            let atom = *atom;
            let arg_span = self.arena.expr(inner).span;
            match self.resolve_name(atom)? {
                Resolved::Dynamic { depth } => {
                    return self.emit_dynamic_typeof(atom, depth, dst, span, arg_span);
                }
                Resolved::Global => {
                    let target = self.global_atom(atom);
                    let atom_idx = self.chunk_atom_idx(target)?;
                    self.emit_ext(ExtOp::TypeOfGlobal, dst as u16, atom_idx as u32, span);
                    return Ok(());
                }
                _ => {}
            }
        }
        let mark = self.temp_mark();
        let reg = self.operand_reg_or_scratch(arg, dst)?;
        self.emit_ext(ExtOp::TypeOf, dst as u16, reg as u32, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn operand_reg(&mut self, expr: ExprId) -> Result<(u8, u16), JsError> {
        let mark = self.temp_mark();
        if let Some(reg) = self.try_direct_local(expr)? {
            return Ok((reg, mark));
        }
        let span = self.arena.expr(expr).span;
        let dst = self.alloc_temp(span)?;
        self.compile_expr_to(expr, dst)?;
        Ok((dst, mark))
    }
    #[optimize(size)]
    pub(crate) fn try_direct_local(&mut self, expr: ExprId) -> Result<Option<u8>, JsError> {
        let id = unwrap_paren(self.arena, expr);
        let node = self.arena.expr(id);
        match node.kind {
            ExprKind::Identifier(atom) => {
                if self.ctx().virtual_rest.is_some_and(|r| r.atom == atom) {
                    return Ok(None);
                }
                match self.resolve_direct_local(atom, true)? {
                    Some((reg, kind, init_pos, needs_tdz)) => {
                        self.maybe_check_tdz(
                            kind,
                            init_pos,
                            needs_tdz,
                            node.span.start,
                            reg,
                            node.span,
                        );
                        Ok(Some(reg))
                    }
                    None => Ok(None),
                }
            }
            ExprKind::Member { .. } if self.is_arguments_length(id) => {
                Ok(self.ctx().arguments_length_reg)
            }
            ExprKind::Member { .. }
                if self.virtual_rest_length(id).is_some_and(|r| r.length_only) =>
            {
                Ok(self.ctx().virtual_rest.map(|r| r.obj_reg))
            }
            ExprKind::This => {
                if self.ctx().checks_uninitialized_this && !self.ctx().this_initialized {
                    return Ok(None);
                }
                Ok(self
                    .resolve_direct_local(self.atom_this, false)?
                    .map(|(reg, ..)| reg))
            }
            // The value of these is what the local holds afterwards.
            ExprKind::Update {
                op,
                prefix: true,
                arg,
            } => {
                let reg = self.writable_local(unwrap_paren(self.arena, arg))?;
                if let Some(reg) = reg {
                    let imm = super_ops::update_imm(op);
                    self.emit_abci(Opcode::UpdateNumeric, reg, reg, imm, node.span);
                }
                Ok(reg)
            }
            ExprKind::Assign { op, target, value }
                if op == AssignOp::Assign || compound_binary(op).is_some() =>
            {
                let reg = self.writable_local(unwrap_paren(self.arena, target))?;
                if reg.is_some() {
                    self.emit_discard_assign(target, op, value, node.span)?;
                }
                Ok(reg)
            }
            ExprKind::Binary {
                op: BinaryOp::BitOr,
                left,
                right,
            } if self.is_int_already(left, right) => self.try_direct_local(left),
            _ => Ok(None),
        }
    }
    #[optimize(size)]
    fn emit_binary(
        &mut self,
        dst: u8,
        op: BinaryOp,
        left: ExprId,
        right: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        if op == BinaryOp::In
            && let ExprKind::PrivateName(atom) = self.arena.expr(left).kind
        {
            let mark = self.temp_mark();
            let obj = self.alloc_temp(span)?;
            let result = self
                .compile_expr_to(right, obj)
                .and_then(|_| self.emit_private_has(dst, obj, atom, span));
            self.free_temps(mark);
            return result;
        }
        if matches!(
            op,
            BinaryOp::Eq | BinaryOp::Neq | BinaryOp::StrictEq | BinaryOp::StrictNeq
        ) && self.emit_typeof_eq(dst, op, left, right, span)?
        {
            return Ok(());
        }
        if self.emit_cut(dst, (op, left, right), span)? {
            return Ok(());
        }
        if op == BinaryOp::Mod && self.emit_mul_mod(dst, left, right, span)? {
            return Ok(());
        }
        if let Some(spec) = binary_const_op(op) {
            if let Some(value) = self.const_expr_value(right) {
                let mark = self.temp_mark();
                let lreg = self.binary_left_operand(left, right, dst, span)?;
                if self.emit_add_sub_imm(dst, op, lreg, value, span) {
                    self.free_temps(mark);
                    return Ok(());
                }
                let result = self.emit_binary_const(dst, spec, lreg, value, false, span);
                self.free_temps(mark);
                return result;
            }
            if let Some(value) = self.const_expr_value(left) {
                let mark = self.temp_mark();
                let rreg = self.operand_reg_or_scratch(right, dst)?;
                let result = self.emit_binary_const(dst, spec, rreg, value, true, span);
                self.free_temps(mark);
                return result;
            }
        }
        let mark = self.temp_mark();
        let left_reg = self.binary_left_operand(left, right, dst, span)?;
        let right_reg = if left_reg != dst && self.is_scratch_reg(dst) {
            self.operand_reg_or_scratch(right, dst)?
        } else {
            self.operand_reg(right)?.0
        };
        self.emit_binary_regs(dst, op, left_reg, right_reg, span);
        self.free_temps(mark);
        Ok(())
    }
    #[optimize(size)]
    fn emit_binary_const(
        &mut self,
        dst: u8,
        spec: BinaryConstOp,
        reg: u8,
        value: Value,
        const_left: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let commutative = matches!(
            spec,
            BinaryConstOp::BitAnd
                | BinaryConstOp::BitOr
                | BinaryConstOp::BitXor
                | BinaryConstOp::Mul
        );
        if (!const_left || commutative)
            && let Some(op) = imm_opcode(spec)
            && let Some(imm) = const_u8(value)
        {
            self.emit_abc(op, dst, reg, imm as u8, span);
            return Ok(());
        }
        let idx = self.intern_const(value)?;
        let sub = spec as u8 | if const_left { BINARY_CONST_LEFT } else { 0 };
        self.emit_abc(Opcode::BinaryConst, dst, reg, sub, span);
        self.emit(idx, span);
        Ok(())
    }

    pub(crate) fn const_expr_value(&mut self, expr: ExprId) -> Option<Value> {
        let arena = self.arena;
        let id = unwrap_paren(arena, expr);
        let at = arena.expr(id).span.start;
        match arena.expr(id).kind {
            ExprKind::Number(number) => Some(Value::from_number(number)),
            ExprKind::Boolean(value) => Some(crate::compiler::const_fold::bool_value(value)),
            ExprKind::Null => Some(Value::NULL),
            ExprKind::Identifier(atom) => self.const_binding_value(atom, at),
            ExprKind::Unary { .. } | ExprKind::Binary { .. } => {
                if let Some(folded) = self.fold_expr(id) {
                    return folded_to_value(folded);
                }
                self.eval_const_expr(id, self.cur)
            }
            _ => None,
        }
    }

    // Subtraction cannot use addition of a negated immediate: the left operand
    // may concatenate strings under + or observe a different coercion hint.
    pub(crate) fn add_imm(&mut self, op: BinaryOp, right: ExprId) -> Option<i8> {
        if op != BinaryOp::Add {
            return None;
        }
        self.const_expr_value(right)?.as_i32()?.try_into().ok()
    }
    pub(super) fn prepare_binary_left(
        &mut self,
        left: ExprId,
        right: ExprId,
        span: Span,
    ) -> Result<u8, JsError> {
        let direct = self.try_direct_local(left)?;
        let Some(reg) = direct else {
            return Ok(self.operand_reg(left)?.0);
        };
        if self.may_change_local(left, right)? {
            let tmp = self.alloc_temps(1, span)?;
            self.emit_mov(tmp, reg, span);
            return Ok(tmp);
        }
        Ok(reg)
    }
    pub(crate) fn emit_binary_regs(
        &mut self,
        dst: u8,
        op: BinaryOp,
        left: u8,
        right: u8,
        span: Span,
    ) {
        if let Some(code) = binary_opcode(op) {
            self.emit_abc(code, dst, left, right, span);
            return;
        }
        if let Some(ext) = binary_ext(op) {
            let payload = left as u32 | ((right as u32) << 8);
            self.emit_ext(ext, dst as u16, payload, span);
            return;
        }
        self.emit_abc(Opcode::Add, dst, left, right, span);
    }

    fn member_object_reg(&mut self, object: ExprId, dst: u8) -> Result<u8, JsError> {
        if let Some(reg) = self.try_direct_local(object)? {
            return Ok(reg);
        }
        self.compile_expr_to(object, dst)?;
        Ok(dst)
    }
    #[optimize(size)]
    fn emit_member_into(
        &mut self,
        dst: u8,
        object: ExprId,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(reg) = self.ctx().arguments_length_reg
            && let MemberProp::Ident(atom) = property
            && atom == Atom::LENGTH
            && matches!(
                self.arena.expr(unwrap_paren(self.arena, object)).kind,
                ExprKind::Identifier(name) if name == self.atom_arguments
            )
        {
            if dst != reg {
                self.emit_mov(dst, reg, span);
            }
            return Ok(());
        }
        if let MemberProp::Ident(atom) = property
            && atom == Atom::LENGTH
            && let Some(rest) = self.is_virtual_rest_ident(object)
        {
            if rest.length_only {
                if dst != rest.obj_reg {
                    self.emit_mov(dst, rest.obj_reg, span);
                }
                return Ok(());
            }
            let header = u16::from(dst) | (u16::from(rest.obj_reg) << 8);
            self.emit_ext(
                ExtOp::GetArgumentsLength,
                header,
                u32::from(rest.leading),
                span,
            );
            return Ok(());
        }
        if matches!(self.arena.expr(object).kind, ExprKind::Super) {
            return self.emit_super_member_get(dst, property, span);
        }
        match property {
            MemberProp::Ident(atom) => {
                let obj = self.member_object_reg(object, dst)?;
                self.emit_atom_get(dst, obj, atom, true, span)
            }
            MemberProp::Private(atom) => {
                let obj = self.member_object_reg(object, dst)?;
                self.emit_private_get(dst, obj, atom, span)
            }
            MemberProp::Expr(key_expr) => {
                if let Some(list_reg) = self.indexed_arguments_reg(object) {
                    return self.emit_get_argument(dst, list_reg, key_expr, span);
                }
                if let Some(rest) = self.is_virtual_rest_ident(object)
                    && !rest.length_only
                {
                    return self.emit_get_rest_element(dst, rest, key_expr, span);
                }
                self.emit_element(dst, (object, key_expr), false, span, span)
            }
        }
    }
    #[optimize(size)]
    fn emit_yield(
        &mut self,
        dst: u8,
        arg: ExprId,
        delegate: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let src = self.alloc_temp(span)?;
        if arg.is_none() {
            self.emit_undefined(src, span);
        } else {
            self.compile_expr_to(arg, src)?;
        }
        let op = if delegate {
            ExtOp::YieldStar
        } else {
            ExtOp::Yield
        };
        self.emit_yield_with_cleanup(op, dst, src, span)?;
        self.free_temps(mark);
        Ok(())
    }
    fn emit_await(&mut self, dst: u8, arg: ExprId, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let src = self.alloc_temp(span)?;
        self.compile_expr_to(arg, src)?;
        self.free_temps(mark);
        self.emit_await_op(dst, src, span);
        Ok(())
    }
    fn emit_meta(&mut self, dst: u8, property: Atom, span: Span) -> Result<(), JsError> {
        if self.atoms.resolve(property) == Some("meta") {
            if let Some(module) = self.module {
                let idx = self.chunk_atom_idx(module.meta)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
                return Ok(());
            }
            self.emit_ext(ExtOp::GetImportMeta, dst as u16, 0, span);
            return Ok(());
        }
        // A class initializer is its own function, so it must not see the outer `new.target`.
        let new_target = self.atom_new_target;
        if self.ctx().class_init || matches!(self.resolve_name(new_target)?, Resolved::Global) {
            self.emit_undefined(dst, span);
            return Ok(());
        }
        self.emit_identifier_into(new_target, span.start, span, dst)
    }
}
