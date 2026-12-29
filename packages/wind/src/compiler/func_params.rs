// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function parameter binding and parameter/body scope helpers.

use crate::atom::Atom;
use crate::compiler::function::{ParamKind, ParamPlan};
use crate::parser::PError as JsError;

impl<'a> Compiler<'a> {
    /// Returns true when parameters require a separate body environment.
    pub(super) fn has_parameter_expressions(plans: &[ParamPlan]) -> bool {
        plans
            .iter()
            .any(|plan| !matches!(plan.kind, ParamKind::Simple))
    }

    /// Binds a parameter name; duplicate sloppy parameters share the last slot.
    pub(super) fn bind_param_name(&mut self, atom: Atom, slot: u8) -> Result<(), JsError> {
        self.bind_param_name_slot(atom, slot, None)
    }

    /// Binds a parameter name to a fast or wide slot; duplicate sloppy parameters share the last.
    pub(super) fn bind_param_name_slot(
        &mut self,
        atom: Atom,
        reg: u8,
        wide_slot: Option<u16>,
    ) -> Result<(), JsError> {
        let cur = self.cur;
        let scope_idx = self.funcs[cur].func_scope;
            .funcs
            .get_mut(cur)
            return Ok(());
        }
        self.bind_local_slot(atom, BindingKind::Param, reg, wide_slot, 0, false, false)
    }

    /// Binds a hidden local for `new.target`, where inner arrows and direct eval can find it.
    pub(super) fn bind_new_target(
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        if !needed {
            return Ok(None);
        }
        let reg = self.alloc_hidden_local(span)?;
        let atom = self.atom_new_target;
        self.bind_local(atom, BindingKind::Const, reg, 0, false, false)?;
        Ok(Some(reg))
    }

    /// Allocates the hidden register that holds a sloppy function's eval variable scope node.
    pub(super) fn bind_variable_object(
        &mut self,
        needed: bool,
        span: Span,
    ) -> Result<Option<u8>, JsError> {
        if !needed {
            return Ok(None);
        }
        Ok(Some(self.alloc_hidden_local(span)?))
    }

    /// Fills the registers of `arguments`, `new.target`, and the eval variable scope.
    /// Arguments past the last parameter arrive in the registers of the locals, so nothing
    /// may write to a local before this.
    pub(super) fn emit_call_objects(
        &mut self,
        arguments: Option<u8>,
        new_target: Option<u8>,
        variable_object: Option<u8>,
        payload: u32,
        span: Span,
    ) {
        if let Some(reg) = arguments {
        }
        if let Some(reg) = new_target {
            self.emit_ext(ExtOp::GetNewTarget, u16::from(reg), 0, span);
        }
        if let Some(reg) = variable_object {
            let payload = 0xFFu32 | (u32::from(SCOPE_FROM_CLOSURE) << 8);
            self.emit_ext(ExtOp::PushScope, u16::from(reg), payload, span);
    fn argument_key_reg(&mut self, key_expr: ExprId, span: Span) -> Result<(u16, u8), JsError> {
        let mark = self.temp_mark();
        let key_reg = match self.try_direct_local(key_expr)? {
            Some(reg) => reg,
            None => {
                let tmp = self.alloc_temp(span)?;
                self.compile_expr_to(key_expr, tmp)?;
                tmp
            }
        };
        Ok((mark, key_reg))
    }

        let (mark, key_reg) = self.argument_key_reg(key_expr, span)?;
        match crate::compiler::analyze::analyze_function(self, fn_id, None, Some(rest_atom))?
            .rest
            .unwrap_or(crate::compiler::analyze::RestUse::Array)
        {
            crate::compiler::analyze::RestUse::Array => Ok(()),
            crate::compiler::analyze::RestUse::LengthOnly => {
            crate::compiler::analyze::RestUse::Kept => {
        let (mark, key_reg) = self.argument_key_reg(key_expr, span)?;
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
        arguments_reg: Option<u8>,
        span: Span,
    ) -> Result<(), JsError> {
        self.ctx_mut().eval.in_params = true;
        let result = self.emit_params_prologue_inner(plans, arguments_reg, span);
        self.ctx_mut().eval.in_params = false;
        result
    }

    #[optimize(size)]
    fn emit_params_prologue_inner(
        &mut self,
        plans: &[ParamPlan],
        arguments_reg: Option<u8>,
        span: Span,
    ) -> Result<(), JsError> {
        for plan in plans {
            match plan.kind {
                ParamKind::Simple => {}
                ParamKind::Default(init) => {
                }
                ParamKind::Rest(leading) => {
                    if let Some(arguments_reg) = arguments_reg {
                        let payload =
                            (1u32 << 31) | (u32::from(arguments_reg) << 8) | u32::from(leading);
                        self.emit_ext(ExtOp::RestParams, u16::from(plan.slot), payload, span);
                    }
                    let inner = match self.arena.pat(plan.pat).kind {
                        PatKind::Rest(inner) => inner,
                        _ => PatId::NONE,
                    };
                        self.bind_pattern_from_reg(inner, plan.slot, span)?;
                    }
                }
                ParamKind::Destructure => {
                    let span = self.arena.pat(plan.pat).span;
                    self.bind_pattern_from_reg(plan.pat, plan.slot, span)?;
                }
            }
        }
        Ok(())
    }

        analyze_params(
            self.arena,
            plans.iter().map(|plan| plan.pat),
            &mut decls,
            self.atom_eval,
        );
    fn emit_param_default(
        &mut self,
        pat: PatId,
        init: crate::parser::ast::ExprId,
        slot: u8,
        span: Span,
    ) -> Result<(), JsError> {
        let inner = match self.arena.pat(pat).kind {
            PatKind::Default { pat: inner, .. } => inner,
            _ => pat,
        };
        let name = match self.arena.pat(inner).kind {
            PatKind::Ident(atom) => Some(atom),
            _ => None,
        };
        self.emit_default_if_undefined(init, slot, name, span)?;
            let span = self.arena.pat(inner).span;
            self.bind_pattern_from_reg(inner, slot, span)?;
        }
        Ok(())
    }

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
