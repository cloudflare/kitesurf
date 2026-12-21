// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic scope lowering for `with` statements.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{Resolved, ScopeFrame};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::ChunkId;
use crate::vm::sign_extend_24;
use smallvec::SmallVec;

use super::Ctx;

const WITH_SRC_CLOSURE: u8 = 0xFE;
const WITH_CLOSURE_MAGIC: u8 = 0x5A;
const WITH_PUSH: u8 = 0xA0;
const WITH_GET: u8 = 0xA1;
const WITH_SET: u8 = 0xA2;
const WITH_TYPEOF: u8 = 0xA3;
const WITH_DELETE: u8 = 0xA4;
const WITH_THIS: u8 = 0xA5;
const WITH_GET_REF: u8 = 0xA6;
const WITH_SET_REF: u8 = 0xA7;
const WITH_CAPTURE: u8 = 0xA8;
const PLAIN_MARK: u32 = 1 << 31;

fn with_custom(sub: u8, source: u8, skip: u8, reg: u8, atom: u16) -> [u32; 2] {
    [
        encode_abx(
            Opcode::Ext,
            ExtOp::PopWith as u8,
            u16::from(source) | (u16::from(skip) << 8),
        ),
        u32::from(atom) | (u32::from(reg) << 16) | (u32::from(sub) << 24),
    ]
}

fn op_width(op: Opcode) -> usize {
    match op {
        Opcode::Ext | Opcode::BinaryConst => 2,
        Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::AddIntImmJmp => 2,
        _ => 1,
    }
}

fn closure_header() -> u32 {
    let op = ExtOp::PopWith as u8;
    encode_abx(Opcode::Ext, op, WITH_SRC_CLOSURE as u16)
}

fn set_sub(
    span: Span,
    atom_idx: u16,
    pending_ref: &mut Option<u16>,
    lvalue_spans: &[(u32, u32)],
) -> u8 {
    let plain = lvalue_spans.contains(&(span.start | PLAIN_MARK, span.end));
    if plain || *pending_ref == Some(atom_idx) {
        *pending_ref = None;
        WITH_SET_REF
    } else {
        WITH_SET
    }
}

fn capture_plan(
    code: &[u32],
    spans: &[Span],
    start: usize,
    end: usize,
    marks: &[(u32, u32)],
) -> Vec<(usize, u16)> {
    let mut plan = Vec::new();
    let mut pc = start;
    while pc < end {
        let word = code[pc];
        let op = decode_op(word);
        if op == Opcode::Ext
            && decode_a(word) == ExtOp::SetGlobalIc as u8
            && let Some(span) = spans.get(pc).copied()
            && marks.iter().any(|&(s, e)| {
                s & PLAIN_MARK != 0 && (s & !PLAIN_MARK) == span.start && e == span.end
            })
        {
            let mut pos = pc;
            while pos > start
                && spans
                    .get(pos - 1)
                    .is_some_and(|s| s.start >= span.start && s.end <= span.end)
            {
                pos -= 1;
            }
            plan.push((pos, code.get(pc + 1).copied().unwrap_or(0) as u16));
        }
        pc += op_width(op);
    }
    plan.sort_by_key(|entry| entry.0);
    plan
}

fn is_delete_follow(id_span: Span, code: &[u32], spans: &[Span], next: usize) -> bool {
    let Some(&word) = code.get(next) else {
        return false;
    };
    if decode_op(word) != Opcode::LoadPrim || decode_bx(word) != PrimKind::True as u16 {
        return false;
    }
    let nspan = spans.get(next).copied().unwrap_or_default();
    nspan.start <= id_span.start
        && nspan.end >= id_span.end
        && (nspan.start != id_span.start || nspan.end != id_span.end)
}

fn is_undefined_receiver(code: &[u32], next: usize, dst: u8) -> bool {
    let Some(&word) = code.get(next) else {
        return false;
    };
    decode_op(word) == Opcode::LoadPrim
        && decode_bx(word) == PrimKind::Undefined as u16
        && decode_a(word) == dst + 1
}

fn with_lvalue_ident(arena: &AstArena, expr: ExprId) -> Option<Span> {
    let mut id = expr;
    while let ExprKind::Paren { inner } = arena.expr(id).kind {
        id = inner;
    }
    let node = arena.expr(id);
    matches!(node.kind, ExprKind::Identifier(_)).then_some(node.span)
}

