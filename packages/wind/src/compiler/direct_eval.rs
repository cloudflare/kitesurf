// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval compilation: caller scope bindings, Annex B hoisting, and eval AST wrapping.

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkFlags, ExtOp, Opcode, UpvalueDesc};
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{
    analyze_lexicals, collect_block_lexicals, collect_function_vars, pattern_names, BindingKind,
    NameList,
};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::ChunkId;
use smallvec::SmallVec;

fn collect_lexical_names(arena: &AstArena, stmts: &[StmtId], out: &mut SmallVec<[Atom; 16]>) {
    for decl in collect_block_lexicals(arena, stmts) {
        if decl.kind != BindingKind::Function {
            out.push(decl.atom);
        }
    }
    for &stmt_id in stmts {
        if stmt_id.is_none() {
            continue;
        }
        let mut names = NameList::new();
        match &arena.stmt(stmt_id).kind {
            StmtKind::VarDecl { kind, decls } if *kind != VarKind::Var => {
                for decl in arena.declarators(*decls) {
                    pattern_names(arena, decl.pat, &mut names);
                }
            }
            StmtKind::ClassDecl { class } => {
                if let Some(atom) = arena.classes[class.0 as usize].name {
                    out.push(atom);
                }
            }
            StmtKind::Block { body } => collect_lexical_names(arena, arena.stmt_items(*body), out),
            StmtKind::If {
                consequent,
                alternate,
                ..
            } => {
                collect_lexical_stmt(arena, *consequent, out);
                collect_lexical_stmt(arena, *alternate, out);
            }
            StmtKind::While { body, .. }
            | StmtKind::DoWhile { body, .. }
            | StmtKind::Labeled { body, .. }
            | StmtKind::With { body, .. } => collect_lexical_stmt(arena, *body, out),
            StmtKind::For { init, body, .. } => {
                if let ForInit::Var(VarKind::Let | VarKind::Const, decls) = init {
                    for decl in arena.declarators(*decls) {
                        pattern_names(arena, decl.pat, &mut names);
                    }
                }
                collect_lexical_stmt(arena, *body, out);
            }
            StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
                if let ForHead::Var(VarKind::Let | VarKind::Const, decls) = left {
                    for decl in arena.declarators(*decls) {
                        pattern_names(arena, decl.pat, &mut names);
                    }
                }
                collect_lexical_stmt(arena, *body, out);
            }
            StmtKind::Switch { cases, .. } => {
                for case in arena.cases(*cases) {
                    collect_lexical_names(arena, arena.stmt_items(case.consequent), out);
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                if let StmtKind::Block { body } = &arena.stmt(*block).kind {
                    collect_lexical_names(arena, arena.stmt_items(*body), out);
                }
                if let Some(clause) = handler {
                    if !clause.param.is_none()
                        && !matches!(arena.pat(clause.param).kind, PatKind::Ident(_))
                    {
                        pattern_names(arena, clause.param, &mut names);
                    }
                    if let StmtKind::Block { body } = &arena.stmt(clause.body).kind {
                        collect_lexical_names(arena, arena.stmt_items(*body), out);
                    }
                }
                if !finalizer.is_none()
                    && let StmtKind::Block { body } = &arena.stmt(*finalizer).kind
                {
                    collect_lexical_names(arena, arena.stmt_items(*body), out);
                }
            }
            _ => {}
        }
        out.extend(names.into_iter().map(|(atom, _)| atom));
    }
}

fn collect_lexical_stmt(arena: &AstArena, stmt_id: StmtId, out: &mut SmallVec<[Atom; 16]>) {
    if !stmt_id.is_none() {
        collect_lexical_names(arena, &[stmt_id], out);
    }
}

