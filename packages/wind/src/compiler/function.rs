// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function, arrow, method, and root chunk compilation.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::dynamic_scope::DynamicScope;
use crate::compiler::scope::{
    analyze_lexicals, collect_block_lexicals, collect_function_vars, BindingKind,
};
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::parser::ast::*;
use crate::value::ChunkId;

#[path = "direct_eval.rs"]
mod direct_eval;

#[path = "func_params.rs"]
mod func_params;

mod calls;

use crate::compiler::analyze::{ArgumentsUse, analyze_function};
pub(crate) struct ParamPlan {
    pub(crate) slot: u8,
    pub(crate) pat: PatId,
    pub(crate) kind: ParamKind,
}

pub(crate) enum ParamKind {
    Simple,
    Default(ExprId),
    Rest(u16),
    Destructure,
}

fn chunk_flag(flag: u16, on: bool) -> u16 {
    if on { flag } else { 0 }
}

            }
fn too_many_params() -> JsError {
    JsError::new(ErrorKind::InternalError, "too many function parameters")
}

) -> Result<FunctionHeader<'a>, JsError> {
    if param_pats.len() > crate::compiler::bytecode::MAX_PARAM_COUNT {
        return Err(too_many_params());
    }
    let param_count = u16::try_from(param_pats.len()).map_err(|_| too_many_params())?;
    Ok(FunctionHeader {
    })
}

impl<'a> Compiler<'a> {
    /// Compiles a function expression into `dst` via `NewClosure`.
    #[optimize(size)]
    pub(crate) fn emit_function_expr(
        &mut self,
        expr: ExprId,
        func: FnId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(name) = self.arena.functions[func.0 as usize].name {
            let mark = self.temp_mark();
            let name_scope = self.push_scope_frame(reg);
            self.bind_local(name, BindingKind::FunctionName, reg, 0, false, false)?;
            self.compile_closure_into(func, reg, span)?;
            self.emit_closure_default_name(expr, reg, span)?;
            self.emit_scope_close_if_captured(name_scope, reg, span);
            self.emit_mov(dst, reg, span);
            self.pop_scope_frame();
            self.free_temps(mark);
            return Ok(());
        }
        self.compile_closure_into(func, dst, span)?;
        self.emit_closure_default_name(expr, dst, span)
    }

    pub(crate) fn compile_closure_into(
        &mut self,
        fn_id: FnId,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        self.compile_closure_flags(fn_id, dst, 0, span)
    }

    #[inline(always)]
    pub(crate) fn compile_closure_flags(
        &mut self,
        fn_id: FnId,
        dst: u8,
        extra_flags: u16,
        span: Span,
    ) -> Result<(), JsError> {
        let parent = self.cur;
        let child_id = self.compile_child_function(fn_id, parent, extra_flags)?;
        let child_idx = self.push_child_chunk(child_id)?;
        self.emit_new_closure(dst, child_idx, span);
        Ok(())
    }

