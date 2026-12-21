// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unary, left-hand-side, postfix, call, and primary expression parsing.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{BindingKind, Resolved};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::Value;

use super::expr::Ev;
use super::lexer::{Kw, P, Tk};
use super::ops::{CV, cv_str, fold_unary};
use super::{R, SinglePass};

impl SinglePass<'_> {
    pub(super) fn parse_unary(&mut self) -> R<Ev> {
        self.enter_depth()?;
        let result = self.parse_unary_inner();
        self.leave_depth();
        result
    }

    fn parse_unary_inner(&mut self) -> R<Ev> {
        match self.cur.kind {
            Tk::Punct(p @ (P::Not | P::Minus | P::Plus | P::Tilde)) => {
                let span = self.cur_span();
                self.bump()?;
                let arg = self.parse_unary()?;
                if let Ev::Const(cv) = &arg
                    && let Some(folded) = fold_unary(p, cv)
                {
                    return Ok(Ev::Const(folded));
                }
                let reg = self.value_reg(arg, span)?;
                let res = match self.scratch_dst() {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                match p {
                    P::Not => self.emit_abx(Opcode::Not, res, u16::from(reg), span),
                    P::Minus => self.emit_abx(Opcode::Neg, res, u16::from(reg), span),
                    P::Plus => self.emit_ext(ExtOp::Pos, u16::from(res), u32::from(reg), span),
                    _ => self.emit_ext(ExtOp::BitNot, u16::from(res), u32::from(reg), span),
                }
                Ok(Ev::Temp(res))
            }
            Tk::Keyword(Kw::Typeof) => {
                let span = self.cur_span();
                self.bump()?;
                let arg = self.parse_unary()?;
                if let Ev::Const(cv) = &arg {
                    let text = match cv {
                        CV::Num(_) => "number",
                        CV::Bool(_) => "boolean",
                        CV::Null => "object",
                        CV::Undef => "undefined",
                        CV::Str(_) => "string",
                    };
                    return Ok(Ev::Const(cv_str(text)));
                }
                if let Ev::Global(atom) = arg {
                    let idx = self.chunk_atom_idx(atom)?;
                    let res = match self.scratch_dst() {
                        Some(d) => d,
                        None => self.alloc_temp()?,
                    };
                    self.emit_ext(ExtOp::TypeOfGlobal, u16::from(res), u32::from(idx), span);
                    return Ok(Ev::Temp(res));
                }
                let reg = self.value_reg(arg, span)?;
                let res = match self.scratch_dst() {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.emit_ext(ExtOp::TypeOf, u16::from(res), u32::from(reg), span);
                Ok(Ev::Temp(res))
            }
            Tk::Keyword(Kw::Void) => {
                let span = self.cur_span();
                self.bump()?;
                let arg = self.parse_unary()?;
                self.finish(arg, None, span)?;
                Ok(Ev::Const(CV::Undef))
            }
            Tk::Punct(p @ (P::PlusPlus | P::MinusMinus)) => {
                let span = self.cur_span();
                self.bump()?;
                let target = self.parse_lhs_chain()?;
                self.emit_update(target, p == P::PlusPlus, true, span)
            }
            Tk::Keyword(Kw::Delete) => Err(()),
            _ => {
                let ev = self.parse_lhs_chain()?;
                if matches!(self.cur.kind, Tk::Punct(P::PlusPlus | P::MinusMinus))
                    && !self.cur.line_before
                {
                    let span = self.cur_span();
                    let inc = matches!(self.cur.kind, Tk::Punct(P::PlusPlus));
                    self.bump()?;
                    return self.emit_update(ev, inc, false, span);
                }
                Ok(ev)
            }
        }
    }

    #[inline]
    fn parse_lhs_chain(&mut self) -> R<Ev> {
        let ev = self.parse_primary()?;
        self.parse_postfix(ev, true)
    }

    pub(super) fn parse_postfix(&mut self, mut ev: Ev, allow_calls: bool) -> R<Ev> {
        loop {
            match self.cur.kind {
                Tk::Punct(P::Dot) => {
                    let span = self.cur_span();
                    self.bump()?;
                    let atom = self.member_name()?;
                    let obj = self.object_reg(ev, span)?;
                    let slot = self.ic_slot(atom);
                    ev = Ev::Prop {
                        obj,
                        slot,
                        atom,
                        span,
                    };
                }
                Tk::Punct(P::LBracket) => {
                    let span = self.cur_span();
                    self.bump()?;
                    let obj = self.object_reg(ev, span)?;
                    let key = self.parse_index_key()?;
                    self.expect_p(P::RBracket)?;
                    ev = Ev::Elem { obj, key, span };
                }
                Tk::Punct(P::LParen) if allow_calls => {
                    let span = self.cur_span();
                    ev = self.emit_call(ev, span)?;
                }
                Tk::Punct(P::QuestionDot) => return Err(()),
                _ => return Ok(ev),
            }
        }
    }

    fn member_name(&mut self) -> R<Atom> {
        match self.cur.kind {
            Tk::Ident(atom) => {
                self.bump()?;
                Ok(atom)
            }
            Tk::Keyword(_) => {
                let text = &self.lex.src[self.cur.start as usize..self.cur.end as usize];
                let atom = self.atoms.intern(text);
                self.bump()?;
                Ok(atom)
            }
            _ => Err(()),
        }
    }

    fn object_reg(&mut self, ev: Ev, span: Span) -> R<u8> {
        self.value_reg(ev, span)
    }

    fn parse_index_key(&mut self) -> R<u8> {
        let direct = match self.cur.kind {
            Tk::Ident(_) | Tk::Keyword(Kw::This) => {
                let next = self.peek()?;
                matches!(next.kind, Tk::Punct(P::RBracket))
            }
            _ => false,
        };
        if direct {
            let ev = self.parse_primary()?;
            return self.value_reg(ev, self.cur_span());
        }
        let key = self.alloc_temp()?;
        self.parse_value_into(key)?;
        Ok(key)
    }

    pub(super) fn parse_args_window(&mut self, _start: u8) -> R<u8> {
        let mut argc = 0u8;
        self.expect_p(P::LParen)?;
        if self.at_p(P::RParen) {
            self.bump()?;
            return Ok(argc);
        }
        loop {
            if self.at_p(P::Ellipsis) {
                return Err(());
            }
            let arg = self.alloc_temp()?;
            self.parse_assignment_into(arg)?;
            argc = argc.checked_add(1).ok_or(())?;
            if self.eat_p(P::Comma)? {
                if self.at_p(P::RParen) {
                    break;
                }
                continue;
            }
            break;
        }
        self.expect_p(P::RParen)?;
        Ok(argc)
    }

    pub(super) fn emit_call(&mut self, callee: Ev, span: Span) -> R<Ev> {
        match callee {
            Ev::Prop {
                obj,
                slot,
                atom,
                span: pspan,
            } => {
                let base = self.reuse_dst_window()?;
                let recv = self.alloc_temp()?;
                self.emit_mov(recv, obj, pspan);
                if slot.is_none() {
                    let mark = self.temp_mark();
                    let key = self.alloc_temp()?;
                    self.emit_atom_key_const(atom, key, pspan)?;
                    self.emit_abc(Opcode::GetElem, base, recv, key, pspan);
                    self.free_temps(mark);
                }
                let argc = self.parse_args_window(recv)?;
                let full = Span::new(span.start, self.cur.end);
                if let Some(slot) = slot {
                    self.emit_abc(Opcode::CallMethodIc, base, argc, slot, full);
                } else {
                    self.emit_abc(Opcode::Call, base, argc, 0, full);
                }
                Ok(Ev::Temp(base))
            }
            Ev::Elem {
                obj,
                key,
                span: espan,
            } => {
                let base = self.alloc_temp()?;
                let recv = self.alloc_temp()?;
                self.emit_mov(recv, obj, espan);
                self.emit_abc(Opcode::GetElem, base, recv, key, espan);
                let argc = self.parse_args_window(recv)?;
                let full = Span::new(span.start, self.cur.end);
                self.emit_abc(Opcode::Call, base, argc, 0, full);
                Ok(Ev::Temp(base))
            }
            other => {
                let base = self.reuse_dst_window()?;
                let this = self.alloc_temp()?;
                self.load_to(other, base, span)?;
                self.emit_undefined(this, span);
                let argc = self.parse_args_window(this)?;
                let full = Span::new(span.start, self.cur.end);
                self.emit_abc(Opcode::Call, base, argc, 0, full);
                Ok(Ev::Temp(base))
            }
        }
    }

    pub(super) fn parse_primary(&mut self) -> R<Ev> {
        self.enter_depth()?;
        let result = self.parse_primary_inner();
        self.leave_depth();
        result
    }

    fn parse_primary_inner(&mut self) -> R<Ev> {
        let span = self.cur_span();
        match self.cur.kind {
            Tk::Number(n) => {
                self.bump()?;
                Ok(Ev::Const(CV::Num(n)))
            }
            Tk::Str => {
                let tok = self.cur;
                let units = self.decode_string_token(tok)?;
                self.bump()?;
                Ok(Ev::Const(CV::Str(units.into_vec().into_boxed_slice())))
            }
            Tk::Punct(P::Slash | P::SlashAssign) => {
                self.relex_regex()?;
                let tok = self.cur;
                let Tk::Regex { flags, pattern_end } = tok.kind else {
                    return Err(());
                };
                let src = self.lex.src;
                let pattern = &src[(tok.start + 1) as usize..pattern_end as usize];
                let units: Vec<u16> = pattern.encode_utf16().collect();
                let mut cache = crate::builtins::regexp_cache::RegExpCache::new();
                if cache
                    .compile(&units, crate::parser::ast::RegExpFlags(flags))
                    .is_err()
                {
                    return Err(());
                }
                self.bump()?;
                let res = match self.scratch_dst() {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.emit_regexp(res, pattern, flags, span)?;
                Ok(Ev::Temp(res))
            }
            Tk::Keyword(Kw::True) => {
                self.bump()?;
                Ok(Ev::Const(CV::Bool(true)))
            }
            Tk::Keyword(Kw::False) => {
                self.bump()?;
                Ok(Ev::Const(CV::Bool(false)))
            }
            Tk::Keyword(Kw::Null) => {
                self.bump()?;
                Ok(Ev::Const(CV::Null))
            }
            Tk::Keyword(Kw::This) => {
                self.bump()?;
                Ok(Ev::This)
            }
            Tk::Ident(atom) => {
                self.bump()?;
                if atom == self.atom_eval || atom == self.atom_arguments {
                    return Err(());
                }
                self.identifier_ev(atom, span)
            }
            Tk::Keyword(Kw::New) => self.parse_new(span),
            Tk::Keyword(Kw::Function) => self.parse_function_expr(span),
            Tk::Punct(P::LBracket) => self.parse_array_literal(span),
            Tk::Punct(P::LBrace) => self.parse_object_literal(span),
            Tk::Punct(P::LParen) => {
                self.bump()?;
                if self.at_p(P::RParen) {
                    return Err(());
                }
                let tmp = match self.scratch_dst() {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.parse_expr_to(Some(tmp))?;
                self.expect_p(P::RParen)?;
                Ok(Ev::Temp(tmp))
            }
            _ => Err(()),
        }
    }

    pub(super) fn identifier_ev(&mut self, atom: Atom, span: Span) -> R<Ev> {
        match self.resolve_name_parts(atom, span.start)? {
            (Resolved::Local { reg, .. }, captured, id) => {
                if let Some(cv) = self.const_values.get(&id) {
                    return Ok(Ev::Const(cv.clone()));
                }
                Ok(Ev::Local { reg, captured })
            }
            (Resolved::Upval { index, .. }, _, id) => {
                if let Some(cv) = self.const_values.get(&id) {
                    return Ok(Ev::Const(cv.clone()));
                }
                Ok(Ev::Upval(index))
            }
            (Resolved::Global, _, _) => Ok(Ev::Global(atom)),
            (Resolved::WideLocal { .. }, _, _) => Err(()),
        }
    }
}

impl<'a> Compiler<'a> {
    pub(crate) fn emit_update_ast(
        &mut self,
        dst: u8,
        op: UpdateOp,
        prefix: bool,
        arg: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        if self.emit_update_bigint(Some(dst), op, prefix, arg, span)? {
            return Ok(());
        }
        self.emit_update(dst, op, prefix, arg, span)
    }

    pub(crate) fn emit_template_ast(
        &mut self,
        dst: u8,
        parts: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let count = parts.len;
        if count == 0 {
            return self.emit_string_units(dst, &[], span);
        }
        if count > 200 {
            return self.emit_template(dst, parts, span);
        }
        let (arena, strings) = (self.arena, self.strings);
        let mark = self.temp_mark();
        let start = self.alloc_temps(count as u16, span)?;
        for (index, part) in arena.template_parts(parts).iter().enumerate() {
            let target = start + index as u8;
            match part {
                TemplatePart::Quasi(quasi) => {
                    let id = quasi.cooked.unwrap_or(quasi.raw);
                    self.emit_string_units(target, strings.units(id), span)?;
                }
                TemplatePart::Expr(expr) => self.compile_expr_to(*expr, target)?,
            }
        }
        let payload = u32::from(start) | (u32::from(count as u8) << 8);
        self.emit_ext(ExtOp::TemplateConcat, u16::from(dst), payload, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_update_discard_maybe(
        &mut self,
        op: UpdateOp,
        arg: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        if self.emit_update_bigint(None, op, false, arg, span)? {
            return Ok(true);
        }
        if let ExprKind::Identifier(atom) = self.arena.expr(arg).kind
            && let Resolved::Local { reg, .. } = self.resolve_name(atom)?
        {
            let imm = match op {
                UpdateOp::Increment => 1,
                UpdateOp::Decrement => -1,
            };
            self.emit_abci(Opcode::AddIntImm, reg, reg, imm, span);
            return Ok(true);
        }
        Ok(false)
    }

    fn emit_update_bigint(
        &mut self,
        dst: Option<u8>,
        op: UpdateOp,
        prefix: bool,
        arg: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        let target = unwrap_paren(self.arena, arg);
        let ExprKind::Identifier(atom) = self.arena.expr(target).kind else {
            return Ok(false);
        };
        let resolved = self.resolve_name(atom)?;
        if !self.update_target_is_bigint(atom, resolved) {
            return Ok(false);
        }
        let mark = self.temp_mark();
        match resolved {
            Resolved::Local { reg, .. } => {
                if prefix {
                    self.emit_bigint_step(reg, reg, op, span)?;
                    if let Some(d) = dst
                        && d != reg
                    {
                        self.emit_mov(d, reg, span);
                    }
                } else if let Some(d) = dst
                    && d != reg
                {
                    self.emit_mov(d, reg, span);
                    self.emit_bigint_step(reg, reg, op, span)?;
                } else {
                    self.emit_bigint_step(reg, reg, op, span)?;
                }
            }
            Resolved::Upval { index, .. } => {
                let old = self.alloc_temp(span)?;
                self.emit_abx(Opcode::GetUpval, old, index, span);
                let new = self.alloc_temp(span)?;
                self.emit_bigint_step(new, old, op, span)?;
                self.emit_abx(Opcode::SetUpval, new, index, span);
                if let Some(d) = dst {
                    self.emit_mov(d, if prefix { new } else { old }, span);
                }
            }
            Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                let old = self.alloc_temp(span)?;
                self.emit_abx(Opcode::GetGlobalIc, old, idx, span);
                let new = self.alloc_temp(span)?;
                self.emit_bigint_step(new, old, op, span)?;
                self.emit_ext(ExtOp::SetGlobalIc, u16::from(new), u32::from(idx), span);
                if let Some(d) = dst {
                    self.emit_mov(d, if prefix { new } else { old }, span);
                }
            }
            Resolved::WideLocal { .. } => return Ok(false),
        }
        self.free_temps(mark);
        Ok(true)
    }

    fn emit_bigint_step(
        &mut self,
        dst: u8,
        src: u8,
        op: UpdateOp,
        span: Span,
    ) -> Result<(), JsError> {
        let one = Value::from_bigint(self.heap.alloc_bigint(num_bigint::BigInt::from(1)));
        let idx = self.intern_const(one)?;
        let sub = match op {
            UpdateOp::Increment => BinaryConstOp::Add as u8,
            UpdateOp::Decrement => BinaryConstOp::Sub as u8,
        };
        self.emit_abc(Opcode::BinaryConst, dst, src, sub, span);
        self.emit(u32::from(idx), span);
        Ok(())
    }

    fn update_target_is_bigint(&mut self, atom: Atom, resolved: Resolved) -> bool {
        match resolved {
            Resolved::Local {
                kind: BindingKind::Let | BindingKind::Var,
                ..
            } => self.scan_current_function(atom),
            Resolved::Upval {
                kind: BindingKind::Let | BindingKind::Var,
                ..
            } => self.scan_enclosing_functions(atom),
            Resolved::Global => self.scan_root_scope(atom, false),
            _ => false,
        }
    }

    fn scan_current_function(&mut self, atom: Atom) -> bool {
        let span = self.ctx().source_span;
        let arena = self.arena;
        let Some(func) = arena.functions.iter().find(|func| func.span == span) else {
            if span == Span::new(0, u32::MAX) {
                return self.scan_root_scope(atom, true);
            }
            return false;
        };
        if func.has_dynamic_env {
            return false;
        }
        let mut scan = BigIntScan::new(arena, atom, self.atom_eval);
        scan.function_body(func);
        scan.result()
    }

    fn scan_enclosing_functions(&mut self, atom: Atom) -> bool {
        let arena = self.arena;
        let eval = self.atom_eval;
        let mut parent = self.funcs.get(self.cur).and_then(|ctx| ctx.parent);
        while let Some(index) = parent {
            let Some(ctx) = self.funcs.get(index) else {
                break;
            };
            parent = ctx.parent;
            let Some(func) = arena
                .functions
                .iter()
                .find(|func| func.span == ctx.source_span)
            else {
                continue;
            };
            if func.has_dynamic_env {
                return false;
            }
            let mut scan = BigIntScan::new(arena, atom, eval);
            scan.function_body(func);
            if scan.declared {
                return scan.result();
            }
        }
        false
    }

    fn scan_root_scope(&mut self, atom: Atom, skip_functions: bool) -> bool {
        let arena = self.arena;
        let mut scan = BigIntScan::new(arena, atom, self.atom_eval);
        scan.skip_functions = skip_functions;
        for index in 0..arena.stmts.len() {
            let stmt = StmtId(index as u32);
            let span = arena.stmt(stmt).span;
            let nested = arena.functions.iter().any(|func| {
                (func.span.start != span.start || func.span.end != span.end)
                    && func.span.start <= span.start
                    && span.end <= func.span.end
            });
            if !nested {
                scan.stmt(stmt);
            }
        }
        scan.result()
    }
}

struct BigIntScan<'a> {
    arena: &'a AstArena,
    atom: Atom,
    eval: Atom,
    declared: bool,
    bad: bool,
    skip_functions: bool,
}

impl<'a> BigIntScan<'a> {
    fn new(arena: &'a AstArena, atom: Atom, eval: Atom) -> Self {
        Self {
            arena,
            atom,
            eval,
            declared: false,
            bad: false,
            skip_functions: false,
        }
    }

    fn result(&self) -> bool {
        self.declared && !self.bad
    }

    fn function_body(&mut self, func: &FunctionAst) {
        if func.has_dynamic_env || func.name == Some(self.atom) {
            self.bad = true;
        }
        for &pat in self.arena.pat_items(func.params) {
            self.bad |= self.pat_binds(pat);
        }
        self.expr(func.expr_body);
        for &stmt in self.arena.stmt_items(func.body) {
            self.stmt(stmt);
        }
    }

    fn pat_binds(&self, pat: PatId) -> bool {
        if pat.is_none() {
            return false;
        }
        match &self.arena.pat(pat).kind {
            PatKind::Ident(atom) => *atom == self.atom,
            PatKind::Array { elems } => self
                .arena
                .pat_items(*elems)
                .iter()
                .any(|&inner| self.pat_binds(inner)),
            PatKind::Object { props } => {
                self.arena.pat_props(*props).iter().any(|prop| match prop {
                    PatProp::KeyValue { value, .. } => self.pat_binds(*value),
                    PatProp::Shorthand { name, .. } => *name == self.atom,
                    PatProp::Rest(inner) => self.pat_binds(*inner),
                })
            }
            PatKind::Default { pat, .. } | PatKind::Rest(pat) => self.pat_binds(*pat),
        }
    }

    fn scan_prop_key(&mut self, key: &PropKey) {
        if let PropKey::Computed(expr) = key {
            self.expr(*expr);
        }
    }

    fn decl(&mut self, pat: PatId, kind: VarKind, init: ExprId) {
        self.expr(init);
        if !self.pat_binds(pat) {
            return;
        }
        let simple = matches!(self.arena.pat(pat).kind, PatKind::Ident(atom) if atom == self.atom);
        let good =
            simple && kind != VarKind::Const && !init.is_none() && self.provable_bigint(init);
        self.declared |= good;
        self.bad |= !good;
    }

    fn stmt(&mut self, stmt: StmtId) {
        if stmt.is_none() {
            return;
        }
        let arena = self.arena;
        match &arena.stmt(stmt).kind {
            StmtKind::Block { body } => {
                for &inner in arena.stmt_items(*body) {
                    self.stmt(inner);
                }
            }
            StmtKind::Expr { expr } => self.expr(*expr),
            StmtKind::VarDecl { kind, decls } => {
                for decl in arena.declarators(*decls) {
                    self.decl(decl.pat, *kind, decl.init);
                }
            }
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                self.expr(*test);
                self.stmt(*consequent);
                self.stmt(*alternate);
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                self.for_init(init);
                self.expr(*test);
                self.expr(*update);
                self.stmt(*body);
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                self.for_head(left);
                self.expr(*right);
                self.stmt(*body);
            }
            StmtKind::While { test, body } => {
                self.expr(*test);
                self.stmt(*body);
            }
            StmtKind::DoWhile { body, test } => {
                self.stmt(*body);
                self.expr(*test);
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.expr(*discriminant);
                for case in arena.cases(*cases) {
                    self.expr(case.test);
                    for &inner in arena.stmt_items(case.consequent) {
                        self.stmt(inner);
                    }
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.stmt(*block);
                if let Some(clause) = handler {
                    self.bad |= self.pat_binds(clause.param);
                    self.stmt(clause.body);
                }
                self.stmt(*finalizer);
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } => self.expr(*arg),
            StmtKind::With { object, body } => {
                self.bad = true;
                self.expr(*object);
                self.stmt(*body);
            }
            StmtKind::Labeled { body, .. } => self.stmt(*body),
            StmtKind::FunctionDecl { func } => self.scan_fn(*func),
            StmtKind::ClassDecl { .. } => self.bad |= !self.skip_functions,
            StmtKind::Empty
            | StmtKind::Break { .. }
            | StmtKind::Continue { .. }
            | StmtKind::Debugger => {}
        }
    }

    fn for_init(&mut self, init: &ForInit) {
        match init {
            ForInit::None => {}
            ForInit::Expr(expr) => self.expr(*expr),
            ForInit::Var(kind, decls) => {
                for decl in self.arena.declarators(*decls) {
                    self.decl(decl.pat, *kind, decl.init);
                }
            }
        }
    }

    fn for_head(&mut self, head: &ForHead) {
        match head {
            ForHead::Var(kind, decls) => {
                for decl in self.arena.declarators(*decls) {
                    self.decl(decl.pat, *kind, decl.init);
                }
            }
            ForHead::Expr(expr) => self.expr_write_target(*expr, ExprId::NONE),
        }
    }

    fn scan_fn(&mut self, func: FnId) {
        if self.skip_functions {
            return;
        }
        let arena = self.arena;
        let Some(node) = arena.functions.get(func.0 as usize) else {
            self.bad = true;
            return;
        };
        self.function_body(node);
    }

    fn expr_write_target(&mut self, target: ExprId, value: ExprId) {
        let target = self.unwrap(target);
        if let ExprKind::Identifier(atom) = self.arena.expr(target).kind {
            self.bad |= atom == self.atom && !self.provable_bigint(value);
            return;
        }
        self.bad |= self.target_mentions_atom(target);
        self.expr(target);
    }

    fn expr_list(&mut self, range: Range) {
        let arena = self.arena;
        for &expr in arena.expr_items(range) {
            self.expr(expr);
        }
    }

    fn target_mentions_atom(&self, target: ExprId) -> bool {
        let target = self.unwrap(target);
        match &self.arena.expr(target).kind {
            ExprKind::Identifier(atom) => *atom == self.atom,
            ExprKind::Array { elems } => self
                .arena
                .expr_items(*elems)
                .iter()
                .any(|&item| self.target_mentions_atom(item)),
            ExprKind::Object { .. } => true,
            _ => false,
        }
    }

    fn unwrap(&self, mut expr: ExprId) -> ExprId {
        while let ExprKind::Paren { inner } = self.arena.expr(expr).kind {
            expr = inner;
        }
        expr
    }

    fn expr(&mut self, expr: ExprId) {
        if expr.is_none() {
            return;
        }
        let arena = self.arena;
        match &arena.expr(expr).kind {
            ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::String(_)
            | ExprKind::RegExp { .. }
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::This
            | ExprKind::Super
            | ExprKind::Identifier(_)
            | ExprKind::PrivateName(_)
            | ExprKind::MetaProperty { .. } => {}
            ExprKind::Array { elems } => {
                for elem in arena.array_elems(*elems) {
                    if let ArrayElem::Expr(item) = elem {
                        self.expr(*item);
                    }
                }
            }
            ExprKind::Object { props } => {
                for &prop in arena.prop_items(*props) {
                    self.prop(prop);
                }
            }
            ExprKind::Template { parts } => self.template_parts(*parts),
            ExprKind::TaggedTemplate { tag, parts } => {
                self.expr(*tag);
                self.template_parts(*parts);
            }
            ExprKind::Function(func) | ExprKind::Arrow(func) => self.scan_fn(*func),
            ExprKind::Class(_) => self.bad |= !self.skip_functions,
            ExprKind::Unary { arg, .. } => self.expr(*arg),
            ExprKind::Update { arg, .. } => self.expr(*arg),
            ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                self.expr(*left);
                self.expr(*right);
            }
            ExprKind::Assign { target, value, .. } => {
                self.expr_write_target(*target, *value);
                self.expr(*value);
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.expr(*test);
                self.expr(*consequent);
                self.expr(*alternate);
            }
            ExprKind::Sequence { items } => self.expr_list(*items),
            ExprKind::Member {
                object, property, ..
            } => {
                self.expr(*object);
                if let MemberProp::Expr(key) = property {
                    self.expr(*key);
                }
            }
            ExprKind::Call { callee, args, .. } => {
                let callee = self.unwrap(*callee);
                if let ExprKind::Identifier(atom) = arena.expr(callee).kind
                    && atom == self.eval
                {
                    self.bad = true;
                }
                self.expr(callee);
                self.expr_list(*args);
            }
            ExprKind::New { callee, args } => {
                self.expr(*callee);
                self.expr_list(*args);
            }
            ExprKind::Spread { arg } | ExprKind::Yield { arg, .. } | ExprKind::Await { arg } => {
                self.expr(*arg)
            }
            ExprKind::ImportCall { args } => self.expr_list(*args),
            ExprKind::Paren { inner } => self.expr(*inner),
        }
    }

    fn prop(&mut self, prop: PropId) {
        let arena = self.arena;
        match &arena.props[prop.0 as usize] {
            PropAst::Init { key, value, .. } => {
                self.scan_prop_key(key);
                self.expr(*value);
            }
            PropAst::Method { key, func, .. } => {
                self.scan_prop_key(key);
                self.scan_fn(*func);
            }
            PropAst::Spread { arg } => self.expr(*arg),
            PropAst::CoverInitialized { init, .. } => self.expr(*init),
        }
    }

    fn template_parts(&mut self, parts: Range) {
        for part in self.arena.template_parts(parts) {
            if let TemplatePart::Expr(expr) = part {
                self.expr(*expr);
            }
        }
    }

    fn provable_bigint(&self, expr: ExprId) -> bool {
        let expr = self.unwrap(expr);
        match &self.arena.expr(expr).kind {
            ExprKind::BigInt(_) => true,
            ExprKind::Unary { op, arg } => {
                matches!(op, UnaryOp::Minus | UnaryOp::BitNot) && self.provable_bigint(*arg)
            }
            ExprKind::Binary { op, left, right } => {
                matches!(
                    op,
                    BinaryOp::Add
                        | BinaryOp::Sub
                        | BinaryOp::Mul
                        | BinaryOp::Div
                        | BinaryOp::Mod
                        | BinaryOp::Exp
                        | BinaryOp::Shl
                        | BinaryOp::Shr
                        | BinaryOp::BitAnd
                        | BinaryOp::BitOr
                        | BinaryOp::BitXor
                ) && self.provable_bigint(*left)
                    && self.provable_bigint(*right)
            }
            ExprKind::Conditional {
                consequent,
                alternate,
                ..
            } => self.provable_bigint(*consequent) && self.provable_bigint(*alternate),
            ExprKind::Update { arg, .. } => {
                let arg = self.unwrap(*arg);
                matches!(self.arena.expr(arg).kind, ExprKind::Identifier(atom) if atom == self.atom)
            }
            _ => false,
        }
    }
}