fn collect_pat_lvalue(arena: &AstArena, pat: PatId, out: &mut Vec<(u32, u32)>) {
    if pat.is_none() {
        return;
    }
    match &arena.pat(pat).kind {
        PatKind::Ident(_) => {}
        PatKind::Array { elems } => {
            for &elem in arena.pat_items(*elems) {
                collect_pat_lvalue(arena, elem, out);
            }
        }
        PatKind::Object { props } => {
            for prop in arena.pat_props(*props) {
                match prop {
                    PatProp::KeyValue { key, value } => {
                        if let PropKey::Computed(expr) = key {
                            collect_expr_lvalue(arena, *expr, out);
                        }
                        collect_pat_lvalue(arena, *value, out);
                    }
                    PatProp::Shorthand { init, .. } => collect_expr_lvalue(arena, *init, out),
                    PatProp::Rest(rest) => collect_pat_lvalue(arena, *rest, out),
                }
            }
        }
        PatKind::Default { pat, init } => {
            collect_pat_lvalue(arena, *pat, out);
            collect_expr_lvalue(arena, *init, out);
        }
        PatKind::Rest(inner) => collect_pat_lvalue(arena, *inner, out),
    }
}

fn collect_expr_lvalue(arena: &AstArena, expr: ExprId, out: &mut Vec<(u32, u32)>) {
    if expr.is_none() {
        return;
    }
    let node = arena.expr(expr);
    match &node.kind {
        ExprKind::Array { elems } => {
            for elem in arena.array_elems(*elems) {
                if let ArrayElem::Expr(expr) = elem {
                    collect_expr_lvalue(arena, *expr, out);
                }
            }
        }
        ExprKind::Object { props } => {
            for prop in arena.prop_items(*props) {
                match &arena.props[prop.0 as usize] {
                    PropAst::Init { key, value, .. } => {
                        if let PropKey::Computed(expr) = key {
                            collect_expr_lvalue(arena, *expr, out);
                        }
                        collect_expr_lvalue(arena, *value, out);
                    }
                    PropAst::Method { key, func, .. } => {
                        if let PropKey::Computed(expr) = key {
                            collect_expr_lvalue(arena, *expr, out);
                        }
                        collect_function_lvalue(arena, *func, out);
                    }
                    PropAst::Spread { arg } => collect_expr_lvalue(arena, *arg, out),
                    PropAst::CoverInitialized { init, .. } => {
                        collect_expr_lvalue(arena, *init, out)
                    }
                }
            }
        }
        ExprKind::Template { parts } => {
            for part in arena.template_parts(*parts) {
                if let TemplatePart::Expr(expr) = part {
                    collect_expr_lvalue(arena, *expr, out);
                }
            }
        }
        ExprKind::TaggedTemplate { tag, parts } => {
            collect_expr_lvalue(arena, *tag, out);
            for part in arena.template_parts(*parts) {
                if let TemplatePart::Expr(expr) = part {
                    collect_expr_lvalue(arena, *expr, out);
                }
            }
        }
        ExprKind::Function(func) | ExprKind::Arrow(func) => {
            collect_function_lvalue(arena, *func, out)
        }
        ExprKind::Class(class) => collect_class_lvalue(arena, *class, out),
        ExprKind::Unary { arg, .. } => collect_expr_lvalue(arena, *arg, out),
        ExprKind::Update { arg, .. } => {
            if let Some(span) = with_lvalue_ident(arena, *arg) {
                out.push((span.start, span.end));
                out.push((node.span.start, node.span.end));
            }
            collect_expr_lvalue(arena, *arg, out);
        }
        ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
            collect_expr_lvalue(arena, *left, out);
            collect_expr_lvalue(arena, *right, out);
        }
        ExprKind::Assign { op, target, value } => {
            if let Some(span) = with_lvalue_ident(arena, *target) {
                if *op == AssignOp::Assign {
                    out.push((node.span.start | PLAIN_MARK, node.span.end));
                } else {
                    out.push((span.start, span.end));
                    out.push((node.span.start, node.span.end));
                }
            }
            collect_expr_lvalue(arena, *target, out);
            collect_expr_lvalue(arena, *value, out);
        }
        ExprKind::Conditional {
            test,
            consequent,
            alternate,
        } => {
            collect_expr_lvalue(arena, *test, out);
            collect_expr_lvalue(arena, *consequent, out);
            collect_expr_lvalue(arena, *alternate, out);
        }
        ExprKind::Sequence { items } => {
            for &item in arena.expr_items(*items) {
                collect_expr_lvalue(arena, item, out);
            }
        }
        ExprKind::Member {
            object, property, ..
        } => {
            collect_expr_lvalue(arena, *object, out);
            if let MemberProp::Expr(expr) = property {
                collect_expr_lvalue(arena, *expr, out);
            }
        }
        ExprKind::Call { callee, args, .. } => {
            collect_expr_lvalue(arena, *callee, out);
            for &arg in arena.expr_items(*args) {
                collect_expr_lvalue(arena, arg, out);
            }
        }
        ExprKind::New { callee, args } => {
            collect_expr_lvalue(arena, *callee, out);
            for &arg in arena.expr_items(*args) {
                collect_expr_lvalue(arena, arg, out);
            }
        }
        ExprKind::Spread { arg } | ExprKind::Yield { arg, .. } | ExprKind::Await { arg } => {
            collect_expr_lvalue(arena, *arg, out)
        }
        ExprKind::ImportCall { args } => {
            for &arg in arena.expr_items(*args) {
                collect_expr_lvalue(arena, arg, out);
            }
        }
        ExprKind::Paren { inner } => collect_expr_lvalue(arena, *inner, out),
        _ => {}
    }
}

