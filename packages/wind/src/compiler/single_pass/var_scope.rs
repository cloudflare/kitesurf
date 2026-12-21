// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `var` declarations without hoisting. A `var` gets its register where it is declared, and
//! that register may hold an old temporary, so every read must follow the declaration. When
//! that is not certain, the function goes to the AST compiler, which hoists.

use crate::atom::Atom;
use crate::compiler::bytecode::ExtOp;
use crate::compiler::scope::BindingKind;
use crate::error::Span;

use super::lexer::{Kw, P, Tk};
use super::{R, SinglePass};

/// Marks a binding that no code may read: before its initializer ends or after its block.
const UNREADABLE: u32 = u32::MAX;

/// A `var` declared inside a block, readable only until that block ends.
pub(super) struct BlockVar {
    func: usize,
    scope: usize,
    atom: Atom,
}

impl SinglePass<'_> {
    /// Declares a `var` and parses its initializer. `in_list` means the declaration is not the
    /// body of an `if` or a loop, so it always runs before the rest of its block.
    pub(super) fn parse_var_binding(&mut self, atom: Atom, span: Span, in_list: bool) -> R<()> {
        let (reg, fresh) = self.resolve_var_decl(atom, span, in_list)?;
        let has_init = self.at_p(P::Assign);
        if has_init {
            self.bump()?;
        }
        let (Some(reg), true) = (reg, fresh) else {
            if has_init {
                self.parse_decl_init(0, reg, false, 0, atom, span)?;
            }
            return Ok(());
        };
        if !has_init {
            // In a loop the variable keeps the value from the previous iteration.
            if !self.ctx().break_stack.is_empty() {
                return Err(());
            }
            self.emit_undefined(reg, span);
            return Ok(());
        }
        if matches!(self.cur.kind, Tk::Keyword(Kw::Function)) {
            // A named function value usually refers to itself, which is safe once initialized.
            self.emit_undefined(reg, span);
            return self.parse_decl_init(0, Some(reg), false, 0, atom, span);
        }
        self.set_var_init_pos(self.cur_func, atom, UNREADABLE);
        self.parse_decl_init(0, Some(reg), true, 0, atom, span)?;
        self.set_var_init_pos(self.cur_func, atom, 0);
        Ok(())
    }

    /// Returns the register, or `None` for a global, and whether nothing has written it yet.
    fn resolve_var_decl(&mut self, atom: Atom, span: Span, in_list: bool) -> R<(Option<u8>, bool)> {
        let func_idx = self.cur_func;
        let func_scope = self.ctx().func_scope;
        if let Some(found) = self.local_binding(atom) {
            let declared = self.funcs[func_idx].scopes[func_scope].find(atom);
            let is_var = matches!(
                found.kind,
                BindingKind::Var | BindingKind::Param | BindingKind::Function
            );
            if !is_var || declared.is_none_or(|binding| binding.id != found.id) {
                return Err(());
            }
            if found.init_pos != UNREADABLE {
                return Ok(((!found.global).then_some(found.reg), false));
            }
            // Without an initializer the variable keeps the value from the earlier block.
            if !self.at_p(P::Assign) {
                return Err(());
            }
            self.set_var_init_pos(func_idx, atom, 0);
            self.track_block_var(atom, in_list)?;
            return Ok((Some(found.reg), true));
        }
        let global = self.is_root_frame();
        let reg = if global {
            0
        } else {
            self.alloc_hidden_local()?
        };
        self.bind_new_binding(
            func_idx,
            func_scope,
            atom,
            BindingKind::Var,
            reg,
            0,
            false,
            global,
        )?;
        if global {
            let idx = self.chunk_atom_idx(atom)?;
            self.emit_ext(ExtOp::DeclareGlobalVar, 0, u32::from(idx), span);
            return Ok((None, false));
        }
        self.track_block_var(atom, in_list)?;
        Ok((Some(reg), true))
    }

    fn track_block_var(&mut self, atom: Atom, in_list: bool) -> R<()> {
        if !in_list {
            return Err(());
        }
        let scope = self.ctx().scopes.len() - 1;
        if scope != self.ctx().func_scope {
            self.block_vars.push(BlockVar {
                func: self.cur_func,
                scope,
                atom,
            });
        }
        Ok(())
    }

    /// Whether `atom` is a `var` of an open block. A closure over it could outlive the block.
    pub(super) fn is_block_var(&self, func: usize, atom: Atom) -> bool {
        self.block_vars
            .iter()
            .any(|var| var.func == func && var.atom == atom)
    }

    /// Makes the `var` declarations of the current scope unreadable when it closes.
    pub(super) fn close_block_vars(&mut self) {
        let func = self.cur_func;
        let scope = self.ctx().scopes.len() - 1;
        while let Some(var) = self
            .block_vars
            .pop_if(|var| var.func == func && var.scope == scope)
        {
            self.set_var_init_pos(func, var.atom, UNREADABLE);
        }
    }

    fn set_var_init_pos(&mut self, func: usize, atom: Atom, init_pos: u32) {
        let ctx = &mut self.funcs[func];
        let frame = &mut ctx.scopes[ctx.func_scope];
        if let Some(binding) = frame.bindings.iter_mut().find(|b| b.atom == atom) {
            binding.init_pos = init_pos;
        }
    }
}
