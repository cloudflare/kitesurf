// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `super` operations, function name inference, and shared call helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{Binding, BindingKind, NameList, Resolved, pattern_names};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExcludedKey {
    Atom(Atom),
    Reg(u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SuperSite {
    ObjectMethod,
    ClassInstance,
    ClassStatic,
    NullBase,
    Unknown,
}

impl<'a> Compiler<'a> {
    pub(crate) fn emit_load_named_global(
        &mut self,
        dst: u8,
        name: &str,
        span: Span,
    ) -> Result<(), JsError> {
        let atom = self.atoms.intern(name);
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
        Ok(())
    }

    pub(crate) fn emit_get_named_prop(
        &mut self,
        dst: u8,
        obj: u8,
        name: &str,
        span: Span,
    ) -> Result<(), JsError> {
        let atom = self.atoms.intern(name);
        if let Some(slot) = self.reusable_ic_slot(atom) {
            self.emit_abc(Opcode::GetPropIc, dst, obj, slot, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.emit_atom_key_const(atom, key, span)?;
        self.emit_abc(Opcode::GetElem, dst, obj, key, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_global_method_call(
        &mut self,
        global: &str,
        method: &str,
        dst: u8,
        args: &[u8],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let argc = args.len() as u8;
        let base = self.alloc_temps(2 + u16::from(argc), span)?;
        let obj = self.alloc_temp(span)?;
        self.emit_load_named_global(obj, global, span)?;
        self.emit_get_named_prop(base, obj, method, span)?;
        self.emit_undefined(base + 1, span);
        for (index, &arg) in args.iter().enumerate() {
            self.emit_mov(base + 2 + index as u8, arg, span);
        }
        self.emit_abc(Opcode::Call, base, argc, 0, span);
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_reflect(
        &mut self,
        method: &str,
        dst: u8,
        args: &[u8],
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_global_method_call("Reflect", method, dst, args, span)
    }

    fn emit_object_call(
        &mut self,
        method: &str,
        dst: u8,
        args: &[u8],
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_global_method_call("Object", method, dst, args, span)
    }

    pub(crate) fn emit_raise_type_error(&mut self, span: Span) -> Result<(), JsError> {
        self.emit_throw_named_error("TypeError", span)
    }

    pub(crate) fn emit_throw_reference_error(&mut self, span: Span) -> Result<(), JsError> {
        self.emit_throw_named_error("ReferenceError", span)
    }

    fn emit_throw_named_error(&mut self, name: &str, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        let ctor = self.alloc_temp(span)?;
        self.emit_load_named_global(ctor, name, span)?;
        self.emit_mov(base, ctor, span);
        self.emit_undefined(base + 1, span);
        self.emit_abc(Opcode::Call, base, 0, 0, span);
        self.emit_ext(ExtOp::Throw, base as u16, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_define_data_prop_atom(
        &mut self,
        target: u8,
        value: u8,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let atom_idx = self.chunk_atom_idx(atom)?;
        let payload = target as u32 | ((value as u32) << 8) | ((atom_idx as u32) << 16);
        self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
        Ok(())
    }

    /// Defines the own `name` property with the standard function attributes.
    pub(crate) fn emit_define_function_name(
        &mut self,
        value_reg: u8,
        name: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        let name_atom = self.atoms.intern("name");
        self.emit_atom_key_const(name_atom, key, span)?;
        let name_val = self.alloc_temp(span)?;
        self.emit_atom_key_const(name, name_val, span)?;
        let desc = self.alloc_temp(span)?;
        self.emit_abx(Opcode::NewObject, desc, 0, span);
        let value_atom = self.atoms.intern("value");
        self.emit_define_data_prop_atom(desc, name_val, value_atom, span)?;
        let falsity = self.alloc_temp(span)?;
        self.emit_bool(false, falsity, span);
        let truth = self.alloc_temp(span)?;
        self.emit_bool(true, truth, span);
        for (atom_name, value) in [
            ("writable", falsity),
            ("enumerable", falsity),
            ("configurable", truth),
        ] {
            let atom = self.atoms.intern(atom_name);
            self.emit_define_data_prop_atom(desc, value, atom, span)?;
        }
        self.emit_object_call("defineProperty", value_reg, &[value_reg, key, desc], span)?;
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_closure_default_name(
        &mut self,
        expr: ExprId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let id = super::unwrap_paren(self.arena, expr);
        let name = match &self.arena.expr(id).kind {
            ExprKind::Function(func) => self.arena.functions[func.0 as usize].name,
            ExprKind::Arrow(_) => None,
            ExprKind::Class(class) => {
                let named = self.arena.classes[class.0 as usize].name;
                if named.is_none() && !self.is_anonymous_function_definition(expr) {
                    return Ok(());
                }
                named
            }
            _ => return Ok(()),
        };
        let atom = name.unwrap_or_else(|| self.atoms.intern(""));
        self.emit_define_function_name(dst, atom, span)
    }

    pub(crate) fn emit_check_object(&mut self, reg: u8, span: Span) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let args = self.alloc_temps(3, span)?;
        let obj = self.alloc_temp(span)?;
        self.emit_load_named_global(obj, "Object", span)?;
        self.emit_mov(args, obj, span);
        self.emit_undefined(args + 1, span);
        self.emit_mov(args + 2, reg, span);
        self.emit_abc(Opcode::Call, args, 1, 0, span);
        let cmp = self.alloc_temp(span)?;
        self.emit_abc(Opcode::StrictEq, cmp, args, reg, span);
        let ok = self.new_label();
        self.emit_jmp_if_true_label(cmp, ok, span);
        self.emit_raise_type_error(span)?;
        self.bind_label(ok);
        self.free_temps(mark);
        Ok(())
    }

    fn enclosing_method_fid(&self) -> Option<(FnId, Option<ClassId>)> {
        let mut cursor = Some(self.cur);
        while let Some(index) = cursor {
            let ctx = &self.funcs[index];
            cursor = ctx.parent;
            if (ctx.flags & ChunkFlags::ARROW) != 0 {
                continue;
            }
            let span = ctx.source_span;
            let fid = self
                .arena
                .functions
                .iter()
                .position(|func| func.span.start == span.start && func.span.end == span.end)?;
            let fid = FnId(fid as u32);
            let class_id = self.arena.classes.iter().position(|class| {
                self.arena.class_elems(class.elems).iter().any(
                    |elem| matches!(elem, ClassElementAst::Method { func, .. } if *func == fid),
                )
            });
            return Some((fid, class_id.map(|idx| ClassId(idx as u32))));
        }
        None
    }

    fn classify_super_site(&self) -> SuperSite {
        let Some((fid, class_id)) = self.enclosing_method_fid() else {
            return SuperSite::Unknown;
        };
        let Some(class_id) = class_id else {
            let is_object = self
                .arena
                .props
                .iter()
                .any(|prop| matches!(prop, PropAst::Method { func, .. } if *func == fid));
            return if is_object {
                SuperSite::ObjectMethod
            } else {
                SuperSite::Unknown
            };
        };
        let class = &self.arena.classes[class_id.0 as usize];
        let null_heritage = !class.heritage.is_none() && {
            let heritage = super::unwrap_paren(self.arena, class.heritage);
            matches!(self.arena.expr(heritage).kind, ExprKind::Null)
        };
        for elem in self.arena.class_elems(class.elems) {
            if let ClassElementAst::Method {
                func, is_static, ..
            } = elem
                && *func == fid
            {
                if *is_static {
                    return SuperSite::ClassStatic;
                }
                return if null_heritage {
                    SuperSite::NullBase
                } else {
                    SuperSite::ClassInstance
                };
            }
        }
        SuperSite::Unknown
    }

    pub(crate) fn is_private_method_here(&self, atom: Atom) -> bool {
        let Some((_, Some(class_id))) = self.enclosing_method_fid() else {
            return false;
        };
        let class = &self.arena.classes[class_id.0 as usize];
        self.arena.class_elems(class.elems).iter().any(|elem| {
            matches!(elem, ClassElementAst::Method {
                key: PropKey::Private(name),
                kind: MethodKind::Method,
                ..
            } if *name == atom)
        })
    }

    fn super_this_uninitialized(&self, at: u32) -> bool {
        if (self.ctx().flags & ChunkFlags::DERIVED_CTOR) == 0 {
            return false;
        }
        let span = self.ctx().source_span;
        self.arena.exprs.iter().all(|expr| {
            expr.span.start < span.start
                || expr.span.start >= at
                || !matches!(&expr.kind, ExprKind::Call { callee, .. }
                    if matches!(self.arena.expr(*callee).kind, ExprKind::Super))
        })
    }

    fn emit_super_receiver(&mut self, recv: u8, span: Span) -> Result<(), JsError> {
        if self.super_this_uninitialized(span.start) {
            self.emit_throw_reference_error(span)?;
        }
        self.emit_this(recv, span)
    }

    fn emit_super_get_proto(&mut self, dst: u8, obj: u8, span: Span) -> Result<(), JsError> {
        self.emit_reflect("getPrototypeOf", dst, &[obj], span)
    }

    fn emit_super_base(
        &mut self,
        dst: u8,
        recv: u8,
        site: SuperSite,
        span: Span,
    ) -> Result<(), JsError> {
        if site == SuperSite::NullBase {
            self.emit_load_prim(PrimKind::Null, dst, span);
            return Ok(());
        }
        if site != SuperSite::ClassInstance {
            return self.emit_super_get_proto(dst, recv, span);
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        let constructor = self.atoms.intern("constructor");
        self.emit_atom_key_const(constructor, key, span)?;
        let desc = self.alloc_temp(span)?;
        self.emit_object_call("getOwnPropertyDescriptor", desc, &[recv, key], span)?;
        let undef = self.alloc_temp(span)?;
        self.emit_load_prim(PrimKind::Undefined, undef, span);
        let cmp = self.alloc_temp(span)?;
        self.emit_abc(Opcode::StrictEq, cmp, desc, undef, span);
        let no_own = self.new_label();
        let done = self.new_label();
        self.emit_jmp_if_true_label(cmp, no_own, span);
        self.emit_super_get_proto(dst, recv, span)?;
        self.emit_jmp_label(done, span);
        self.bind_label(no_own);
        let mid = self.alloc_temp(span)?;
        self.emit_super_get_proto(mid, recv, span)?;
        self.emit_super_get_proto(dst, mid, span)?;
        self.bind_label(done);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_key_register(
        &mut self,
        property: MemberProp,
        span: Span,
    ) -> Result<(u8, bool), JsError> {
        let key = self.alloc_temp(span)?;
        match property {
            MemberProp::Ident(atom) => {
                self.emit_atom_key_const(atom, key, span)?;
                Ok((key, false))
            }
            MemberProp::Private(_) => Err(JsError::syntax("invalid super private name", span)),
            MemberProp::Expr(expr) => {
                self.compile_expr_to(expr, key)?;
                Ok((key, true))
            }
        }
    }

    fn emit_check_not_nullish(&mut self, reg: u8, span: Span) -> Result<(), JsError> {
        let ok = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, reg, ok, span);
        self.emit_raise_type_error(span)?;
        self.bind_label(ok);
        Ok(())
    }

    fn emit_super_store_result(
        &mut self,
        base: u8,
        key: u8,
        value: u8,
        recv: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let result = self.alloc_temp(span)?;
        self.emit_reflect("set", result, &[base, key, value, recv], span)?;
        if self.ctx().strict {
            let ok = self.new_label();
            self.emit_jmp_if_true_label(result, ok, span);
            self.emit_raise_type_error(span)?;
            self.bind_label(ok);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_super_lvalue(
        &mut self,
        property: MemberProp,
        span: Span,
    ) -> Result<(u8, u8, u8, bool), JsError> {
        let recv = self.alloc_temp(span)?;
        self.emit_super_receiver(recv, span)?;
        let key = self.alloc_temp(span)?;
        let computed = if let MemberProp::Expr(expr) = property {
            self.compile_expr_to(expr, key)?;
            true
        } else {
            let (k, _) = self.emit_key_register(property, span)?;
            self.emit_mov(key, k, span);
            false
        };
        let site = self.classify_super_site();
        let base = self.alloc_temp(span)?;
        self.emit_super_base(base, recv, site, span)?;
        Ok((recv, base, key, computed))
    }
    fn super_uses_home(&self) -> bool {
        matches!(
            self.classify_super_site(),
            SuperSite::ClassInstance | SuperSite::ClassStatic
        )
    }
    fn emit_super_member_get(
        &mut self,
        dst: u8,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        if let MemberProp::Ident(atom) = property
            && self.super_uses_home()
        {
            let recv = self.alloc_temp(span)?;
            self.emit_super_receiver(recv, span)?;
            let idx = self.chunk_atom_idx(atom)?;
            let payload = recv as u32 | ((idx as u32) << 8);
            self.emit_ext(ExtOp::GetSuperProp, dst as u16, payload, span);
        } else {
            let (recv, base, key, computed) = self.emit_super_lvalue(property, span)?;
            if computed {
                self.emit_ext(ExtOp::ToPropertyKey, key as u16, key as u32, span);
            }
            self.emit_reflect("get", dst, &[base, key, recv], span)?;
        }
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_super_member_expr(
        &mut self,
        dst: u8,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_super_member_get(dst, property, span)
    }

    pub(crate) fn emit_super_call_method(
        &mut self,
        dst: u8,
        property: MemberProp,
        args: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let arg_ids = self.arena.expr_items(args);
        let argc = arg_ids.len() as u16;
        let has_spread = self.args_have_spread(args);
        let mark = self.temp_mark();
        let base = self.alloc_temps(2 + argc, span)?;
        if let MemberProp::Ident(_) = property
            && self.super_uses_home()
        {
            self.emit_super_member_get(base, property, span)?;
            self.emit_super_receiver(base + 1, span)?;
        } else {
            let (recv, super_base, key, computed) = self.emit_super_lvalue(property, span)?;
            self.emit_mov(base + 1, recv, span);
            if computed {
                self.emit_ext(ExtOp::ToPropertyKey, key as u16, key as u32, span);
            }
            self.emit_reflect("get", base, &[super_base, key, base + 1], span)?;
        }
        for (index, &arg) in arg_ids.iter().enumerate() {
            let reg = base + 2 + index as u8;
            if let ExprKind::Spread { arg: inner } = self.arena.expr(arg).kind {
                self.compile_expr_to(inner, reg)?;
            } else {
                self.compile_expr_to(arg, reg)?;
                if has_spread {
                    self.wrap_spread_argument(reg, span);
                }
            }
        }
        if has_spread {
            let payload = (base + 2) as u32 | ((argc as u32) << 8);
            self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
        } else {
            self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        }
        self.emit_mov(dst, base, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn lookup_binding_info(&self, atom: Atom) -> Option<Binding> {
        let mut cursor = Some(self.cur);
        while let Some(index) = cursor {
            let ctx = &self.funcs[index];
            for frame in ctx.scopes.iter().rev() {
                if let Some(binding) = frame.find(atom) {
                    return Some(binding);
                }
            }
            cursor = ctx.parent;
        }
        None
    }

    /// Copies own enumerable properties excluding `excluded` into a new object.
    pub(crate) fn global_lexical_tdz(&self, atom: Atom, at: u32) -> bool {
        let Some(binding) = self.lookup_binding_info(atom) else {
            return false;
        };
        if !binding.global
            || !binding.kind.is_lexical()
            || binding.kind == crate::compiler::scope::BindingKind::Const
        {
            return false;
        }
        for stmt in &self.arena.stmts {
            let StmtKind::VarDecl { kind, decls } = &stmt.kind else {
                continue;
            };
            if matches!(kind, VarKind::Var) {
                continue;
            }
            for declarator in self.arena.declarators(*decls) {
                let mut names = NameList::new();
                pattern_names(self.arena, declarator.pat, &mut names);
                if names.iter().any(|&(name, _)| name == atom)
                    && at < self.arena.pat(declarator.pat).span.start
                {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn emit_object_rest(
        &mut self,
        source: u8,
        excluded: &[ExcludedKey],
        span: Span,
    ) -> Result<u8, JsError> {
        let mark = self.temp_mark();
        let src = self.alloc_temp(span)?;
        self.emit_mov(src, source, span);
        self.emit_ext(ExtOp::ToObject, src as u16, src as u32, span);
        let rest = self.alloc_temp(span)?;
        self.emit_abx(Opcode::NewObject, rest, 0, span);
        let keys = self.alloc_temp(span)?;
        self.emit_reflect("ownKeys", keys, &[src], span)?;
        let length = self.alloc_temp(span)?;
        self.emit_get_named_prop(length, keys, "length", span)?;
        let index = self.alloc_temp(span)?;
        self.emit_number(index, 0.0, span)?;
        let cond = self.alloc_temp(span)?;
        let key = self.alloc_temp(span)?;
        let desc = self.alloc_temp(span)?;
        let undef = self.alloc_temp(span)?;
        self.emit_load_prim(PrimKind::Undefined, undef, span);
        let enumerable = self.alloc_temp(span)?;
        let value = self.alloc_temp(span)?;
        let loop_label = self.new_label();
        let done_label = self.new_label();
        self.bind_label(loop_label);
        self.emit_abc(Opcode::Lt, cond, index, length, span);
        self.emit_jmp_if_false_label(cond, done_label, span);
        self.emit_abc(Opcode::GetElem, key, keys, index, span);
        let skip = self.new_label();
        for item in excluded {
            let mark2 = self.temp_mark();
            let lit = match item {
                ExcludedKey::Atom(atom) => {
                    let lit = self.alloc_temp(span)?;
                    self.emit_atom_key_const(*atom, lit, span)?;
                    lit
                }
                ExcludedKey::Reg(reg) => *reg,
            };
            let cmp = self.alloc_temp(span)?;
            self.emit_abc(Opcode::StrictEq, cmp, key, lit, span);
            self.emit_jmp_if_true_label(cmp, skip, span);
            self.free_temps(mark2);
        }
        self.emit_object_call("getOwnPropertyDescriptor", desc, &[src, key], span)?;
        let cmp = self.alloc_temp(span)?;
        self.emit_abc(Opcode::StrictEq, cmp, desc, undef, span);
        self.emit_jmp_if_true_label(cmp, skip, span);
        self.emit_get_named_prop(enumerable, desc, "enumerable", span)?;
        self.emit_jmp_if_false_label(enumerable, skip, span);
        self.emit_abc(Opcode::GetElem, value, src, key, span);
        self.emit_abc(Opcode::SetElem, rest, key, value, span);
        self.bind_label(skip);
        self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
        self.emit_jmp_label(loop_label, span);
        self.bind_label(done_label);
        let _ = mark;
        Ok(rest)
    }

    pub(crate) fn emit_delete_super(
        &mut self,
        dst: u8,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let recv = self.alloc_temp(span)?;
        self.emit_super_receiver(recv, span)?;
        if matches!(property, MemberProp::Expr(_)) {
            let _ = self.emit_key_register(property, span)?;
        }
        self.emit_throw_reference_error(span)?;
        self.emit_bool(true, dst, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Compiles an assignment whose target is a `super` property reference.
    pub(crate) fn emit_super_assign(
        &mut self,
        dst: u8,
        op: AssignOp,
        property: MemberProp,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let (recv, base, key, computed) = self.emit_super_lvalue(property, span)?;
        if op == AssignOp::Assign {
            let rhs = self.alloc_temp(span)?;
            self.compile_expr_to(value, rhs)?;
            self.emit_check_not_nullish(base, span)?;
            if computed {
                self.emit_ext(ExtOp::ToPropertyKey, key as u16, key as u32, span);
            }
            self.emit_super_store_result(base, key, rhs, recv, span)?;
            self.emit_mov(dst, rhs, span);
            self.free_temps(mark);
            return Ok(());
        }
        self.emit_check_not_nullish(base, span)?;
        if computed {
            self.emit_ext(ExtOp::ToPropertyKey, key as u16, key as u32, span);
        }
        if matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish) {
            let old = self.alloc_temp(span)?;
            self.emit_reflect("get", old, &[base, key, recv], span)?;
            let end = self.new_label();
            match op {
                AssignOp::And => self.emit_jmp_if_false_label(old, end, span),
                AssignOp::Or => self.emit_jmp_if_true_label(old, end, span),
                _ => {
                    self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, old, end, span);
                }
            }
            let rhs = self.alloc_temp(span)?;
            self.compile_expr_to(value, rhs)?;
            self.emit_super_store_result(base, key, rhs, recv, span)?;
            self.emit_mov(dst, rhs, span);
            let done = self.new_label();
            self.emit_jmp_label(done, span);
            self.bind_label(end);
            self.emit_mov(dst, old, span);
            self.bind_label(done);
            self.free_temps(mark);
            return Ok(());
        }
        let binary = super::compound_binary(op).ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "unsupported super assignment")
        })?;
        let old = self.alloc_temp(span)?;
        self.emit_reflect("get", old, &[base, key, recv], span)?;
        let rhs = self.alloc_temp(span)?;
        self.compile_expr_to(value, rhs)?;
        let new_reg = self.alloc_temp(span)?;
        self.emit_binary_regs(new_reg, binary, old, rhs, span);
        self.emit_super_store_result(base, key, new_reg, recv, span)?;
        self.emit_mov(dst, new_reg, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_super_update(
        &mut self,
        dst: u8,
        op: UpdateOp,
        prefix: bool,
        property: MemberProp,
        span: Span,
    ) -> Result<(), JsError> {
        let imm: i8 = match op {
            UpdateOp::Increment => 1,
            UpdateOp::Decrement => -1,
        };
        let mark = self.temp_mark();
        let (recv, base, key, computed) = self.emit_super_lvalue(property, span)?;
        self.emit_check_not_nullish(base, span)?;
        if computed {
            self.emit_ext(ExtOp::ToPropertyKey, key as u16, key as u32, span);
        }
        let old = self.alloc_temp(span)?;
        self.emit_reflect("get", old, &[base, key, recv], span)?;
        let new_reg = self.alloc_temp(span)?;
        self.emit_abci(Opcode::AddIntImm, new_reg, old, imm, span);
        self.emit_super_store_result(base, key, new_reg, recv, span)?;
        if prefix {
            self.emit_mov(dst, new_reg, span);
        } else {
            self.emit_mov(dst, old, span);
        }
        self.free_temps(mark);
        Ok(())
    }
}

impl<'a> Compiler<'a> {
    pub(crate) fn pat_key_atom(&mut self, key: PropKey) -> Result<Option<Atom>, JsError> {
        Ok(match key {
            PropKey::Ident(atom) | PropKey::Private(atom) => Some(atom),
            PropKey::String(id) => {
                let text = self.strings.to_lossy_string(id);
                Some(self.atoms.intern(&text))
            }
            PropKey::Number(n) => Some(self.atoms.intern(&format!("{}", n))),
            PropKey::Computed(_) => None,
        })
    }

    pub(crate) fn resolve_prop_key(
        &mut self,
        key: PropKey,
        span: Span,
    ) -> Result<ExcludedKey, JsError> {
        match key {
            PropKey::Computed(expr) => {
                let reg = self.alloc_hidden_local(span)?;
                self.compile_expr_to(expr, reg)?;
                self.emit_ext(ExtOp::ToPropertyKey, reg as u16, reg as u32, span);
                Ok(ExcludedKey::Reg(reg))
            }
            other => {
                let atom = self
                    .pat_key_atom(other)?
                    .ok_or_else(|| JsError::new(ErrorKind::InternalError, "key"))?;
                Ok(ExcludedKey::Atom(atom))
            }
        }
    }

    pub(crate) fn get_keyed_value(
        &mut self,
        dst: u8,
        obj: u8,
        key: ExcludedKey,
        span: Span,
    ) -> Result<(), JsError> {
        match key {
            ExcludedKey::Atom(atom) => self.get_prop_ic(dst, obj, atom, span),
            ExcludedKey::Reg(reg) => {
                self.emit_abc(Opcode::GetElem, dst, obj, reg, span);
                Ok(())
            }
        }
    }

    pub(crate) fn assign_target_from_reg(
        &mut self,
        target: ExprId,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let lv = self.prepare_lvalue(target, span, false)?;
        let result = self.store_lvalue(&lv, value_reg, span);
        self.free_temps(mark);
        result
    }

    pub(crate) fn prepare_lvalue(
        &mut self,
        target: ExprId,
        span: Span,
        allow_direct: bool,
    ) -> Result<super::LValue, JsError> {
        let node = self.arena.expr(target);
        match &node.kind {
            ExprKind::Identifier(atom) => match self.resolve_name(*atom)? {
                Resolved::Local {
                    reg,
                    kind,
                    init_pos,
                    needs_tdz,
                } => {
                    if needs_tdz && kind.is_lexical() && node.span.start < init_pos {
                        self.emit_check_tdz(reg, span);
                    }
                    Ok(super::LValue::Local {
                        reg,
                        constant: kind == BindingKind::Const,
                    })
                }
                Resolved::WideLocal {
                    slot,
                    kind,
                    init_pos,
                    needs_tdz,
                } => {
                    self.check_wide_local_tdz(
                        slot,
                        kind,
                        init_pos,
                        needs_tdz,
                        node.span.start,
                        span,
                    )?;
                    Ok(super::LValue::WideLocal {
                        slot,
                        constant: kind == BindingKind::Const,
                    })
                }
                Resolved::Upval {
                    index,
                    kind,
                    init_pos,
                    needs_tdz,
                } => {
                    if needs_tdz && kind.is_lexical() && node.span.start < init_pos {
                        let tmp = self.alloc_temp(span)?;
                        self.emit_abx(Opcode::GetUpval, tmp, index, span);
                        self.emit_check_tdz(tmp, span);
                    }
                    Ok(super::LValue::Upval {
                        index,
                        constant: kind == BindingKind::Const,
                    })
                }
                Resolved::Global => {
                    if self.global_lexical_tdz(*atom, node.span.start) {
                        self.emit_throw_reference_error(span)?;
                    }
                    let constant = self
                        .lookup_binding_info(*atom)
                        .is_some_and(|binding| binding.kind == BindingKind::Const);
                    Ok(super::LValue::Global {
                        atom: *atom,
                        constant,
                    })
                }
            },
            ExprKind::Member {
                object, property, ..
            } => {
                let immutable_object = (self.ctx().flags & ChunkFlags::DERIVED_CTOR) == 0
                    && matches!(
                        self.arena
                            .expr(super::unwrap_paren(self.arena, *object))
                            .kind,
                        ExprKind::This
                    );
                let obj = match allow_direct || immutable_object {
                    true => self.try_direct_local(*object)?,
                    false => None,
                };
                let obj = match obj {
                    Some(reg) => reg,
                    None => {
                        let tmp = self.alloc_temp(span)?;
                        self.compile_expr_to(*object, tmp)?;
                        tmp
                    }
                };
                match property {
                    MemberProp::Ident(atom) => {
                        if let Some(slot) = self.ic_slot(*atom) {
                            Ok(super::LValue::Prop {
                                obj,
                                ic: Some(slot),
                                atom: *atom,
                            })
                        } else {
                            let key = self.alloc_temp(span)?;
                            self.emit_atom_key_const(*atom, key, span)?;
                            Ok(super::LValue::Elem { obj, key })
                        }
                    }
                    MemberProp::Private(atom) => Ok(super::LValue::Private {
                        obj,
                        atom: *atom,
                        constant: self.is_private_method_here(*atom),
                    }),
                    MemberProp::Expr(key_expr) => {
                        let key = self.alloc_temp(span)?;
                        self.compile_expr_to(*key_expr, key)?;
                        Ok(super::LValue::Elem { obj, key })
                    }
                }
            }
            _ => Err(JsError::syntax("invalid assignment target", node.span)),
        }
    }

    fn emit_check_lvalue_target(
        &mut self,
        obj: u8,
        key: Option<u8>,
        span: Span,
    ) -> Result<(), JsError> {
        let ok = self.new_label();
        self.emit_ext_nullish_jump(ExtOp::JmpIfNotNullish, obj, ok, span);
        self.emit_raise_type_error(span)?;
        self.bind_label(ok);
        if let Some(key) = key {
            self.emit_ext(ExtOp::ToPropertyKey, key as u16, key as u32, span);
        }
        Ok(())
    }

    pub(crate) fn load_lvalue(
        &mut self,
        lv: &super::LValue,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        match lv {
            super::LValue::Local { reg, .. } => self.emit_mov(dst, *reg, span),
            super::LValue::WideLocal { slot, .. } => {
                self.emit_get_wide_local(dst, *slot, span);
            }
            super::LValue::Upval { index, .. } => {
                self.emit_abx(Opcode::GetUpval, dst, *index, span)
            }
            super::LValue::Global { atom, .. } => {
                let idx = self.chunk_atom_idx(*atom)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
            }
            super::LValue::Prop { obj, ic, .. } => match ic {
                Some(slot) => self.emit_abc(Opcode::GetPropIc, dst, *obj, *slot, span),
                None => {
                    return Err(JsError::new(
                        ErrorKind::InternalError,
                        "missing ic slot for property load",
                    ));
                }
            },
            super::LValue::Elem { obj, key } => {
                self.emit_check_lvalue_target(*obj, Some(*key), span)?;
                self.emit_abc(Opcode::GetElem, dst, *obj, *key, span);
            }
            super::LValue::Private { obj, atom, .. } => {
                let idx = self.chunk_atom_idx(*atom)?;
                let payload = *obj as u32 | ((idx as u32) << 8);
                self.emit_ext(ExtOp::GetPrivate, dst as u16, payload, span);
            }
        }
        Ok(())
    }

    pub(crate) fn store_lvalue(
        &mut self,
        lv: &super::LValue,
        value: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let constant = match lv {
            super::LValue::Local { constant, .. }
            | super::LValue::WideLocal { constant, .. }
            | super::LValue::Upval { constant, .. }
            | super::LValue::Global { constant, .. }
            | super::LValue::Private { constant, .. } => *constant,
            _ => false,
        };
        if constant {
            return self.emit_raise_type_error(span);
        }
        match lv {
            super::LValue::Local { reg, .. } => self.emit_mov(*reg, value, span),
            super::LValue::WideLocal { slot, .. } => {
                self.emit_set_wide_local(value, *slot, span);
            }
            super::LValue::Upval { index, .. } => {
                self.emit_abx(Opcode::SetUpval, value, *index, span)
            }
            super::LValue::Global { atom, .. } => {
                let idx = self.chunk_atom_idx(*atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, value as u16, idx as u32, span);
            }
            super::LValue::Prop { obj, ic, atom } => match ic {
                Some(slot) => self.emit_abc(Opcode::SetPropIc, *obj, value, *slot, span),
                None => return self.emit_set_prop_dynamic(*obj, value, *atom, span),
            },
            super::LValue::Elem { obj, key } => {
                self.emit_abc(Opcode::SetElem, *obj, *key, value, span);
            }
            super::LValue::Private { obj, atom, .. } => {
                let idx = self.chunk_atom_idx(*atom)?;
                let payload = *obj as u32 | ((value as u32) << 8) | ((idx as u32) << 16);
                self.emit_ext(ExtOp::SetPrivate, 0, payload, span);
            }
        }
        Ok(())
    }
}