fn collect_function_lvalue(arena: &AstArena, func: FnId, out: &mut Vec<(u32, u32)>) {
    let node = &arena.functions[func.0 as usize];
    for &pat in arena.pat_items(node.params) {
        collect_pat_lvalue(arena, pat, out);
    }
    if !node.expr_body.is_none() {
        collect_expr_lvalue(arena, node.expr_body, out);
    } else {
        for &stmt in arena.stmt_items(node.body) {
            collect_stmt_lvalue(arena, stmt, out);
        }
    }
}

fn collect_class_lvalue(arena: &AstArena, class: ClassId, out: &mut Vec<(u32, u32)>) {
    let node = &arena.classes[class.0 as usize];
    collect_expr_lvalue(arena, node.heritage, out);
    for elem in arena.class_elems(node.elems) {
        match elem {
            ClassElementAst::Method { key, func, .. } => {
                if let PropKey::Computed(expr) = key {
                    collect_expr_lvalue(arena, *expr, out);
                }
                collect_function_lvalue(arena, *func, out);
            }
            ClassElementAst::Field { key, value, .. } => {
                if let PropKey::Computed(expr) = key {
                    collect_expr_lvalue(arena, *expr, out);
                }
                collect_expr_lvalue(arena, *value, out);
            }
            ClassElementAst::StaticBlock { body, .. } => {
                for &stmt in arena.stmt_items(*body) {
                    collect_stmt_lvalue(arena, stmt, out);
                }
            }
        }
    }
}

fn collect_stmt_lvalue(arena: &AstArena, stmt: StmtId, out: &mut Vec<(u32, u32)>) {
    if stmt.is_none() {
        return;
    }
    match &arena.stmt(stmt).kind {
        StmtKind::Block { body } => {
            for &child in arena.stmt_items(*body) {
                collect_stmt_lvalue(arena, child, out);
            }
        }
        StmtKind::Expr { expr }
        | StmtKind::Throw { arg: expr }
        | StmtKind::Return { arg: expr } => collect_expr_lvalue(arena, *expr, out),
        StmtKind::VarDecl { decls, .. } => {
            for decl in arena.declarators(*decls) {
                collect_pat_lvalue(arena, decl.pat, out);
                collect_expr_lvalue(arena, decl.init, out);
            }
        }
        StmtKind::If {
            test,
            consequent,
            alternate,
        } => {
            collect_expr_lvalue(arena, *test, out);
            collect_stmt_lvalue(arena, *consequent, out);
            collect_stmt_lvalue(arena, *alternate, out);
        }
        StmtKind::For {
            init,
            test,
            update,
            body,
        } => {
            match init {
                ForInit::Expr(expr) => collect_expr_lvalue(arena, *expr, out),
                ForInit::Var(_, decls) => {
                    for decl in arena.declarators(*decls) {
                        collect_pat_lvalue(arena, decl.pat, out);
                        collect_expr_lvalue(arena, decl.init, out);
                    }
                }
                ForInit::None => {}
            }
            collect_expr_lvalue(arena, *test, out);
            collect_expr_lvalue(arena, *update, out);
            collect_stmt_lvalue(arena, *body, out);
        }
        StmtKind::ForIn { left, right, body }
        | StmtKind::ForOf {
            left, right, body, ..
        } => {
            match left {
                ForHead::Expr(expr) => collect_expr_lvalue(arena, *expr, out),
                ForHead::Var(_, decls) => {
                    for decl in arena.declarators(*decls) {
                        collect_pat_lvalue(arena, decl.pat, out);
                        collect_expr_lvalue(arena, decl.init, out);
                    }
                }
            }
            collect_expr_lvalue(arena, *right, out);
            collect_stmt_lvalue(arena, *body, out);
        }
        StmtKind::While { test, body } | StmtKind::DoWhile { test, body } => {
            collect_expr_lvalue(arena, *test, out);
            collect_stmt_lvalue(arena, *body, out);
        }
        StmtKind::Switch {
            discriminant,
            cases,
        } => {
            collect_expr_lvalue(arena, *discriminant, out);
            for case in arena.cases(*cases) {
                collect_expr_lvalue(arena, case.test, out);
                for &child in arena.stmt_items(case.consequent) {
                    collect_stmt_lvalue(arena, child, out);
                }
            }
        }
        StmtKind::Try {
            block,
            handler,
            finalizer,
        } => {
            collect_stmt_lvalue(arena, *block, out);
            if let Some(clause) = handler {
                collect_pat_lvalue(arena, clause.param, out);
                collect_stmt_lvalue(arena, clause.body, out);
            }
            collect_stmt_lvalue(arena, *finalizer, out);
        }
        StmtKind::With { object, body } => {
            collect_expr_lvalue(arena, *object, out);
            collect_stmt_lvalue(arena, *body, out);
        }
        StmtKind::Labeled { body, .. } => collect_stmt_lvalue(arena, *body, out),
        StmtKind::FunctionDecl { func } => collect_function_lvalue(arena, *func, out),
        StmtKind::ClassDecl { class } => collect_class_lvalue(arena, *class, out),
        _ => {}
    }
}

