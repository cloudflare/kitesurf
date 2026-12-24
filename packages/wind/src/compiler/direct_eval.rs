// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval compilation from the caller's recorded bindings.

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkFlags, ExtOp, Opcode};
use crate::compiler::dynamic_scope::DynamicScope;
use crate::compiler::emit::Compiler;
use crate::compiler::lazy_store::EvalLazy;
use crate::compiler::scope::{
    Binding, BindingKind, analyze_lexicals, collect_block_lexicals, collect_function_vars,
};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::ChunkId;
use crate::vm::eval_scope::{EvalBinding, EvalKind, EvalScope};
use smallvec::SmallVec;

#[optimize(size)]
fn binding_kind_from_eval(kind: EvalKind) -> BindingKind {
    match kind {
        EvalKind::Var => BindingKind::Var,
        EvalKind::Let => BindingKind::Let,
        EvalKind::Const => BindingKind::Const,
        EvalKind::FunctionName => BindingKind::FunctionName,
        EvalKind::Class => BindingKind::Class,
        EvalKind::Function => BindingKind::Function,
        EvalKind::Param => BindingKind::Param,
        EvalKind::Catch => BindingKind::Catch,
        EvalKind::Arguments => BindingKind::Arguments,
    }
}

#[inline(never)]
#[optimize(size)]
fn push_eval_binding(
    c: &mut Compiler<'_>,
    binding: &EvalBinding,
    kind: BindingKind,
) -> Result<(), JsError> {
    let id = c.alloc_binding_id();
    let (reg, wide_slot) = match u8::try_from(binding.slot) {
        Ok(reg) if !binding.upvalue => (reg, None),
        _ => (0, (!binding.upvalue).then_some(binding.slot)),
    };
    let entry = Binding {
        atom: binding.atom,
        reg,
        wide_slot,
        id,
        owner: if binding.upvalue { usize::MAX } else { 0 },
        kind,
        global: false,
        init_pos: if binding.tdz { u32::MAX } else { 0 },
        needs_tdz: binding.tdz,
        captured: false,
    };
    let Some(frame) = c.funcs[0].scopes.last_mut() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "missing eval scope frame",
        ));
    };
    frame.push_binding(entry);
    if binding.upvalue {
        c.funcs[0].upvalue_cache.entry_or_insert(id, binding.slot);
    }
    Ok(())
}

impl Compiler<'_> {
    #[inline(never)]
    #[optimize(size)]
    fn with_temp(
        &mut self,
        span: Span,
        run: impl FnOnce(&mut Self, u8) -> Result<(), JsError>,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let result = run(self, tmp);
        self.free_temps(mark);
        result
    }

    #[optimize(size)]
    fn emit_set_global(&mut self, atom: Atom, value_reg: u8, span: Span) -> Result<(), JsError> {
        let idx = self.chunk_atom_idx(atom)?;
        self.emit_ext(
            ExtOp::SetGlobalIc,
            u16::from(value_reg),
            u32::from(idx),
            span,
        );
        Ok(())
    }

    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn store_eval_var(
        &mut self,
        atom: Atom,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        // A function goes to the variable of its name, even where a `catch` parameter hides it.
        if let Some((func, binding)) = self
            .find_own_binding(atom)
            .filter(|(_, binding)| binding.kind != BindingKind::Catch)
        {
            if func == self.cur {
                if binding.global {
                    self.emit_set_global(atom, value_reg, span)?;
                } else if let Some(slot) = binding.wide_slot {
                    self.emit_set_wide_local(value_reg, slot, span);
                } else {
                    self.emit_mov(binding.reg, value_reg, span);
                }
                return Ok(());
            }
            let slot = binding.wide_slot.unwrap_or(u16::from(binding.reg));
            let index = self.ensure_upvalue(self.cur, binding.owner, binding.id, slot)?;
            self.emit_abx(Opcode::SetUpval, value_reg, index, span);
            return Ok(());
        }
        if self.ctx().eval.eval_script == Some(true) {
            self.emit_set_global(atom, value_reg, span)?;
            return Ok(());
        }
        self.with_temp(span, |c, object| {
            c.emit_variable_scope(atom, object, true, span)?;
            c.emit_scope_set(value_reg, object, atom, span)
        })
    }
}

impl Program {
    /// Returns top-level var and function declaration names for global validation.
    #[optimize(size)]
    pub(crate) fn eval_declared_names(&self) -> SmallVec<[Atom; 8]> {
        collect_function_vars(&self.arena, self.statements(), !self.strict)
            .iter()
            .map(|entry| entry.0)
            .collect()
    }

