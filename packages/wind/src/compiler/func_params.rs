// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function parameter binding and parameter/body scope helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::{Opcode, PrimKind};
use crate::compiler::emit::Compiler;
use crate::compiler::function::{ParamKind, ParamPlan};
use crate::compiler::scope::{pattern_names, BindingKind, NameList, Resolved};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{PatId, PatKind};

impl<'a> Compiler<'a> {
    /// Returns true when parameters require a separate body environment.
    pub(super) fn has_parameter_expressions(plans: &[ParamPlan]) -> bool {
        plans
            .iter()
            .any(|plan| !matches!(plan.kind, ParamKind::Simple))
    }

    /// Binds a parameter name; duplicate sloppy parameters share the last slot.
    pub(super) fn bind_param_name(&mut self, atom: Atom, slot: u8) -> Result<(), JsError> {
        let cur = self.cur;
        let scope_idx = self.funcs[cur].func_scope;
        let frame = self
            .funcs
            .get_mut(cur)
            .and_then(|ctx| ctx.scopes.get_mut(scope_idx));
        if let Some(binding) = frame
            .into_iter()
            .flat_map(|frame| frame.bindings.iter_mut())
            .find(|binding| binding.atom == atom)
        {
            binding.reg = slot;
            return Ok(());
        }
        self.bind_local(atom, BindingKind::Param, slot, 0, false, false)
    }

    /// Binds the register for the arguments object unless a parameter or declaration owns
    /// the name; the caller emits `CreateArguments` into the returned register.
    pub(super) fn bind_arguments_object(
        &mut self,
        needed: bool,
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        if !needed || self.local_binding(self.atom_arguments).is_some() {
            return Ok(None);
        }
        let reg = self.alloc_hidden_local(span)?;
        self.bind_local(
            self.atom_arguments,
            BindingKind::Arguments,
            reg,
            0,
            false,
            false,
        )?;
        Ok(Some(reg))
    }

    /// Captures the enclosing `arguments` binding so direct eval in an arrow shares it; there
    /// is no upvalue when a local binding shadows the name or it resolves as a global.
    pub(super) fn capture_lexical_arguments(
        &mut self,
        needed: bool,
    ) -> Result<Option<u16>, JsError> {
        if !needed || self.local_binding(self.atom_arguments).is_some() {
            return Ok(None);
        }
        match self.resolve_name(self.atom_arguments)? {
            Resolved::Upval { index, .. } => Ok(Some(index)),
            _ => Ok(None),
        }
    }

    pub(super) fn bind_pattern_names_param(
        &mut self,
        pat: PatId,
        span: Span,
    ) -> Result<(), JsError> {
        let mut names = NameList::new();
        pattern_names(self.arena, pat, &mut names);
        for &(atom, _) in &names {
            if self.local_binding(atom).is_some() {
                continue;
            }
            let reg = self.alloc_hidden_local(span)?;
            self.bind_local(atom, BindingKind::Param, reg, 0, false, false)?;
        }
        Ok(())
    }

    /// Returns the current parameter-frame bindings as `(name, register)` pairs.
    pub(super) fn param_binding_regs(&self) -> Vec<(Atom, u8)> {
        let ctx = &self.funcs[self.cur];
        ctx.scopes
            .get(ctx.func_scope)
            .map(|frame| {
                frame
                    .bindings
                    .iter()
                    .filter(|binding| binding.atom != self.atom_this)
                    .map(|binding| (binding.atom, binding.reg))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn emit_params_prologue(
        &mut self,
        plans: &[ParamPlan],
        span: Span,
    ) -> Result<(), JsError> {
        for plan in plans {
            match plan.kind {
                ParamKind::Simple => {}
                ParamKind::Default(init) => {
                    self.emit_param_default(plan.pat, init, plan.slot, span)?
                }
                ParamKind::Rest(_) => {
                    let inner = match self.arena.pat(plan.pat).kind {
                        PatKind::Rest(inner) => inner,
                        _ => PatId::NONE,
                    };
                    if !self.param_uses_slot(inner) && !inner.is_none() {
                        self.bind_pattern_from_reg(inner, plan.slot, span)?;
                    }
                }
                ParamKind::Destructure => self.bind_pattern_from_reg(plan.pat, plan.slot, span)?,
            }
        }
        Ok(())
    }

    fn emit_param_default(
        &mut self,
        pat: PatId,
        init: crate::parser::ast::ExprId,
        slot: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let skip = self.new_label();
        let mark = self.temp_mark();
        let cmp = self.alloc_temp(span)?;
        self.emit_load_prim(PrimKind::Undefined, cmp, span);
        self.emit_abc(Opcode::StrictEq, cmp, slot, cmp, span);
        self.emit_jmp_if_false_label(cmp, skip, span);
        self.compile_expr_to(init, slot)?;
        self.bind_label(skip);
        self.free_temps(mark);
        let inner = match self.arena.pat(pat).kind {
            PatKind::Default { pat: inner, .. } => inner,
            _ => pat,
        };
        if !self.param_uses_slot(inner) && !inner.is_none() {
            self.bind_pattern_from_reg(inner, slot, span)?;
        }
        Ok(())
    }

    fn param_uses_slot(&self, pat: PatId) -> bool {
        matches!(self.arena.pat(pat).kind, PatKind::Ident(_))
    }
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;
    use crate::eval_fresh;

    fn run(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn duplicate_sloppy_params_bind_last_argument() {
        let result = run("function f(x, x) { return x; } String(f(1, 2));");
        assert_eq!(result, "2");
    }

    #[test]
    fn non_simple_params_separate_body_var_bindings() {
        let result =
            run("function f(a = 1, b = () => a) { var a = 2; return a + ',' + b(); } String(f());");
        assert_eq!(result, "2,1");
        let error = eval_fresh("function f(a = () => b) { var b = 1; return a(); } f();")
            .expect_err("body var must not be visible from parameter scope");
        assert_eq!(error.kind, ErrorKind::ReferenceError);
    }

    #[test]
    fn arguments_object_is_visible_in_parameter_defaults() {
        let result = run("function f(a = arguments.length) { return a; } String(f(undefined, 2));");
        assert_eq!(result, "2");
    }
}