impl<'a> Compiler<'a> {
    pub(super) fn compile_with(
        &mut self,
        object: ExprId,
        body: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let obj = self.alloc_temp(span)?;
        self.compile_expr_to(object, obj)?;
        let head = self.alloc_hidden_local(span)?;
        let _this = self.alloc_hidden_local(span)?;
        let _ref_obj = self.alloc_hidden_local(span)?;
        let _ref_atom = self.alloc_hidden_local(span)?;
        let mut lvalue_spans = Vec::new();
        collect_stmt_lvalue(self.arena, body, &mut lvalue_spans);
        let parent = ctx.with_stack.last().copied().unwrap_or(WITH_SRC_CLOSURE);
        let push_header = encode_abx(
            Opcode::Ext,
            ExtOp::PopWith as u8,
            u16::from(obj) | (u16::from(parent) << 8),
        );
        let push_payload = (u32::from(head) << 16) | (u32::from(WITH_PUSH) << 24);
        self.emit(push_header, span);
        self.emit(push_payload, span);
        self.ctx_mut().flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        let start = self.ctx().code.len();
        let chunks_before = self.chunks.len();
        let saved = self.hide_with_scopes();
        ctx.with_stack.push(head);
        let result = self.compile_stmt_with(body, ctx);
        ctx.with_stack.pop();
        self.restore_with_scopes(saved);
        if result.is_ok() {
            let end = self.ctx().code.len();
            if let Err(error) = self.rewrite_cur_with(start, end, head, &lvalue_spans) {
                self.free_temps(mark);
                return Err(error);
            }
            if let Err(error) = self.rewrite_new_chunks(chunks_before, &lvalue_spans) {
                self.free_temps(mark);
                return Err(error);
            }
        }
        self.free_temps(mark);
        result
    }

    fn hide_with_scopes(&mut self) -> Vec<(usize, SmallVec<[ScopeFrame; 1]>)> {
        let mut saved = Vec::new();
        let mut next = Some(self.cur);
        while let Some(index) = next {
            let original = std::mem::take(&mut self.funcs[index].scopes);
            let mut hidden = original.clone();
            let this_atom = self.atom_this;
            for frame in hidden.iter_mut() {
                let start_reg = frame.start_reg;
                let mut fresh = ScopeFrame::new(start_reg);
                for binding in &frame.bindings {
                    if binding.atom == this_atom {
                        fresh.push_binding(*binding);
                    }
                }
                *frame = fresh;
            }
            self.funcs[index].scopes = hidden;
            saved.push((index, original));
            next = self.funcs.get(index).and_then(|func| func.parent);
        }
        saved
    }

    fn restore_with_scopes(&mut self, saved: Vec<(usize, SmallVec<[ScopeFrame; 1]>)>) {
        for (index, scopes) in saved {
            if let Some(func) = self.funcs.get_mut(index) {
                func.scopes = scopes;
            }
        }
    }

