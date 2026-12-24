// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-pass lexer to bytecode compiler for straightforward scripts.
//! Emits registers directly without an AST; bails cleanly to the AST compiler.

pub(super) mod assign;
mod completion;
pub(super) mod emit;
pub(super) mod expr;
pub(super) mod func;
pub(super) mod lexer;
pub(super) mod literals;
mod operand_scan;
pub(super) mod ops;
pub(super) mod primary;
mod reject;
mod root;
pub(super) mod stmt;
mod switch;
mod var_scope;
#[cfg(test)]
mod tests;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::atom::{Atom, AtomTable};
use crate::compiler::buffers::BufferPool;
use crate::compiler::bytecode::*;
use crate::compiler::emit::FuncCtx;
use crate::compiler::scope::{AtomSet, Binding, BindingKind, Resolved, ScopeFrame, UpvalueCache};
use crate::error::{JsError, Span};
use crate::heap::Heap;
use crate::value::ChunkId;

use lexer::{IdentCache, Kw, Lexer, P, Tk, Token};

/// Internal bailout marker; any failure re-runs the full AST pipeline.
pub(super) type R<T> = Result<T, ()>;

/// Maximum recursive expression depth before the single-pass compiler bails.
const MAX_SINGLE_PASS_DEPTH: u16 = 128;

/// Compiles a sloppy script with the single-pass fast path, or returns `None`.
pub fn try_compile_script_single_pass(
    source: &str,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
) -> Option<Result<ChunkId, JsError>> {
    try_compile_script_single_pass_with_placeholders(source, heap, atoms, chunks, false)
}

/// Compiles a sloppy script whose parser input may carry lone-surrogate placeholders.
pub fn try_compile_script_single_pass_with_placeholders(
    source: &str,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
    decode_surrogates: bool,
) -> Option<Result<ChunkId, JsError>> {
    if source.len() >= 4096 && reject::fast_reject(source) {
        return None;
    }
    let mut compiler = SinglePass::new(source, heap, atoms, chunks, decode_surrogates).ok()?;
    match compiler.compile_script() {
        Ok(id) => Some(Ok(id)),
        Err(()) => None,
    }
}

/// Lexer, frame stack, scope resolution, and unresolved-name tracking.
pub(super) struct SinglePass<'a> {
    pub heap: &'a mut Heap,
    pub atoms: &'a mut AtomTable,
    pub chunks: &'a mut ChunkArena,
    pub built: Vec<ChunkBody>,
    pub lex: Lexer<'a>,
    pub cur: Token,
    peeked: Option<Token>,
    ident_cache: IdentCache,
    scratch_jump: Vec<bool>,
    buffers: BufferPool,
    pub funcs: Vec<FuncCtx>,
    pub cur_func: usize,
    pub next_binding_id: u32,
    pub atom_this: Atom,
    pub atom_eval: Atom,
    pub atom_arguments: Atom,
    unresolved: Vec<Vec<AtomSet>>,
    pub strict: bool,
    cond_target: Option<usize>,
    cond_top: bool,
    cond_jumped: bool,
    ternary_labels: Option<(usize, usize)>,
    pending_dst: Option<u8>,
    /// Live local that receives the next assignment expression's value.
    store_dst: Option<u8>,
    /// Name for the next assignment expression, which takes it before it parses any nested
    /// one, so a function deeper inside the value cannot receive the binding's name.
    infer_name: Option<Atom>,
    fresh_dst: Option<u8>,
    dst_stack: Vec<Option<u8>>,
    fresh_stack: Vec<Option<u8>>,
    const_values: FxHashMap<u32, ops::CV>,
    block_vars: Vec<var_scope::BlockVar>,
    completion: completion::Completion,
    hoisted: root::Hoisted,
    depth: u16,
    last_closure: Option<(u32, u32)>,
    last_closure_chunk: Option<ChunkId>,
    pub(super) last_end: u32,
    pub decode_surrogates: bool,
}