fn collect_nested_functions(
    arena: &AstArena,
    stmts: &[StmtId],
    out: &mut SmallVec<[(Atom, FnId); 8]>,
) {
    for &stmt_id in stmts {
        if stmt_id.is_none() {
            continue;
        }
        match &arena.stmt(stmt_id).kind {
            StmtKind::FunctionDecl { func } => {
                if let Some(atom) = arena.functions[func.0 as usize].name {
                    out.push((atom, *func));
                }
            }
            StmtKind::Block { body } => {
                collect_nested_functions(arena, arena.stmt_items(*body), out);
            }
            StmtKind::If {
                consequent,
                alternate,
                ..
            } => collect_nested_functions(arena, &[*consequent, *alternate], out),
            StmtKind::While { body, .. }
            | StmtKind::DoWhile { body, .. }
            | StmtKind::Labeled { body, .. }
            | StmtKind::With { body, .. }
            | StmtKind::For { body, .. }
            | StmtKind::ForIn { body, .. }
            | StmtKind::ForOf { body, .. } => collect_nested_functions(arena, &[*body], out),
            StmtKind::Switch { cases, .. } => {
                for case in arena.cases(*cases) {
                    collect_nested_functions(arena, arena.stmt_items(case.consequent), out);
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                collect_nested_functions(arena, &[*block, *finalizer], out);
                if let Some(clause) = handler {
                    collect_nested_functions(arena, &[clause.body], out);
                }
            }
            _ => {}
        }
    }
}

fn wrap_function_block(arena: &mut AstArena, id: StmtId) -> StmtId {
    if !matches!(arena.stmt(id).kind, StmtKind::FunctionDecl { .. }) {
        return id;
    }
    let span = arena.stmt(id).span;
    let range = arena.append_stmts(&[id]);
    arena.push_stmt(StmtKind::Block { body: range }, span)
}

fn wrap_block_contents(arena: &mut AstArena, child: StmtId) {
    let StmtKind::Block { body } = arena.stmt(child).kind else {
        return;
    };
    let ids: SmallVec<[StmtId; 8]> = arena.stmt_items(body).iter().copied().collect();
    for nested in ids {
        if !matches!(arena.stmt(nested).kind, StmtKind::FunctionDecl { .. }) {
            wrap_eval_children(arena, nested);
        }
    }
}

fn hoist_unresolved(
    c: &mut Compiler<'_>,
    atom: Atom,
    kind: BindingKind,
    caller_script: bool,
    span: Span,
) -> Result<(), JsError> {
    if !caller_script {
        let (reg, wide) = c.alloc_local_slot(span)?;
        c.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
        return Ok(());
    }
    if kind == BindingKind::Var {
        let idx = c.chunk_atom_idx(atom)?;
        c.emit_ext(ExtOp::DeclareGlobalVar, 0, u32::from(idx), span);
    }
    if c.local_binding(atom).is_none() {
        c.bind_local(atom, kind, 0, 0, false, true)?;
    }
    Ok(())
}

fn wrap_eval_children(arena: &mut AstArena, id: StmtId) {
    if id.is_none() {
        return;
    }
    enum Kids {
        None,
        Pair(StmtId, StmtId),
        One(StmtId),
        Block(Range),
        Switch(Range),
        Try(StmtId, Option<StmtId>, StmtId),
    }
    let kids = match &arena.stmt(id).kind {
        StmtKind::If {
            consequent,
            alternate,
            ..
        } => Kids::Pair(*consequent, *alternate),
        StmtKind::While { body, .. }
        | StmtKind::DoWhile { body, .. }
        | StmtKind::Labeled { body, .. }
        | StmtKind::With { body, .. }
        | StmtKind::For { body, .. }
        | StmtKind::ForIn { body, .. }
        | StmtKind::ForOf { body, .. } => Kids::One(*body),
        StmtKind::Block { body } => Kids::Block(*body),
        StmtKind::Switch { cases, .. } => Kids::Switch(*cases),
        StmtKind::Try {
            block,
            handler,
            finalizer,
        } => Kids::Try(
            *block,
            handler.as_ref().map(|clause| clause.body),
            *finalizer,
        ),
        _ => Kids::None,
    };
    match kids {
        Kids::None => {}
        Kids::Pair(consequent, alternate) => {
            let wrap = |arena: &mut AstArena, child: StmtId| {
                if child.is_none() {
                    return child;
                }
                let wrapped = wrap_function_block(arena, child);
                if wrapped == child {
                    wrap_eval_children(arena, child);
                }
                wrapped
            };
            let (c, a) = (wrap(arena, consequent), wrap(arena, alternate));
            if let StmtKind::If {
                consequent: c_slot,
                alternate: a_slot,
                ..
            } = &mut arena.stmts[id.0 as usize].kind
            {
                *c_slot = c;
                *a_slot = a;
            }
        }
        Kids::One(body) => {
            let wrapped = if body.is_none() {
                body
            } else {
                let wrapped = wrap_function_block(arena, body);
                if wrapped == body {
                    wrap_eval_children(arena, body);
                }
                wrapped
            };
            match &mut arena.stmts[id.0 as usize].kind {
                StmtKind::While { body, .. }
                | StmtKind::DoWhile { body, .. }
                | StmtKind::Labeled { body, .. }
                | StmtKind::With { body, .. }
                | StmtKind::For { body, .. }
                | StmtKind::ForIn { body, .. }
                | StmtKind::ForOf { body, .. } => *body = wrapped,
                _ => {}
            }
        }
        Kids::Block(body) => {
            let ids: SmallVec<[StmtId; 8]> = arena.stmt_items(body).iter().copied().collect();
            for child in ids {
                if !matches!(arena.stmt(child).kind, StmtKind::FunctionDecl { .. }) {
                    wrap_eval_children(arena, child);
                }
            }
        }
        Kids::Switch(cases) => {
            let case_range = cases;
            let count = arena.cases(cases).len();
            for index in 0..count {
                let range = arena.case_list[case_range.start as usize + index].consequent;
                let start = range.start as usize;
                let len = range.len as usize;
                let ids: SmallVec<[StmtId; 8]> = arena.stmt_list[start..start + len]
                    .iter()
                    .copied()
                    .collect();
                for (offset, child) in ids.into_iter().enumerate() {
                    let wrapped = wrap_function_block(arena, child);
                    if wrapped == child {
                        wrap_eval_children(arena, child);
                    }
                    arena.stmt_list[start + offset] = wrapped;
                }
            }
        }
        Kids::Try(block, handler, finalizer) => {
            for child in [block, finalizer]
                .into_iter()
                .chain(handler)
                .filter(|child| !child.is_none())
            {
                wrap_block_contents(arena, child);
            }
        }
    }
}

fn wrap_eval_arena(arena: &mut AstArena, body: Range) {
    let ids: SmallVec<[StmtId; 16]> = arena.stmt_items(body).iter().copied().collect();
    for id in ids {
        if !matches!(arena.stmt(id).kind, StmtKind::FunctionDecl { .. }) {
            wrap_eval_children(arena, id);
        }
    }
}

fn eval_binding_kind(code: u8) -> BindingKind {
    match code {
        0 => BindingKind::Var,
        1 => BindingKind::Let,
        2 => BindingKind::Function,
        3 => BindingKind::Param,
        4 => BindingKind::Arguments,
        _ => BindingKind::Catch,
    }
}

/// Binds a name the caller holds as an upvalue unless a caller local shadows it; eval then
/// shares the caller closure's cell rather than reading a caller register.
fn bind_captured(c: &mut Compiler<'_>, atom: Atom) -> Result<Option<u32>, JsError> {
    if c.local_binding(atom).is_some() {
        return Ok(None);
    }
    c.bind_local(atom, BindingKind::Var, 0, 0, false, false)?;
    Ok(c.local_binding(atom).map(|binding| binding.id))
}

fn compile_eval_statements(
    c: &mut Compiler<'_>,
    arena: &AstArena,
    stmts: &[StmtId],
    parent_annex: &[Atom],
    span: Span,
) -> Result<(), JsError> {
    for &stmt in stmts {
        let mut contained: SmallVec<[(Atom, FnId); 8]> = SmallVec::new();
        collect_nested_functions(arena, &[stmt], &mut contained);
        c.compile_stmt(stmt)?;
        for (atom, func) in contained {
            if parent_annex.contains(&atom) {
                c.emit_hoisted_function(atom, func, span)?;
            }
        }
    }
    Ok(())
}

impl Program {
    /// Returns top-level var and function declaration names for global validation.
    pub(crate) fn eval_declared_names(&self) -> SmallVec<[Atom; 8]> {
        collect_function_vars(&self.arena, self.statements(), !self.strict)
            .iter()
            .map(|entry| entry.0)
            .collect()
    }

    /// Compiles direct eval source against caller bindings as an isolated scope.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_direct_eval(
        &mut self,
        heap: &mut crate::heap::Heap,
        atoms: &mut crate::atom::AtomTable,
        chunks: &mut crate::compiler::bytecode::ChunkArena,
        bindings: &[(Atom, u16, u8)],
        in_params: bool,
        caller_arrow: bool,
        caller_script: bool,
    ) -> Result<ChunkId, JsError> {
        let strict = self.strict;
        let sloppy = !strict;
        let body = self.body;
        wrap_eval_arena(&mut self.arena, body);
        let arena = &self.arena;
        let stmts = self.statements();
        let mut c = Compiler::new(arena, &arena.strings, heap, atoms, chunks, strict);
        c.push_func(None, false, false, Atom::INVALID);
        let parent_scope = c.push_scope_frame(0);
        c.ctx_mut().func_scope = parent_scope;
        let mut captured: SmallVec<[(u32, u16); 1]> = SmallVec::new();
        for &(atom, slot, code) in bindings {
            if code == 6 {
                captured.extend(bind_captured(&mut c, atom)?.map(|id| (id, slot)));
                continue;
            }
            let kind = eval_binding_kind(code);
            if let Ok(reg) = u8::try_from(slot) {
                c.bind_local(atom, kind, reg, 0, false, false)?;
            } else {
                c.bind_local_slot(atom, kind, 0, Some(slot), 0, false, false)?;
            }
        }
        c.push_func(Some(0), strict, true, Atom::INVALID);
        for (id, index) in captured {
            let ctx = c.ctx_mut();
            ctx.upvalue_cache.push((id, ctx.upvalues.len() as u16));
            ctx.upvalues.push(UpvalueDesc {
                is_local: false,
                index,
            });
        }
        c.ctx_mut().name = c.atom_eval;
        let mut flags = 0u16;
        if strict {
            flags |= ChunkFlags::STRICT;
        }
        c.ctx_mut().flags = flags;
        let scope = c.push_scope_frame(0);
        c.ctx_mut().func_scope = scope;
        let span = Span::default();
        let hoisted = collect_function_vars(arena, stmts, sloppy);
        let mut lexical_names: SmallVec<[Atom; 16]> = SmallVec::new();
        collect_lexical_names(arena, stmts, &mut lexical_names);
        let mut nested_list: SmallVec<[(Atom, FnId); 8]> = SmallVec::new();
        for &stmt_id in stmts {
            if !matches!(arena.stmt(stmt_id).kind, StmtKind::FunctionDecl { .. }) {
                collect_nested_functions(arena, &[stmt_id], &mut nested_list);
            }
        }
        let nested_funcs: SmallVec<[Atom; 8]> = nested_list.iter().map(|entry| entry.0).collect();
        let parent_annex: SmallVec<[Atom; 8]> = if sloppy {
            nested_funcs
                .iter()
                .copied()
                .filter(|atom| {
                    let rebound = hoisted.iter().any(|(name, _)| name == atom);
                    bindings
                        .iter()
                        .any(|entry| entry.0 == *atom && (entry.2 != 6 || rebound))
                })
                .collect()
        } else {
            SmallVec::new()
        };
        // Sloppy eval in a parameter initializer would place its vars outside the
        // parameter environment. Strict eval keeps its declarations in its own scope.
        if in_params && sloppy {
            for (atom, _) in collect_function_vars(arena, stmts, false) {
                let parameter = bindings.iter().any(|&(name, _, tag)| {
                    name == atom && eval_binding_kind(tag) == BindingKind::Param
                });
                if parameter || (!caller_arrow && atom == c.atom_arguments) {
                    return Err(JsError::new(
                        ErrorKind::SyntaxError,
                        "Identifier has already been declared",
                    ));
                }
            }
        }
        for &(atom, kind) in &hoisted {
            let parent = bindings.iter().find(|entry| entry.0 == atom).copied();
            if sloppy
                && let Some((_, _, parent_kind)) = parent
                && matches!(parent_kind, 1 | 5)
            {
                return Err(JsError::new(
                    ErrorKind::SyntaxError,
                    "Identifier has already been declared",
                ));
            }
            if lexical_names.contains(&atom)
                && (nested_funcs.contains(&atom) || kind == BindingKind::Function)
            {
                continue;
            }
            let hoisted = matches!(kind, BindingKind::Var | BindingKind::Function);
            if hoisted && ((sloppy && parent.is_some()) || (!strict && parent.is_none())) {
                if !strict && parent.is_none() {
                    hoist_unresolved(&mut c, atom, kind, caller_script, span)?;
                }
                continue;
            }
            if c.local_binding(atom).is_some() {
                continue;
            }
            let (reg, wide) = c.alloc_local_slot(span)?;
            c.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
        }
        let mut resets: SmallVec<[(u8, Option<u16>); 4]> = SmallVec::new();
        let mut lexicals = collect_block_lexicals(arena, stmts);
        analyze_lexicals(arena, stmts, &mut lexicals);
        for decl in lexicals {
            if decl.kind == BindingKind::Function || c.local_binding(decl.atom).is_some() {
                continue;
            }
            let (reg, wide) = c.alloc_local_slot(span)?;
            c.bind_local_slot(
                decl.atom,
                decl.kind,
                reg,
                wide,
                decl.init_pos,
                decl.needs_tdz,
                false,
            )?;
            if decl.needs_tdz {
                resets.push((reg, wide));
            }
        }
        for &(reg, wide) in resets.iter() {
            c.emit_reset_local(reg, wide, span)?;
        }
        for &stmt_id in stmts {
            if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt_id).kind
                && let Some(atom) = arena.functions[func.0 as usize].name
            {
                c.emit_hoisted_function(atom, *func, span)?;
            }
        }
        if let Some(&last) = stmts.last()
            && let StmtKind::Expr { expr } = arena.stmt(last).kind
        {
            let leading = &stmts[..stmts.len().saturating_sub(1)];
            compile_eval_statements(&mut c, arena, leading, &parent_annex, span)?;
            let mark = c.temp_mark();
            let dst = c.alloc_temp(arena.stmt(last).span)?;
            c.compile_expr_to(expr, dst)?;
            c.emit_abx(Opcode::Return, dst, 0, arena.stmt(last).span);
            c.free_temps(mark);
            return c.finalize_current();
        }
        compile_eval_statements(&mut c, arena, stmts, &parent_annex, span)?;
        let mark = c.temp_mark();
        let dst = c.alloc_temp(span)?;
        c.emit_undefined(dst, span);
        c.emit_abx(Opcode::Return, dst, 0, span);
        c.free_temps(mark);
        c.finalize_current()
    }
}