    fn with_read_fallback(
        &mut self,
        atom: Atom,
        dst: u8,
        span: Span,
    ) -> Result<(u8, Vec<u32>), JsError> {
        let _ = span;
        match self.resolve_name(atom)? {
            Resolved::Local { reg, .. } => Ok((1, vec![encode_abx(Opcode::Mov, dst, reg as u16)])),
            Resolved::WideLocal { slot, .. } => Ok((
                2,
                vec![
                    encode_abx(Opcode::Ext, ExtOp::GetWideLocal as u8, dst as u16),
                    u32::from(slot),
                ],
            )),
            Resolved::Upval { index, .. } => {
                Ok((1, vec![encode_abx(Opcode::GetUpval, dst, index)]))
            }
            Resolved::Global => Ok((0, Vec::new())),
        }
    }

    fn with_set_fallback(
        &mut self,
        atom: Atom,
        value_reg: u8,
        span: Span,
    ) -> Result<(u8, Vec<u32>), JsError> {
        let _ = span;
        match self.resolve_name(atom)? {
            Resolved::Local { reg, .. } => {
                Ok((1, vec![encode_abx(Opcode::Mov, reg, value_reg as u16)]))
            }
            Resolved::WideLocal { slot, .. } => Ok((
                2,
                vec![
                    encode_abx(Opcode::Ext, ExtOp::SetWideLocal as u8, value_reg as u16),
                    u32::from(slot),
                ],
            )),
            Resolved::Upval { index, .. } => {
                Ok((1, vec![encode_abx(Opcode::SetUpval, value_reg, index)]))
            }
            Resolved::Global => Ok((0, Vec::new())),
        }
    }

    fn with_typeof_fallback(
        &mut self,
        atom: Atom,
        dst: u8,
        span: Span,
    ) -> Result<(u8, Vec<u32>), JsError> {
        let _ = span;
        match self.resolve_name(atom)? {
            Resolved::Local { reg, .. } => Ok((
                2,
                vec![
                    encode_abx(Opcode::Ext, ExtOp::TypeOf as u8, dst as u16),
                    u32::from(reg),
                ],
            )),
            Resolved::WideLocal { slot, .. } => Ok((
                4,
                vec![
                    encode_abx(Opcode::Ext, ExtOp::GetWideLocal as u8, dst as u16),
                    u32::from(slot),
                    encode_abx(Opcode::Ext, ExtOp::TypeOf as u8, dst as u16),
                    u32::from(dst),
                ],
            )),
            Resolved::Upval { index, .. } => Ok((
                3,
                vec![
                    encode_abx(Opcode::GetUpval, dst, index),
                    encode_abx(Opcode::Ext, ExtOp::TypeOf as u8, dst as u16),
                    u32::from(dst),
                ],
            )),
            Resolved::Global => Ok((0, Vec::new())),
        }
    }

    fn insert_cur_words(&mut self, at: usize, words: &[u32], span: Span) {
        let cur = self.cur;
        for (offset, &word) in words.iter().enumerate() {
            let pos = at + offset;
            let f = &mut self.funcs[cur];
            f.code.insert(pos, word);
            f.spans.insert(pos, span);
            for label in f.labels.iter_mut().flatten() {
                if *label >= pos {
                    *label += 1;
                }
            }
            for fixup in &mut f.fixups {
                if fixup.pc >= pos {
                    fixup.pc += 1;
                }
            }
            for handler in &mut f.handlers_pending {
                if handler.try_start >= pos {
                    handler.try_start += 1;
                }
                if handler.try_end >= pos {
                    handler.try_end += 1;
                }
                if handler.handler >= pos {
                    handler.handler += 1;
                }
            }
        }
    }