impl<'a> SinglePass<'a> {
    fn new(
        source: &'a str,
        heap: &'a mut Heap,
        atoms: &'a mut AtomTable,
        chunks: &'a mut ChunkArena,
        decode_surrogates: bool,
    ) -> R<Self> {
        let atom_this = atoms.intern("this");
        let atom_eval = atoms.intern("eval");
        let atom_arguments = atoms.intern("arguments");
        let mut ident_cache = IdentCache::new();
        let mut lex = Lexer::new(source);
        let cur = lex.lex(atoms, &mut ident_cache)?;
        let built_cap = (source.len() / 96).clamp(8, 4096);
        Ok(Self {
            heap,
            atoms,
            chunks,
            built: Vec::with_capacity(built_cap),
            lex,
            cur,
            peeked: None,
            ident_cache,
            scratch_jump: Vec::new(),
            buffers: BufferPool::default(),
            funcs: Vec::new(),
            cur_func: 0,
            next_binding_id: 1,
            atom_this,
            atom_eval,
            atom_arguments,
            unresolved: Vec::new(),
            strict: false,
            cond_target: None,
            cond_top: false,
            cond_jumped: false,
            ternary_labels: None,
            pending_dst: None,
            store_dst: None,
            infer_name: None,
            fresh_dst: None,
            dst_stack: Vec::new(),
            fresh_stack: Vec::new(),
            const_values: FxHashMap::default(),
            block_vars: Vec::new(),
            completion: completion::Completion::default(),
            hoisted: root::Hoisted::default(),
            depth: 0,
            last_closure: None,
            last_closure_chunk: None,
            last_end: 0,
            decode_surrogates,
        })
    }

    fn compile_script(&mut self) -> R<ChunkId> {
        let root = self.compile_root_script()?;
        for body in self.built.drain(..) {
            self.chunks.push(body);
        }
        self.heap.external.set_code_bytes(self.chunks.page_bytes());
        Ok(root)
    }

    pub(super) fn enter_depth(&mut self) -> R<()> {
        if self.depth >= MAX_SINGLE_PASS_DEPTH {
            return Err(());
        }
        self.depth += 1;
        Ok(())
    }

    pub(super) fn leave_depth(&mut self) {
        self.depth -= 1;
    }

    pub(super) fn checkpoint(&self) -> (Lexer<'a>, Token, Option<Token>) {
        (self.lex.clone(), self.cur, self.peeked)
    }

