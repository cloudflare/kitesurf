// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Variable declarations: which register each variable gets, and how its value gets there.

use super::Ctx;
use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{BindingKind, NameList, Resolved, pattern_names};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

impl Compiler<'_> {
    pub(super) fn compile_var_decl(
        &mut self,
        kind: VarKind,
        decls: Range,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let arena = self.arena;
        for decl in arena.declarators(decls) {
            let late = self.declare_late_local(decl.pat, span)?;
            let saved_locals = self.ctx().locals_next;
            let saved_wide = self.ctx().wide_locals_next;
            let (pat, init) = (decl.pat, decl.init);
            let result = if init.is_none() {
                if kind == VarKind::Let {
                    self.emit_uninitialized_let(pat)
                } else {
                    Ok(())
                }
            } else if kind.is_using() {
                self.emit_using_declaration(ctx, pat, init, span)
            } else {
                self.emit_decl_init((pat, init), kind, late, span)
            };
            self.restore_locals(saved_locals, saved_wide);
            result?;
        }
        Ok(())
    }

    fn emit_uninitialized_let(&mut self, pat: PatId) -> Result<(), JsError> {
        let mut names = NameList::new();
        pattern_names(self.arena, pat, &mut names);
        for &(atom, name_span) in &names {
            let declared = self
                .local_binding(atom)
                .is_some_and(|binding| binding.kind == BindingKind::Let);
            if !declared {
                continue;
            }
            self.store_undefined_binding(atom, name_span)?;
        }
        Ok(())
    }

    fn store_undefined_binding(&mut self, atom: Atom, span: Span) -> Result<(), JsError> {
        if let Resolved::Local { reg, .. } = self.resolve_name(atom)? {
            self.emit_undefined(reg, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.emit_undefined(tmp, span);
        let result = self.store_name(atom, tmp, span);
        self.free_temps(mark);
        result
    }

    pub(super) fn emit_decl_init(
        &mut self,
        (pat, init): (PatId, ExprId),
        kind: VarKind,
        late: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let node = self.arena.pat(pat);
        if let PatKind::Ident(atom) = node.kind {
            let name = self.is_anonymous_function_definition(init).then_some(atom);
            if let Resolved::Local { reg, needs_tdz, .. } = self.resolve_name(atom)? {
                // Code that runs before the initializer ends can read a `var`, or a `let` that
                // is named earlier, so those keep their old value until it does.
                if (kind == VarKind::Var && !late) || needs_tdz {
                    return self.compile_local_store(init, reg, name, span);
                }
                return self.compile_named_initializer(init, reg, name, span);
            }
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_named_initializer(init, tmp, name, span)?;
            self.store_name(atom, tmp, span)?;
            self.free_temps(mark);
            return Ok(());
        }
        let mark = self.temp_mark();
        let source = match self.pattern_source(pat, init)? {
            Some(reg) => reg,
            None => {
                let tmp = self.alloc_temp(span)?;
                self.compile_expr_to(init, tmp)?;
                tmp
            }
        };
        self.bind_pattern_from_reg(pat, source, span)?;
        self.free_temps(mark);
        Ok(())
    }

    /// Returns the variable that a pattern takes apart, if its register can stand for the value.
    /// Neither the pattern nor any code that it runs may change it before the last name is bound.
    fn pattern_source(&mut self, pat: PatId, value: ExprId) -> Result<Option<u8>, JsError> {
        let arena = self.arena;
        let ExprKind::Identifier(atom) = arena.expr(value).kind else {
            return Ok(None);
        };
        let mut names = NameList::new();
        pattern_names(arena, pat, &mut names);
        let changes = names.iter().any(|&(name, _)| name == atom)
            || pattern_has_code(arena, pat)
            || self.others_assign(atom);
        match changes {
            true => Ok(None),
            false => self.try_direct_local(value),
        }
    }
}

/// Whether a pattern contains defaults or computed keys.
fn pattern_has_code(arena: &AstArena, pat: PatId) -> bool {
    if pat.is_none() {
        return false;
    }
    match &arena.pat(pat).kind {
        PatKind::Ident(_) => false,
        PatKind::Default { .. } => true,
        PatKind::Rest(inner) => pattern_has_code(arena, *inner),
        PatKind::Array { elems } => {
            let elems = arena.pat_items(*elems);
            elems.iter().any(|&elem| pattern_has_code(arena, elem))
        }
        PatKind::Object { props } => arena.pat_props(*props).iter().any(|prop| match prop {
            PatProp::KeyValue { key, value } => {
                matches!(key, PropKey::Computed(_)) || pattern_has_code(arena, *value)
            }
            PatProp::Shorthand { init, .. } => !init.is_none(),
            PatProp::Rest(rest) => pattern_has_code(arena, *rest),
        }),
    }
}
