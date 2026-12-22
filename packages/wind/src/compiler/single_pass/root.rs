// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Script roots. Declarations take effect before any code runs, so they are collected while
//! the script compiles and moved to its front once all of them are known.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::FuncCtx;
use crate::compiler::scope::BindingKind;
use crate::error::Span;
use crate::value::ChunkId;

use super::lexer::Tk;
use super::{R, SinglePass};

/// Global declarations by chunk atom index. Each list is in source order, which decides the
/// order of the global object's properties.
#[derive(Default)]
pub(super) struct Hoisted {
    vars: Vec<(u16, Span)>,
    lexicals: Vec<(u16, bool, Span)>,
    functions: Vec<(ChunkId, u16, Span)>,
}

impl SinglePass<'_> {
    pub(super) fn compile_root_script(&mut self) -> R<ChunkId> {
        let name = self.atoms.intern("script");
        self.push_func(None, false, name);
        self.ctx_mut().source_span = Span::new(0, u32::MAX);
        let scope_idx = self.enter_scope(0);
        self.ctx_mut().func_scope = scope_idx;
        let atom_this = self.atom_this;
        let cur = self.cur_func;
        self.bind_new_binding(
            cur,
            scope_idx,
            atom_this,
            BindingKind::Param,
            0,
            0,
            false,
            false,
        )?;
        if matches!(self.cur.kind, Tk::Str) {
            return Err(());
        }
        self.completion.reg = self.alloc_hidden_local()?;
        while !self.at_eof() {
            self.parse_list_statement()?;
        }
        let reg = self.completion.reg;
        self.emit_abx(Opcode::Return, reg, 0, Span::default());
        self.hoist_declarations()?;
        self.finalize_frame()
    }

    pub(super) fn hoist_var(&mut self, atom: Atom, span: Span) -> R<()> {
        let idx = self.chunk_atom_idx(atom)?;
        self.hoisted.vars.push((idx, span));
        Ok(())
    }

    pub(super) fn hoist_lexical(&mut self, atom: Atom, constant: bool, span: Span) -> R<()> {
        let idx = self.chunk_atom_idx(atom)?;
        self.hoisted.lexicals.push((idx, constant, span));
        Ok(())
    }

    pub(super) fn hoist_function(&mut self, atom: Atom, child: ChunkId, span: Span) -> R<()> {
        let idx = self.chunk_atom_idx(atom)?;
        self.hoisted.functions.push((child, idx, span));
        Ok(())
    }

    fn hoist_declarations(&mut self) -> R<()> {
        let unused = self.take_unused_stores();
        let start = self.ctx().code.len();
        let hoisted = std::mem::take(&mut self.hoisted);
        for (idx, span) in hoisted.vars {
            let function = hoisted.functions.iter().any(|&(_, name, _)| name == idx);
            self.emit_ext(
                ExtOp::DeclareGlobalVar,
                u16::from(function),
                u32::from(idx),
                span,
            );
        }
        for (idx, constant, span) in hoisted.lexicals {
            self.emit_ext(
                ExtOp::DeclareGlobalLex,
                u16::from(constant),
                u32::from(idx),
                span,
            );
        }
        // The completion register is free until the first statement, so it holds each closure
        // on its way to the global and then gets its initial value.
        let reg = self.completion.reg;
        for (child, idx, span) in hoisted.functions {
            self.emit_new_closure(self.cur_func, reg, child, span)?;
            self.emit_ext(ExtOp::SetGlobalIc, u16::from(reg), u32::from(idx), span);
        }
        self.emit_undefined(reg, Span::default());
        move_to_front(self.ctx_mut(), start, &unused);
        Ok(())
    }
}

/// Moves the straight-line code from `start` to the front and deletes the words at `unused`,
/// before any jump is resolved.
fn move_to_front(f: &mut FuncCtx, start: usize, unused: &[usize]) {
    let shift = f.code.len() - start;
    if !unused.is_empty() {
        delete_words(&mut f.code, unused);
        delete_words(&mut f.spans, unused);
    }
    f.code.rotate_right(shift);
    f.spans.rotate_right(shift);
    let moved = |at: usize| at + shift - unused.partition_point(|&gone| gone < at);
    for label in f.labels.iter_mut().flatten() {
        *label = moved(*label);
    }
    for fixup in &mut f.fixups {
        fixup.pc = moved(fixup.pc);
    }
}

fn delete_words<T>(words: &mut Vec<T>, unused: &[usize]) {
    let mut at = 0;
    let mut next = unused.iter().peekable();
    words.retain(|_| {
        let gone = next.next_if_eq(&&at).is_some();
        at += 1;
        !gone
    });
}