    pub(super) fn restore(&mut self, cp: (Lexer<'a>, Token, Option<Token>)) {
        self.lex = cp.0;
        self.cur = cp.1;
        self.peeked = cp.2;
    }

    pub(super) fn bump(&mut self) -> R<Token> {
        let next = match self.peeked.take() {
            Some(tok) => tok,
            None => {
                let cache = &mut self.ident_cache;
                self.lex.lex(self.atoms, cache)?
            }
        };
        let prev = self.cur;
        self.last_end = prev.end;
        self.cur = next;
        Ok(prev)
    }

    pub(super) fn peek(&mut self) -> R<Token> {
        if self.peeked.is_none() {
            let cache = &mut self.ident_cache;
            self.peeked = Some(self.lex.lex(self.atoms, cache)?);
        }
        self.peeked.ok_or(())
    }

    pub(super) fn relex_regex(&mut self) -> R<()> {
        if self.peeked.is_some() {
            return Err(());
        }
        let start = self.cur.start as usize;
        self.cur = self.lex.relex_regex(start)?;
        Ok(())
    }

    pub(super) fn at_eof(&self) -> bool {
        matches!(self.cur.kind, Tk::Eof)
    }

    pub(super) fn at_p(&self, p: P) -> bool {
        matches!(self.cur.kind, Tk::Punct(q) if q == p)
    }

    pub(super) fn at_kw(&self, kw: Kw) -> bool {
        matches!(self.cur.kind, Tk::Keyword(k) if k == kw)
    }

    pub(super) fn at_ident(&self) -> bool {
        matches!(self.cur.kind, Tk::Ident(_))
    }

    pub(super) fn ident_atom(&self) -> Option<Atom> {
        match self.cur.kind {
            Tk::Ident(atom) => Some(atom),
            _ => None,
        }
    }

    pub(super) fn eat_p(&mut self, p: P) -> R<bool> {
        if self.at_p(p) {
            self.bump()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(super) fn expect_p(&mut self, p: P) -> R<Span> {
        let span = self.cur_span();
        if !self.at_p(p) {
            return Err(());
        }
        self.bump()?;
        Ok(span)
    }

    pub(super) fn expect_kw(&mut self, kw: Kw) -> R<Span> {
        let span = self.cur_span();
        if !self.at_kw(kw) {
            return Err(());
        }
        self.bump()?;
        Ok(span)
    }

    pub(super) fn expect_ident(&mut self) -> R<(Atom, Span)> {
        let Some(atom) = self.ident_atom() else {
            return Err(());
        };
        let span = self.cur_span();
        self.bump()?;
        Ok((atom, span))
    }

    pub(super) fn cur_span(&self) -> Span {
        Span::new(self.cur.start, self.cur.end)
    }

    fn new_frame(parent: Option<usize>, strict: bool, name: Atom) -> FuncCtx {
        FuncCtx {
            parent,
            strict,
            code: Vec::new(),
            spans: Vec::new(),
            consts: Vec::new(),
            const_map: FxHashMap::default(),
            chunk_atoms: Vec::new(),
            atom_map: FxHashMap::default(),
            name_consts: FxHashMap::default(),
            ic_atoms: Vec::new(),
            literal_ics: [0; 4],
            upvalues: Vec::new(),
            upvalue_cache: UpvalueCache::default(),
            dynamic_scopes: SmallVec::new(),
            handlers_pending: Vec::new(),
            yield_cleanups: Vec::new(),
            child_chunks: Vec::new(),
            labels: SmallVec::new(),
            last_op: None,
            last_label: None,
            fixups: SmallVec::new(),
            locals_next: 1,
            wide_locals_next: WIDE_SLOT_BASE,
            temp_live: 0,
            max_regs: 1,
            scopes: SmallVec::new(),
            func_scope: 0,
            locals: Default::default(),
            name,
            flags: 0,
            param_count: 0,
            kept_arguments: 0,
            arguments_length_reg: None,
            virtual_rest: None,
            eval: Default::default(),
            body: crate::parser::ast::Range::EMPTY,
            source_span: Span::default(),
            text_span: Span::default(),
            body_label: None,
            expected_slots: 0,
            ctor_samples: 0,
            break_stack: SmallVec::new(),
            break_depths: SmallVec::new(),
            capture_events: 0,
            const_regs: FxHashMap::default(),
            const_scan_done: false,
            class_init: false,
            super_call: false,
            checks_uninitialized_this: false,
            this_initialized: false,
            prove_this_initialized: false,
            steps_before_jump: false,
        }
    }

    pub(super) fn push_func(&mut self, parent: Option<usize>, strict: bool, name: Atom) {
        let index = self.funcs.len();
        let mut frame = Self::new_frame(parent, strict, name);
        self.buffers.lend(&mut frame);
        self.funcs.push(frame);
        self.unresolved.push(Vec::new());
        self.dst_stack.push(self.pending_dst.take());
        self.fresh_stack.push(self.fresh_dst.take());
        self.cur_func = index;
    }

    pub(super) fn enter_scope(&mut self, start_reg: u8) -> usize {
        let f = &mut self.funcs[self.cur_func];
        let frame = ScopeFrame::new(start_reg, f.wide_locals_next);
        f.scopes.push(frame);
        let idx = f.scopes.len() - 1;
        if let Some(list) = self.unresolved.last_mut() {
            list.push(AtomSet::default());
        }
        idx
    }

    pub(super) fn exit_scope(&mut self) {
        self.close_block_vars();
        self.funcs[self.cur_func].scopes.pop();
        if let Some(list) = self.unresolved.last_mut() {
            list.pop();
        }
    }

    fn alloc_binding_id(&mut self) -> u32 {
        let id = self.next_binding_id;
        self.next_binding_id = self.next_binding_id.wrapping_add(1).max(1);
        id
    }

    /// Records `atom` in every scope searched before the one at `found` that declares it. A
    /// declaration that follows in one of them would have been the right one.
    fn note_passed_scopes(&mut self, atom: Atom, found: Option<(usize, usize)>) {
        let mut func = Some(self.cur_func);
        while let Some(idx) = func {
            let owner = found.filter(|&(owner, _)| owner == idx);
            let first = owner.map_or(0, |(_, scope)| scope + 1);
            if let Some(scopes) = self.unresolved.get_mut(idx) {
                for list in scopes.iter_mut().skip(first) {
                    list.insert(atom);
                }
            }
            if owner.is_some() {
                return;
            }
            func = self.funcs.get(idx).and_then(|f| f.parent);
        }
    }

    /// Records a `var` name in every open block of its function so a later lexical
    /// declaration there rejects it. The function scope holds the binding itself.
    pub(super) fn note_var_scope(&mut self, atom: Atom) {
        let first_block = self.ctx().func_scope + 1;
        if let Some(scopes) = self.unresolved.get_mut(self.cur_func) {
            for list in scopes.iter_mut().skip(first_block) {
                list.insert(atom);
            }
        }
    }

    pub(super) fn check_decl_conflict(
        &self,
        func_idx: usize,
        scope_idx: usize,
        atom: Atom,
    ) -> R<()> {
        let list = self
            .unresolved
            .get(func_idx)
            .and_then(|scopes| scopes.get(scope_idx))
            .ok_or(())?;
        if list.contains(atom) {
            return Err(());
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn bind_new_binding(
        &mut self,
        func_idx: usize,
        scope_idx: usize,
        atom: Atom,
        kind: BindingKind,
        reg: u8,
        init_pos: u32,
        needs_tdz: bool,
        global: bool,
    ) -> R<u32> {
        self.check_decl_conflict(func_idx, scope_idx, atom)?;
        let id = self.alloc_binding_id();
        let binding = Binding {
            atom,
            reg,
            wide_slot: None,
            id,
            owner: func_idx,
            kind,
            global,
            init_pos,
            needs_tdz,
            captured: false,
        };
        let frame = self
            .funcs
            .get_mut(func_idx)
            .and_then(|f| f.scopes.get_mut(scope_idx))
            .ok_or(())?;
        frame.push_binding(binding);
        Ok(id)
    }

    pub(super) fn set_binding_init_pos(&mut self, atom: Atom, init_pos: u32) {
        let func_idx = self.cur_func;
        if let Some(frame) = self.funcs[func_idx].scopes.last_mut()
            && let Some(binding) = frame.bindings.iter_mut().rev().find(|b| b.atom == atom)
        {
            binding.init_pos = init_pos;
        }
    }

    fn find_in_func(&self, func_idx: usize, atom: Atom) -> Option<Binding> {
        self.find_with_scope(func_idx, atom)
            .map(|(_, binding)| binding)
    }

    fn find_with_scope(&self, func_idx: usize, atom: Atom) -> Option<(usize, Binding)> {
        let scopes = &self.funcs.get(func_idx)?.scopes;
        let found = |(scope, frame): (usize, &ScopeFrame)| Some((scope, frame.find(atom)?));
        scopes.iter().enumerate().rev().find_map(found)
    }

    pub(super) fn local_binding(&self, atom: Atom) -> Option<Binding> {
        self.find_in_func(self.cur_func, atom)
    }

    pub(super) fn is_script_top(&self) -> bool {
        let ctx = self.ctx();
        ctx.parent.is_none() && ctx.scopes.len() == 1
    }

    fn mark_captured(&mut self, owner: usize, id: u32) {
        if let Some(ctx) = self.funcs.get_mut(owner) {
            for frame in ctx.scopes.iter_mut().rev() {
                if frame.mark_captured(id) {
                    return;
                }
            }
        }
    }

    fn ensure_upvalue(
        &mut self,
        func_idx: usize,
        owner: usize,
        binding_id: u32,
        reg: u8,
    ) -> R<u16> {
        if let Some(ctx) = self.funcs.get(func_idx)
            && let Some(idx) = ctx.upvalue_cache.get(binding_id)
        {
            return Ok(idx);
        }
        let parent = self
            .funcs
            .get(func_idx)
            .and_then(|ctx| ctx.parent)
            .ok_or(())?;
        let desc = if parent == owner {
            self.mark_captured(owner, binding_id);
            UpvalueDesc {
                is_local: true,
                index: u16::from(reg),
            }
        } else {
            let parent_slot = self.ensure_upvalue(parent, owner, binding_id, reg)?;
            UpvalueDesc {
                is_local: false,
                index: parent_slot,
            }
        };
        let ctx = self.funcs.get_mut(func_idx).ok_or(())?;
        if ctx.upvalues.len() >= u16::MAX as usize {
            return Err(());
        }
        let idx = ctx.upvalues.len() as u16;
        ctx.upvalues.push(desc);
        ctx.upvalue_cache.insert(binding_id, idx);
        Ok(idx)
    }

    /// Resolves an identifier; bails on TDZ and late-declaration hazards.
    pub(super) fn resolve_name(&mut self, atom: Atom, at: u32) -> R<Resolved> {
        Ok(self.resolve_name_parts(atom, at)?.0)
    }

    pub(super) fn resolve_name_parts(&mut self, atom: Atom, at: u32) -> R<(Resolved, bool, u32)> {
        if let Some((scope, binding)) = self.find_with_scope(self.cur_func, atom) {
            self.note_passed_scopes(atom, Some((self.cur_func, scope)));
            if binding.global {
                return Ok((Resolved::Global, false, 0));
            }
            if at < binding.init_pos {
                return Err(());
            }
            return Ok((
                Resolved::Local {
                    reg: binding.reg,
                    kind: binding.kind,
                    init_pos: binding.init_pos,
                    needs_tdz: false,
                },
                binding.captured,
                binding.id,
            ));
        }
        let mut parent = self.funcs.get(self.cur_func).and_then(|ctx| ctx.parent);
        while let Some(owner) = parent {
            if let Some((scope, binding)) = self.find_with_scope(owner, atom) {
                self.note_passed_scopes(atom, Some((owner, scope)));
                if binding.global {
                    return Ok((Resolved::Global, false, 0));
                }
                if at < binding.init_pos || self.is_block_var(owner, atom) {
                    return Err(());
                }
                let index =
                    self.ensure_upvalue(self.cur_func, binding.owner, binding.id, binding.reg)?;
                return Ok((
                    Resolved::Upval {
                        index,
                        kind: binding.kind,
                        init_pos: binding.init_pos,
                        needs_tdz: false,
                    },
                    false,
                    binding.id,
                ));
            }
            parent = self.funcs.get(owner).and_then(|ctx| ctx.parent);
        }
        self.note_passed_scopes(atom, None);
        Ok((Resolved::Global, false, 0))
    }

    pub(super) fn start_function(
        &mut self,
        parent: usize,
        strict: bool,
        arrow: bool,
        name: Atom,
        flags: u16,
        span: Span,
    ) -> R<()> {
        self.push_func(Some(parent), strict, name);
        let mut flags = flags;
        if strict {
            flags |= ChunkFlags::STRICT;
        }
        if arrow {
            flags |= ChunkFlags::ARROW;
        }
        self.ctx_mut().flags = flags;
        self.ctx_mut().source_span = span;
        let scope_idx = self.enter_scope(0);
        self.ctx_mut().func_scope = scope_idx;
        if !arrow {
            let atom_this = self.atom_this;
            self.bind_new_binding(
                self.cur_func,
                scope_idx,
                atom_this,
                BindingKind::Param,
                0,
                0,
                false,
                false,
            )?;
        }
        Ok(())
    }

    pub(super) fn add_param(&mut self, atom: Atom) -> R<u8> {
        if self.local_binding(atom).is_some() || atom == self.atom_arguments {
            return Err(());
        }
        let reg = self.alloc_hidden_local()?;
        let scope_idx = self.ctx().func_scope;
        let func_idx = self.cur_func;
        self.bind_new_binding(
            func_idx,
            scope_idx,
            atom,
            BindingKind::Param,
            reg,
            0,
            false,
            false,
        )?;
        self.ctx_mut().param_count += 1;
        if self.ctx().param_count > 254 {
            return Err(());
        }
        Ok(reg)
    }

    pub(super) fn finish_function(&mut self, parent: usize) -> R<ChunkId> {
        let id = self.finalize_frame()?;
        if self.cur_func != parent {
            return Err(());
        }
        Ok(id)
    }

    pub(super) fn finish_block_function(&mut self, parent: usize, terminated: bool) -> R<ChunkId> {
        if !terminated {
            self.emit_abx(Opcode::Return, 0, RETURN_UNDEFINED, Span::default());
        }
        self.finish_function(parent)
    }

    pub(super) fn finalize_frame(&mut self) -> R<ChunkId> {
        let mut f = self.funcs.pop().ok_or(())?;
        self.unresolved.pop();
        self.cur_func = f.parent.unwrap_or(0);
        self.pending_dst = self.dst_stack.pop().unwrap_or(None);
        self.fresh_dst = self.fresh_stack.pop().unwrap_or(None);
        crate::compiler::resolve_jumps(&mut f).map_err(|_| ())?;
        let max_regs = f.max_regs.max(1);
        if f.source_span.end != u32::MAX {
            let end = self.cur_span().end;
            if end > f.source_span.end {
                f.source_span.end = end;
            }
        }
        let finished = self.buffers.finish(&mut f);
        let cold = ChunkBody::pack_cold(
            f.chunk_atoms,
            Box::default(),
            f.child_chunks,
            finished.span_index,
            0,
        );
        let mut body = ChunkBody {
            name: f.name,
            inferred_name: Atom::INVALID,
            flags: ChunkFlags(f.flags),
            param_count: f.param_count,
            length: f.param_count,
            max_regs,
            code: finished.code,
            consts: f.consts,
            ics: Box::default(),
            ic_atoms: finished.ic_atoms,
            pics: Vec::new(),
            upvalues: f.upvalues,
            spans: finished.spans,
            source_span: f.source_span,
            text_span: f.text_span,
            cold,
            expected_slots: f.expected_slots,
            ctor_samples: f.ctor_samples,
        };
        super::verify::fuse_superinstructions(&mut body, &mut self.scratch_jump);
        super::verify::verify_chunk_inner(&body).map_err(|_| ())?;
        let id = self.chunks.upcoming(self.built.len());
        self.built.push(body);
        Ok(id)
    }

    pub(super) fn emit_cv(&mut self, dst: u8, cv: &ops::CV, span: Span) -> R<()> {
        match cv {
            ops::CV::Num(n) => self.emit_number(dst, *n, span),
            ops::CV::Bool(b) => {
                self.emit_bool(*b, dst, span);
                Ok(())
            }
            ops::CV::Null => {
                self.emit_load_prim(PrimKind::Null, dst, span);
                Ok(())
            }
            ops::CV::Undef => {
                self.emit_undefined(dst, span);
                Ok(())
            }
            ops::CV::Str(units) => self.emit_string_units(dst, units, span),
        }
    }
}