    /// Compiles eval source against caller bindings as an isolated scope.
    #[optimize(size)]
    pub(crate) fn compile_direct_eval(
        &mut self,
        heap: &mut crate::heap::Heap,
        atoms: &mut crate::atom::AtomTable,
        chunks: &mut crate::compiler::bytecode::ChunkArena,
        scope: &EvalScope,
        class_init: bool,
        mut lazy: Option<&mut EvalLazy<'_>>,
    ) -> Result<ChunkId, JsError> {
        let _nesting = crate::nesting::start();
        if let Some(lazy) = lazy.as_deref_mut() {
            lazy.store.begin();
        }
        let result = crate::compiler::spill::compile_or_spill(
            heap,
            atoms,
            chunks,
            |heap, atoms, chunks, spill| {
                self.compile_eval_pass(
                    heap,
                    atoms,
                    chunks,
                    spill,
                    scope,
                    class_init,
                    lazy.as_deref_mut(),
                )
            },
        );
        if result.is_err()
            && let Some(lazy) = lazy
        {
            lazy.store.undo_pending();
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    #[optimize(size)]
    fn compile_eval_pass(
        &self,
        heap: &mut crate::heap::Heap,
        atoms: &mut crate::atom::AtomTable,
        chunks: &mut crate::compiler::bytecode::ChunkArena,
        spill: bool,
        scope: &EvalScope,
        class_init: bool,
        mut lazy: Option<&mut EvalLazy<'_>>,
    ) -> Result<ChunkId, JsError> {
        if let Some(lazy) = lazy.as_deref_mut() {
            lazy.store.undo_pending();
        }
        let mut compiler =
            Compiler::new(&self.arena, &self.arena.strings, heap, atoms, chunks, spill);
        if let Some(lazy) = lazy.as_deref_mut() {
            attach_eval_lazy(&mut compiler, lazy);
        }
        let result = self.compile_eval_body(&mut compiler, scope, class_init);
        if let Some(lazy) = lazy {
            *lazy.store = compiler.lazy_store.take().unwrap_or_default();
        }
        result
    }

    #[inline(never)]
    #[optimize(size)]
    fn compile_eval_body(
        &self,
        c: &mut Compiler<'_>,
        scope: &EvalScope,
        class_init: bool,
    ) -> Result<ChunkId, JsError> {
        let strict = self.strict;
        let stmts = self.statements();
        push_eval_privates(c, scope);
        c.push_func(None, false, false, Atom::INVALID);
        c.ctx_mut().class_init = class_init;
        c.ctx_mut().super_call = scope.super_call;
        push_eval_scopes(c, scope)?;
        push_eval_chunk(c, scope, strict);
        let span = Span::default();
        // Only an indirect eval has no caller whose `this` it sees. It is called with its own.
        if !scope
            .bindings
            .iter()
            .any(|binding| binding.atom == c.atom_this)
        {
            c.bind_local(c.atom_this, BindingKind::Param, 0, 0, false, false)?;
        }
        hoist_eval_vars(c, scope, stmts, strict, span)?;
        declare_eval_lexicals(c, stmts, span)?;
        hoist_eval_functions(c, stmts, span)?;
        c.compile_completion_body(stmts)?;
        c.finalize_current()
    }
}

#[inline(never)]
#[optimize(size)]
fn attach_eval_lazy(compiler: &mut Compiler<'_>, lazy: &mut EvalLazy<'_>) {
    compiler.lazy_script = lazy.script;
    compiler.lazy_origin = 0;
    compiler.lazy_policy = lazy.policy;
    compiler.proposals = lazy.proposals;
    compiler.lazy_store = Some(std::mem::take(lazy.store));
}

#[inline(never)]
#[optimize(size)]
fn push_eval_privates(c: &mut Compiler<'_>, scope: &EvalScope) {
    let mut privates: Vec<(Atom, Atom)> = Vec::new();
    for binding in &scope.bindings {
        let Some(raw) = c.atoms.resolve(binding.atom) else {
            continue;
        };
        if let Some(raw) = raw.strip_prefix("\0#") {
            let raw = raw.to_owned();
            privates.push((c.atoms.intern(&raw), binding.atom));
        }
    }
    if !privates.is_empty() {
        c.private_scopes.push(privates);
    }
}

#[inline(never)]
#[optimize(size)]
fn push_eval_scopes(c: &mut Compiler<'_>, scope: &EvalScope) -> Result<(), JsError> {
    let bindings = &scope.bindings;
    let mut frame_depths: Vec<u8> = Vec::new();
    let mut end = bindings.len();
    while end > 0 {
        let (depth, own) = (bindings[end - 1].depth, bindings[end - 1].own);
        let mut start = end - 1;
        while start > 0 && bindings[start - 1].depth == depth && bindings[start - 1].own == own {
            start -= 1;
        }
        c.push_scope_frame(0);
        let frame_idx = c.funcs[0].scopes.len() - 1;
        c.funcs[0].scopes[frame_idx].own_vars = own;
        for binding in &bindings[start..end] {
            push_eval_binding(c, binding, binding_kind_from_eval(binding.kind))?;
        }
        frame_depths.push(depth);
        end = start;
    }
    if !bindings.is_empty() {
        c.ctx_mut().func_scope = 0;
    }
    for d in 1..=scope.total {
        let frame = frame_depths.iter().filter(|&&dep| dep >= d).count();
        c.funcs[0]
            .dynamic_scopes
            .push(DynamicScope { reg: 0, frame });
    }
    Ok(())
}

#[inline(never)]
#[optimize(size)]
fn push_eval_chunk(c: &mut Compiler<'_>, scope: &EvalScope, strict: bool) {
    c.push_func(Some(0), strict, true, Atom::INVALID);
    c.ctx_mut().name = c.atom_eval;
    c.ctx_mut().eval.eval_script = Some(scope.script);
    c.ctx_mut().flags = if strict { ChunkFlags::STRICT } else { 0 };
    let eval_frame = c.push_scope_frame(0);
    c.ctx_mut().func_scope = eval_frame;
}

#[inline(never)]
#[optimize(size)]
fn hoist_eval_vars(
    c: &mut Compiler<'_>,
    scope: &EvalScope,
    stmts: &[StmtId],
    strict: bool,
    span: Span,
) -> Result<(), JsError> {
    let bindings = &scope.bindings;
    let all = collect_function_vars(c.arena, stmts, !strict);
    let real = collect_function_vars(c.arena, stmts, false);
    if strict {
        for &(atom, kind) in &all {
            if c.local_binding(atom).is_some() {
                continue;
            }
            c.declare_undefined_var(atom, kind, span)?;
        }
        return Ok(());
    }
    let mut processed: Vec<Atom> = Vec::new();
    for &(atom, kind) in &all {
        if processed.contains(&atom) {
            continue;
        }
        processed.push(atom);
        let own = bindings.iter().find(|b| b.atom == atom && b.own);
        let conflict = own.is_some_and(|own| !own.var_like || scope.in_params);
        let in_real = real.iter().any(|&(name, _)| name == atom);
        if conflict {
            if in_real {
                let name = c.atoms.resolve(atom).unwrap_or_default();
                return Err(JsError::new(
                    ErrorKind::SyntaxError,
                    format!("Identifier '{name}' has already been declared"),
                ));
            }
            continue;
        }
        c.ctx_mut().eval.eval_vars.push(atom);
        if own.is_some_and(|own| !own.hides_no_var) {
            continue;
        }
        if scope.script {
            if kind == BindingKind::Var {
                let idx = c.chunk_atom_idx(atom)?;
                c.emit_ext(ExtOp::DeclareGlobalVar, 0, u32::from(idx), span);
            }
            if own.is_none() && c.local_binding(atom).is_none() {
                c.bind_local(atom, kind, 0, 0, false, true)?;
            }
        } else {
            c.with_temp(span, |c, tmp| c.emit_variable_scope(atom, tmp, true, span))?;
        }
    }
    Ok(())
}

#[inline(never)]
#[optimize(size)]
fn declare_eval_lexicals(
    c: &mut Compiler<'_>,
    stmts: &[StmtId],
    span: Span,
) -> Result<(), JsError> {
    let mut resets: SmallVec<[(u8, Option<u16>); 4]> = SmallVec::new();
    let mut lexicals = collect_block_lexicals(c.arena, stmts);
    let eval_atom = c.atom_eval;
    analyze_lexicals(c.arena, stmts, &mut lexicals, eval_atom);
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
    Ok(())
}

#[inline(never)]
#[optimize(size)]
fn hoist_eval_functions(c: &mut Compiler<'_>, stmts: &[StmtId], span: Span) -> Result<(), JsError> {
    let arena = c.arena;
    for &stmt_id in stmts {
        if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt_id).kind
            && let Some(atom) = arena.functions[func.0 as usize].name
        {
            compile_eval_function(c, *func, atom, span)?;
        }
    }
    Ok(())
}

#[inline(never)]
#[optimize(size)]
fn compile_eval_function(
    c: &mut Compiler<'_>,
    func: FnId,
    atom: Atom,
    span: Span,
) -> Result<(), JsError> {
    c.with_temp(span, |c, tmp| {
        c.compile_closure_into(func, tmp, span)?;
        c.store_eval_var(atom, tmp, span)
    })
}