    pub(crate) fn push_child_chunk(&mut self, chunk_id: ChunkId) -> Result<u16, JsError> {
        let f = self.ctx_mut();
        if f.child_chunks.len() >= u16::MAX as usize {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "child chunk table overflow",
            ));
        }
        let idx = f.child_chunks.len() as u16;
        f.child_chunks.push(chunk_id);
        Ok(idx)
    }

    pub(crate) fn compile_function_chunk(
        &mut self,
        fn_id: FnId,
        parent: usize,
        extra_flags: u16,
    ) -> Result<ChunkId, JsError> {
        let _guard = crate::nesting::guard()?;
    }

    #[inline(never)]
    fn compile_function_chunk_inner(
        &mut self,
        fn_id: FnId,
        extra_flags: u16,
    ) -> Result<ChunkId, JsError> {
        let h = decode_function_header(self.arena, fn_id, parent_strict)?;
        let arena = self.arena;
        if self.pending_lazy_plan.is_some() {
            self.apply_pending_lazy_plan();
        }
        let mut flags = extra_flags
        let checks_uninitialized_this = flags & ChunkFlags::DERIVED_CTOR != 0 || parent_checks;
        self.ctx_mut().checks_uninitialized_this = checks_uninitialized_this;
        self.ctx_mut().super_call |= flags & ChunkFlags::DERIVED_CTOR != 0;
        self.ctx_mut().this_initialized = inherited_initialized;
        self.ctx_mut().func_scope = scope_idx;
            self.bind_local(self.atom_this, BindingKind::Param, 0, 0, false, false)?;
        }
        if param_count > 254 && !spill_params {
            return Err(too_many_params());
        }
        self.ctx_mut().param_count = param_count;
        let mut plans: Vec<ParamPlan> = Vec::new();
                let PatKind::Ident(atom) = self.arena.pat(pat_id).kind else {
                    return Err(too_many_params());
                };
                    let start_slot = param_count.checked_add(1).ok_or_else(too_many_params)?;
                    let f = self.ctx_mut();
                        return Err(too_many_params());
                        let slot = u16::try_from(1 + index).map_err(|_| too_many_params())?;
                        let max_regs = slot.checked_add(1).ok_or_else(too_many_params)?;
                        f.max_regs = f.max_regs.max(max_regs);
                        let copy = u8::try_from(1 + index).map_err(|_| too_many_params())?;
                        copies.push((copy, slot));
                    plans.push(ParamPlan {
                        pat: pat_id,
                        kind: ParamKind::Simple,
                    });
                }
                }
                }
                }
                        plan.kind =
                            ParamKind::Rest(u16::try_from(index).map_err(|_| too_many_params())?);
                }
            }
        }
            true => analyze_function(self, fn_id, Some(&plans[..]), None)?
                .arguments
                .unwrap_or(ArgumentsUse::Object),
        let sloppy = !strict;
            collect_function_vars(arena, body_stmts, sloppy)
        } else {
            SmallVec::new()
        };
        let mut undefined_vars: Vec<(Atom, u8, Option<u16>)> = Vec::new();
        let mut resets: Vec<(u8, Option<u16>)> = Vec::new();
        let eval_atom = self.atom_eval;
        }
        if separate {
            }
            if arguments_reg.is_none() {
                    if let ParamKind::Rest(leading) = plan.kind {
                    }
                }
            }
            self.emit_call_objects(
                arguments_reg,
                new_target_reg,
                variable_object_reg,
                span,
            );
            self.push_variable_object_scope(variable_object_reg);
            for (atom, kind) in hoisted {
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
                if let Some(&(_, param_reg)) = param_values.iter().find(|(name, _)| *name == atom) {
                    match wide {
                        Some(slot) => self.emit_set_wide_local(param_reg, slot, span),
                        None => self.emit_mov(reg, param_reg, span),
                    }
                } else if kind == BindingKind::Var {
                    undefined_vars.push((atom, reg, wide));
                }
            }
            for decl in lexicals {
                if decl.kind == BindingKind::Function {
                    continue;
                }
                let needs_tdz = decl.needs_tdz;
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(
                    decl.atom,
                    decl.kind,
                    reg,
                    wide,
                    decl.init_pos,
                    needs_tdz,
                    false,
                )?;
                if needs_tdz {
                    resets.push((reg, wide));
                }
            }
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
        } else {
                if self.local_binding(atom).is_some() {
                    continue;
                }
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
                if kind == BindingKind::Var {
                    undefined_vars.push((atom, reg, wide));
                }
            }
            for decl in lexicals {
                if decl.kind == BindingKind::Function || self.local_binding(decl.atom).is_some() {
                    continue;
                }
                let needs_tdz = decl.needs_tdz;
                let (reg, wide) = self.alloc_local_slot(span)?;
                self.bind_local_slot(
                    decl.atom,
                    decl.kind,
                    reg,
                    wide,
                    decl.init_pos,
                    needs_tdz,
                    false,
                )?;
                if needs_tdz {
                    resets.push((reg, wide));
                }
            }
            }
            self.emit_call_objects(
                arguments_reg,
                new_target_reg,
                variable_object_reg,
                arguments_payload,
                span,
            );
            for &(reg, wide) in resets.iter() {
                self.emit_reset_local(reg, wide, span)?;
            }
            self.push_variable_object_scope(variable_object_reg);
        }
        let length =
            u16::try_from(self.function_length(params_range)).map_err(|_| too_many_params())?;
    }

    #[optimize(size)]
    fn compile_block_body(
        &mut self,
        body_stmts: &[StmtId],
        params_range: Range,
        span: Span,
        is_generator: bool,
    ) -> Result<ChunkId, JsError> {
            .last()
        }
    }

    fn bind_param_pat(&mut self, pat: PatId, slot: u8, span: Span) -> Result<(), JsError> {
        if let PatKind::Ident(atom) = self.arena.pat(pat).kind {
            self.bind_param_name(atom, slot)
        } else {
            self.bind_pattern_names_param(pat, span)
        }
    }

    fn push_variable_object_scope(&mut self, reg: Option<u8>) {
        let Some(reg) = reg else { return };
        let cur = self.cur;
        self.funcs[cur]
            .dynamic_scopes
            .push(DynamicScope { reg, frame: 0 });
    }

    #[optimize(size)]
    pub(crate) fn compile_empty_constructor(
        &mut self,
        parent: usize,
        derived: bool,
        span: Span,
    ) -> Result<ChunkId, JsError> {
        let kind = if derived {
            ChunkFlags::DERIVED_CTOR
        } else {
            ChunkFlags::CONSTRUCTOR
        };
    }

    pub(crate) fn emit_hoisted_function(
        &mut self,
        atom: Atom,
        func_id: FnId,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.compile_closure_into(func_id, tmp, span)?;
        self.store_name(atom, tmp, span)?;
        self.free_temps(mark);
        Ok(())
    }
}