    fn rewrite_cur_with(
        &mut self,
        start: usize,
        end: usize,
        source: u8,
        lvalue_spans: &[(u32, u32)],
    ) -> Result<(), JsError> {
        let cur = self.cur;
        let plan = capture_plan(
            &self.funcs[cur].code,
            &self.funcs[cur].spans,
            start,
            end,
            lvalue_spans,
        );
        for &(pos, atom_idx) in plan.iter().rev() {
            let span = self.funcs[cur].spans.get(pos).copied().unwrap_or_default();
            let custom = with_custom(WITH_CAPTURE, source, 0, 0, atom_idx);
            self.insert_cur_words(pos, &custom, span);
        }
        let mut pc = start;
        let mut end = end + plan.len() * 2;
        let mut pending_ref: Option<u16> = None;
        while pc < end {
            let word = self.funcs[cur].code[pc];
            let op = decode_op(word);
            let span = self.funcs[cur].spans.get(pc).copied().unwrap_or_default();
            if op == Opcode::GetGlobalIc {
                let dst = decode_a(word);
                let atom_idx = decode_bx(word);
                if pc + 1 < end
                    && is_delete_follow(span, &self.funcs[cur].code, &self.funcs[cur].spans, pc + 1)
                {
                    let custom = with_custom(WITH_DELETE, source, 0, dst, atom_idx);
                    self.funcs[cur].code[pc] = custom[0];
                    self.insert_cur_words(pc + 1, &[custom[1]], span);
                    end += 1;
                    pc += 2;
                    continue;
                }
                let call_this =
                    if pc + 1 < end && is_undefined_receiver(&self.funcs[cur].code, pc + 1, dst) {
                        Some(dst + 1)
                    } else {
                        None
                    };
                let atom = self.funcs[cur]
                    .chunk_atoms
                    .get(usize::from(atom_idx))
                    .copied()
                    .unwrap_or(Atom::INVALID);
                let is_lvalue = lvalue_spans.contains(&(span.start, span.end));
                if is_lvalue {
                    pending_ref = Some(atom_idx);
                }
                let (skip, fallback) = self.with_read_fallback(atom, dst, span)?;
                let sub = if is_lvalue { WITH_GET_REF } else { WITH_GET };
                let custom = with_custom(sub, source, skip, dst, atom_idx);
                self.funcs[cur].code[pc] = custom[0];
                self.insert_cur_words(pc + 1, &[custom[1]], span);
                end += 1;
                let mut insert_at = pc + 2;
                if !fallback.is_empty() {
                    self.insert_cur_words(insert_at, &fallback, span);
                    insert_at += fallback.len();
                    end += fallback.len();
                }
                if let Some(this_reg) = call_this {
                    let this = with_custom(WITH_THIS, source, 0, this_reg, 0);
                    self.funcs[cur].code[insert_at] = this[0];
                    self.insert_cur_words(insert_at + 1, &[this[1]], span);
                    end += 1;
                    pc += 2 + fallback.len() + 2;
                } else {
                    pc += 2 + fallback.len();
                }
                continue;
            }
            if op == Opcode::Ext {
                let payload = self.funcs[cur].code.get(pc + 1).copied().unwrap_or(0);
                let subop = decode_a(word);
                if subop == ExtOp::SetGlobalIc as u8 {
                    let value_reg = decode_bx(word) as u8;
                    let atom_idx = payload as u16;
                    let atom = self.funcs[cur]
                        .chunk_atoms
                        .get(usize::from(atom_idx))
                        .copied()
                        .unwrap_or(Atom::INVALID);
                    let (skip, fallback) = self.with_set_fallback(atom, value_reg, span)?;
                    let sub = set_sub(span, atom_idx, &mut pending_ref, lvalue_spans);
                    let custom = with_custom(sub, source, skip, value_reg, atom_idx);
                    self.funcs[cur].code[pc] = custom[0];
                    self.funcs[cur].code[pc + 1] = custom[1];
                    if !fallback.is_empty() {
                        self.insert_cur_words(pc + 2, &fallback, span);
                        end += fallback.len();
                    }
                    pc += 2 + fallback.len();
                    continue;
                }
                if subop == ExtOp::TypeOfGlobal as u8 {
                    let dst = decode_bx(word) as u8;
                    let atom_idx = payload as u16;
                    let atom = self.funcs[cur]
                        .chunk_atoms
                        .get(usize::from(atom_idx))
                        .copied()
                        .unwrap_or(Atom::INVALID);
                    let (skip, fallback) = self.with_typeof_fallback(atom, dst, span)?;
                    let custom = with_custom(WITH_TYPEOF, source, skip, dst, atom_idx);
                    self.funcs[cur].code[pc] = custom[0];
                    self.funcs[cur].code[pc + 1] = custom[1];
                    if !fallback.is_empty() {
                        self.insert_cur_words(pc + 2, &fallback, span);
                        end += fallback.len();
                    }
                    pc += 2 + fallback.len();
                    continue;
                }
                if subop == ExtOp::NewClosure as u8 && (payload >> 24) as u8 != WITH_CLOSURE_MAGIC {
                    let next = (payload & 0x00FF_FFFF)
                        | (u32::from(source) << 16)
                        | (u32::from(WITH_CLOSURE_MAGIC) << 24);
                    self.funcs[cur].code[pc + 1] = next;
                }
                pc += 2;
                continue;
            }
            pc += 1;
        }
        Ok(())
    }

    fn rewrite_new_chunks(
        &mut self,
        before: usize,
        lvalue_spans: &[(u32, u32)],
    ) -> Result<(), JsError> {
        let total = self.chunks.len();
        for index in before + 1..=total {
            let Some(raw) = core::num::NonZeroU32::new(index as u32) else {
                continue;
            };
            self.rewrite_chunk_with(ChunkId::new(raw), lvalue_spans)?;
        }
        Ok(())
    }

    fn rewrite_chunk_with(
        &mut self,
        id: ChunkId,
        lvalue_spans: &[(u32, u32)],
    ) -> Result<(), JsError> {
        let Some(body) = self
            .chunks
            .get_mut(id)
            .and_then(|chunk| chunk.as_resident_mut())
        else {
            return Ok(());
        };
        let old_code = body.code.clone();
        let old_spans = body.spans.clone();
        let old_len = old_code.len();
        let mut new_code = Vec::with_capacity(old_len + 8);
        let mut new_spans = Vec::with_capacity(old_len + 8);
        let mut map = vec![0u32; old_len + 1];
        let mut jumps: Vec<(usize, i64)> = Vec::new();
        let plan = capture_plan(&old_code, &old_spans, 0, old_len, lvalue_spans);
        let mut capture_idx = 0usize;
        let mut pending_this: Option<usize> = None;
        let mut pending_ref: Option<u16> = None;
        let mut bumped = false;
        let mut i = 0usize;
        while i < old_len {
            let new_pc = new_code.len();
            map[i] = new_pc as u32;
            let span = old_spans.get(i).copied().unwrap_or_default();
            while capture_idx < plan.len() && plan[capture_idx].0 == i {
                let atom_idx = plan[capture_idx].1;
                let header = closure_header();
                let payload = u32::from(atom_idx) | (u32::from(WITH_CAPTURE) << 24);
                new_code.push(header);
                new_spans.push(span);
                new_code.push(payload);
                new_spans.push(span);
                capture_idx += 1;
            }
            if pending_this == Some(i) {
                let dst = decode_a(old_code[i]);
                let header = closure_header();
                let payload = (u32::from(dst) << 16) | (u32::from(WITH_THIS) << 24);
                new_code.push(header);
                new_spans.push(span);
                new_code.push(payload);
                new_spans.push(span);
                pending_this = None;
                i += 1;
                continue;
            }
            let word = old_code[i];
            let op = decode_op(word);
            if op == Opcode::GetGlobalIc {
                let dst = decode_a(word);
                let atom_idx = decode_bx(word);
                let is_delete =
                    i + 1 < old_len && is_delete_follow(span, &old_code, &old_spans, i + 1);
                let is_lvalue = !is_delete && lvalue_spans.contains(&(span.start, span.end));
                if is_lvalue {
                    pending_ref = Some(atom_idx);
                }
                let sub = if is_delete {
                    WITH_DELETE
                } else if is_lvalue {
                    WITH_GET_REF
                } else {
                    WITH_GET
                };
                let header = closure_header();
                let payload = u32::from(atom_idx) | (u32::from(dst) << 16) | (u32::from(sub) << 24);
                new_code.push(header);
                new_spans.push(span);
                new_code.push(payload);
                new_spans.push(span);
                if !is_delete {
                    bumped = true;
                    if is_undefined_receiver(&old_code, i + 1, dst) {
                        pending_this = Some(i + 1);
                    }
                }
                i += 1;
                continue;
            }
            if op == Opcode::Ext {
                let subop = decode_a(word);
                let payload = old_code.get(i + 1).copied().unwrap_or(0);
                if subop == ExtOp::SetGlobalIc as u8 {
                    let value_reg = decode_bx(word) as u8;
                    let atom_idx = payload as u16;
                    let sub = set_sub(span, atom_idx, &mut pending_ref, lvalue_spans);
                    let header = closure_header();
                    let output =
                        u32::from(atom_idx) | (u32::from(value_reg) << 16) | (u32::from(sub) << 24);
                    new_code.push(header);
                    new_spans.push(span);
                    new_code.push(output);
                    new_spans.push(old_spans.get(i + 1).copied().unwrap_or(span));
                    map[i + 1] = new_pc as u32;
                    bumped = true;
                    i += 2;
                    continue;
                }
                if subop == ExtOp::TypeOfGlobal as u8 {
                    let dst = decode_bx(word) as u8;
                    let atom_idx = payload as u16;
                    let header = closure_header();
                    let output = u32::from(atom_idx)
                        | (u32::from(dst) << 16)
                        | (u32::from(WITH_TYPEOF) << 24);
                    new_code.push(header);
                    new_spans.push(span);
                    new_code.push(output);
                    new_spans.push(old_spans.get(i + 1).copied().unwrap_or(span));
                    map[i + 1] = new_pc as u32;
                    bumped = true;
                    i += 2;
                    continue;
                }
                if subop == ExtOp::NewClosure as u8 {
                    let output = if (payload >> 24) as u8 == WITH_CLOSURE_MAGIC {
                        payload
                    } else {
                        (payload & 0x00FF_FFFF)
                            | (u32::from(WITH_SRC_CLOSURE) << 16)
                            | (u32::from(WITH_CLOSURE_MAGIC) << 24)
                    };
                    new_code.push(word);
                    new_spans.push(span);
                    new_code.push(output);
                    new_spans.push(old_spans.get(i + 1).copied().unwrap_or(span));
                    map[i + 1] = new_pc as u32;
                    i += 2;
                    continue;
                }
            }
            let width = op_width(op);
            let target = match op {
                Opcode::Jmp => Some(i as i64 + 1 + i64::from(decode_sjx(word))),
                Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
                    Some(i as i64 + 1 + i64::from(decode_sbx(word)))
                }
                Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
                    Some(i as i64 + 1 + i64::from(decode_imm8(word)))
                }
                Opcode::LtJmpFalseImm
                | Opcode::LeJmpFalseImm
                | Opcode::EqJmpFalseImm
                | Opcode::AddIntImmJmp => Some(i as i64 + 2 + sign_extend_24(old_code[i + 1])),
                Opcode::Ext => {
                    let sub = decode_a(word);
                    if sub == ExtOp::IterNext as u8
                        || sub == ExtOp::ForInNext as u8
                        || sub == ExtOp::JmpIfNullish as u8
                        || sub == ExtOp::JmpIfNotNullish as u8
                    {
                        Some(i as i64 + 2 + sign_extend_24(old_code[i + 1]))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            for offset in 0..width {
                if i + offset < old_len {
                    new_code.push(old_code[i + offset]);
                    new_spans.push(old_spans.get(i + offset).copied().unwrap_or(span));
                    map[i + offset] = new_pc as u32;
                }
            }
            if let Some(old_target) = target {
                jumps.push((new_pc, old_target));
            }
            i += width;
        }
        map[old_len] = new_code.len() as u32;
        for (new_pc, old_target) in jumps {
            let target = map
                .get(old_target as usize)
                .copied()
                .unwrap_or(new_code.len() as u32) as i64;
            let header = new_code[new_pc];
            match decode_op(header) {
                Opcode::Jmp => {
                    let delta = target - (new_pc as i64 + 1);
                    new_code[new_pc] = encode_sjx(Opcode::Jmp, delta as i32);
                }
                Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
                    let delta = target - (new_pc as i64 + 1);
                    new_code[new_pc] =
                        encode_abx(decode_op(header), decode_a(header), delta as i16 as u16);
                }
                Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
                    let delta = target - (new_pc as i64 + 1);
                    new_code[new_pc] = encode_abci(
                        decode_op(header),
                        decode_a(header),
                        decode_b(header),
                        delta as i8,
                    );
                }
                Opcode::Ext
                | Opcode::LtJmpFalseImm
                | Opcode::LeJmpFalseImm
                | Opcode::EqJmpFalseImm
                | Opcode::AddIntImmJmp => {
                    let delta = (target - (new_pc as i64 + 2)) as i32;
                    if new_pc + 1 < new_code.len() {
                        new_code[new_pc + 1] =
                            (new_code[new_pc + 1] & 0xFF00_0000) | ((delta as u32) & 0x00FF_FFFF);
                    }
                }
                _ => {}
            }
        }
        for handler in &mut body.handlers {
            handler.try_start = map
                .get(handler.try_start as usize)
                .copied()
                .unwrap_or(handler.try_start);
            handler.try_end = map
                .get(handler.try_end as usize)
                .copied()
                .unwrap_or(handler.try_end);
            handler.handler_pc = map
                .get(handler.handler_pc as usize)
                .copied()
                .unwrap_or(handler.handler_pc);
        }
        if bumped {
            body.max_regs = body.max_regs.saturating_add(3);
        }
        body.code = new_code;
        body.spans = new_spans;
        Ok(())
    }
}
