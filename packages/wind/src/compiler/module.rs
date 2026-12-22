// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module root compilation (imports, exports, top-level await).

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::expr::unwrap_paren;
use crate::compiler::scope::{pattern_names, BindingKind, NameList};
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::parser::ast::*;
use crate::value::Value;

pub(super) enum ModItem {
    Stmt(StmtId),
    DefaultExpr(ExprId),
    DefaultClass(ClassId, Option<Atom>),
    DefaultFunction,
    Skip,
}

/// The part of a module that one chunk runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModulePart {
    Whole,
    /// Declares the bindings and creates the functions, so import cycles can call them early.
    Link,
    /// The statements, which need the `Link` chunk to have run.
    Body,
}

impl<'a> Compiler<'a> {
    pub(crate) fn compile_module_root(
        &mut self,
        program: &Program,
        part: ModulePart,
    ) -> Result<(), JsError> {
        let span = Span::default();
        self.validate_module_exports(program)?;
        self.hoist_module(program, part, span)?;
        if part != ModulePart::Link {
            let default_atom = self.atoms.intern("*default*");
            let items = self.collect_module_items(program);
            self.compile_module_items_with_using(&items, default_atom)?;
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp(span)?;
        self.emit_undefined(dst, span);
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        Ok(())
    }

    fn collect_module_items(&self, program: &Program) -> Vec<ModItem> {
        let mut out = Vec::new();
        for &item_id in program.module_items() {
            let item = match &self.arena.module_items[item_id.0 as usize] {
                ModuleItem::Stmt(stmt) => ModItem::Stmt(*stmt),
                ModuleItem::Import(_) => ModItem::Skip,
                ModuleItem::Export(decl) => match decl {
                    ExportDecl::Declaration(stmt) => ModItem::Stmt(*stmt),
                    ExportDecl::DefaultExpr(expr) => ModItem::DefaultExpr(*expr),
                    ExportDecl::DefaultFunction(_) => ModItem::DefaultFunction,
                    ExportDecl::DefaultClass(class) => {
                        ModItem::DefaultClass(*class, self.arena.classes[class.0 as usize].name)
                    }
                    ExportDecl::Named { .. } | ExportDecl::All { .. } => ModItem::Skip,
                },
            };
            out.push(item);
        }
        out
    }

    fn hoist_module(
        &mut self,
        program: &Program,
        part: ModulePart,
        span: Span,
    ) -> Result<(), JsError> {
        let mut decls: Vec<(Atom, BindingKind)> = Vec::new();
        let mut functions: Vec<(Atom, FnId, Option<Atom>)> = Vec::new();
        let default_binding = self.atoms.intern("*default*");
        let default_name = self.atoms.intern("default");
        for &item_id in program.module_items() {
            match &self.arena.module_items[item_id.0 as usize] {
                ModuleItem::Import(decl) => {
                    for spec in self.arena.import_specs(decl.specifiers) {
                        let local = match spec {
                            ImportSpecifier::Default(atom)
                            | ImportSpecifier::Namespace(atom)
                            | ImportSpecifier::Named { local: atom, .. } => *atom,
                        };
                        decls.push((local, BindingKind::Const));
                    }
                }
                ModuleItem::Stmt(stmt) => {
                    self.collect_decl_names(*stmt, &mut decls, &mut functions)
                }
                ModuleItem::Export(decl) => match decl {
                    ExportDecl::Declaration(stmt) => {
                        self.collect_decl_names(*stmt, &mut decls, &mut functions);
                    }
                    ExportDecl::DefaultExpr(_) => {
                        decls.push((default_binding, BindingKind::Let));
                    }
                    ExportDecl::DefaultFunction(func) => {
                        match self.arena.functions[func.0 as usize].name {
                            Some(name) => {
                                decls.push((name, BindingKind::Function));
                                functions.push((name, *func, None));
                            }
                            None => {
                                decls.push((default_binding, BindingKind::Function));
                                functions.push((default_binding, *func, Some(default_name)));
                            }
                        }
                    }
                    ExportDecl::DefaultClass(class) => {
                        let name = self.arena.classes[class.0 as usize].name;
                        match name {
                            Some(name) => decls.push((name, BindingKind::Class)),
                            None => decls.push((default_binding, BindingKind::Let)),
                        }
                    }
                    _ => {}
                },
            }
        }
        for (atom, kind) in decls {
            if self.local_binding(atom).is_some() {
                continue;
            }
            self.bind_local(atom, kind, 0, 0, false, true)?;
            if part == ModulePart::Body {
                continue;
            }
            let idx = self.chunk_atom_idx(atom)?;
            let op = match kind {
                BindingKind::Var | BindingKind::Function => ExtOp::DeclareGlobalVar,
                _ => ExtOp::DeclareGlobalLex,
            };
            self.emit_ext(op, 0, idx as u32, span);
        }
        if part == ModulePart::Body {
            return Ok(());
        }
        for (atom, func, display_name) in functions {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_closure_into(func, tmp, span)?;
            if let Some(name) = display_name {
                self.emit_define_function_name(tmp, name, span)?;
            }
            let idx = self.chunk_atom_idx(atom)?;
            self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
            self.free_temps(mark);
        }
        Ok(())
    }

    pub(crate) fn emit_module_default_expr(
        &mut self,
        expr: ExprId,
        target: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let name = self.atoms.intern("default");
        let node = self.arena.expr(unwrap_paren(self.arena, expr));
        if let ExprKind::Class(class) = node.kind {
            let class_span = node.span;
            self.compile_named_class_into(class, tmp, Some(name), class_span)?;
        } else {
            self.compile_expr_to(expr, tmp)?;
            if self.is_anonymous_function_definition(expr) {
                self.emit_define_function_name(tmp, name, span)?;
            }
        }
        let idx = self.chunk_atom_idx(target)?;
        self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_module_var_decl(
        &mut self,
        stmt_id: StmtId,
        span: Span,
    ) -> Result<bool, JsError> {
        if stmt_id.is_none() {
            return Ok(false);
        }
        let node = self.arena.stmt(stmt_id);
        let StmtKind::VarDecl {
            kind: VarKind::Let | VarKind::Const,
            decls,
        } = &node.kind
        else {
            return Ok(false);
        };
        let decls = *decls;
        if self
            .arena
            .declarators(decls)
            .iter()
            .any(|decl| !decl.init.is_none())
        {
            return Ok(false);
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.emit_undefined(tmp, span);
        for decl in self.arena.declarators(decls) {
            let mut names = NameList::new();
            pattern_names(self.arena, decl.pat, &mut names);
            for &(atom, _) in &names {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
            }
        }
        self.free_temps(mark);
        Ok(true)
    }

    fn validate_module_exports(&self, program: &Program) -> Result<(), JsError> {
        let arena = self.arena;
        let mut decls: Vec<(Atom, BindingKind)> = Vec::new();
        let mut functions = Vec::new();
        for &item_id in program.module_items() {
            match &arena.module_items[item_id.0 as usize] {
                ModuleItem::Import(decl) => {
                    for spec in arena.import_specs(decl.specifiers) {
                        let atom = match spec {
                            ImportSpecifier::Default(atom)
                            | ImportSpecifier::Namespace(atom)
                            | ImportSpecifier::Named { local: atom, .. } => *atom,
                        };
                        decls.push((atom, BindingKind::Const));
                    }
                }
                ModuleItem::Stmt(id) => {
                    self.collect_decl_names(*id, &mut decls, &mut functions);
                }
                ModuleItem::Export(decl) => match decl {
                    ExportDecl::Declaration(id) => {
                        self.collect_decl_names(*id, &mut decls, &mut functions);
                    }
                    ExportDecl::DefaultFunction(func) => {
                        let name = arena.functions[func.0 as usize].name;
                        decls.extend(name.map(|n| (n, BindingKind::Function)));
                    }
                    ExportDecl::DefaultClass(class) => {
                        let name = arena.classes[class.0 as usize].name;
                        decls.extend(name.map(|n| (n, BindingKind::Class)));
                    }
                    _ => {}
                },
            }
        }
        for &item_id in program.module_items() {
            let ModuleItem::Export(ExportDecl::Named {
                specifiers,
                source: None,
                ..
            }) = &arena.module_items[item_id.0 as usize]
            else {
                continue;
            };
            for spec in arena.export_specs(*specifiers) {
                if let ModuleExportName::Ident(local) = spec.local
                    && !decls.iter().any(|&(atom, _)| atom == local)
                {
                    return Err(JsError::syntax("Undeclared export", Span::default()));
                }
            }
        }
        Ok(())
    }

    fn collect_decl_names(
        &self,
        stmt_id: StmtId,
        decls: &mut Vec<(Atom, BindingKind)>,
        functions: &mut Vec<(Atom, FnId, Option<Atom>)>,
    ) {
        if stmt_id.is_none() {
            return;
        }
        let stmt = self.arena.stmt(stmt_id);
        match &stmt.kind {
            StmtKind::VarDecl { kind, decls: range } => {
                let binding_kind = match kind {
                    VarKind::Var => BindingKind::Var,
                    VarKind::Let => BindingKind::Let,
                    VarKind::Const | VarKind::Using | VarKind::AwaitUsing => BindingKind::Const,
                };
                for decl in self.arena.declarators(*range) {
                    let mut names = NameList::new();
                    pattern_names(self.arena, decl.pat, &mut names);
                    for &(atom, _) in &names {
                        decls.push((atom, binding_kind));
                    }
                }
            }
            StmtKind::FunctionDecl { func } => {
                if let Some(name) = self.arena.functions[func.0 as usize].name {
                    decls.push((name, BindingKind::Function));
                    functions.push((name, *func, None));
                }
            }
            StmtKind::ClassDecl { class } => {
                if let Some(name) = self.arena.classes[class.0 as usize].name {
                    decls.push((name, BindingKind::Class));
                }
            }
            _ => self.collect_nested_var_names(stmt_id, decls),
        }
    }

    fn push_var_names(&self, range: Range, decls: &mut Vec<(Atom, BindingKind)>) {
        for decl in self.arena.declarators(range) {
            let mut names = NameList::new();
            pattern_names(self.arena, decl.pat, &mut names);
            for &(atom, _) in &names {
                decls.push((atom, BindingKind::Var));
            }
        }
    }

    fn collect_nested_var_names(&self, stmt_id: StmtId, decls: &mut Vec<(Atom, BindingKind)>) {
        if stmt_id.is_none() {
            return;
        }
        let node = self.arena.stmt(stmt_id);
        match &node.kind {
            StmtKind::VarDecl {
                kind: VarKind::Var,
                decls: range,
            } => self.push_var_names(*range, decls),
            StmtKind::Block { body } => {
                for &inner in self.arena.stmt_items(*body) {
                    self.collect_nested_var_names(inner, decls);
                }
            }
            StmtKind::If {
                consequent,
                alternate,
                ..
            } => {
                self.collect_nested_var_names(*consequent, decls);
                self.collect_nested_var_names(*alternate, decls);
            }
            StmtKind::For {
                init: ForInit::Var(VarKind::Var, range),
                body,
                ..
            } => {
                self.push_var_names(*range, decls);
                self.collect_nested_var_names(*body, decls);
            }
            StmtKind::For { body, .. }
            | StmtKind::While { body, .. }
            | StmtKind::DoWhile { body, .. }
            | StmtKind::Labeled { body, .. } => {
                self.collect_nested_var_names(*body, decls);
            }
            StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
                if let ForHead::Var(VarKind::Var, range) = left {
                    self.push_var_names(*range, decls);
                }
                self.collect_nested_var_names(*body, decls);
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.collect_nested_var_names(*block, decls);
                if let Some(catch) = handler {
                    self.collect_nested_var_names(catch.body, decls);
                }
                self.collect_nested_var_names(*finalizer, decls);
            }
            StmtKind::Switch { cases, .. } => {
                for case in self.arena.cases(*cases) {
                    for &inner in self.arena.stmt_items(case.consequent) {
                        self.collect_nested_var_names(inner, decls);
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn emit_module_class(
        &mut self,
        class: ClassId,
        target: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        let name = self.atoms.intern("default");
        self.compile_named_class_into(class, tmp, Some(name), span)?;
        let idx = self.chunk_atom_idx(target)?;
        self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_folded(
        &mut self,
        dst: u8,
        folded: &Folded,
        span: Span,
    ) -> Result<(), JsError> {
        match folded {
            Folded::Number(n) => self.emit_number(dst, *n, span),
            Folded::Bool(b) => {
                self.emit_bool(*b, dst, span);
                Ok(())
            }
            Folded::Null => {
                self.emit_load_prim(PrimKind::Null, dst, span);
                Ok(())
            }
            Folded::Undefined => {
                self.emit_undefined(dst, span);
                Ok(())
            }
            Folded::Str(units) => self.emit_string_units(dst, units, span),
        }
    }

    pub(crate) fn fold_expr(&self, expr: ExprId) -> Option<Folded> {
        if expr.is_none() {
            return None;
        }
        let node = self.arena.expr(expr);
        match &node.kind {
            ExprKind::Number(n) => Some(Folded::Number(*n)),
            ExprKind::Boolean(b) => Some(Folded::Bool(*b)),
            ExprKind::Null => Some(Folded::Null),
            ExprKind::String(id) => {
                let units = self.strings.units(*id);
                if units.len() > 4096 {
                    return None;
                }
                Some(Folded::Str(SmallVec::from_slice(units)))
            }
            ExprKind::Paren { inner } => self.fold_expr(*inner),
            ExprKind::Unary { op, arg } => self.fold_unary(*op, *arg),
            ExprKind::Binary { op, left, right } => {
                let b = self.fold_expr(*right)?;
                let a = self.fold_expr(*left)?;
                apply_binary_const(*op, &a, &b)
            }
            _ => None,
        }
    }

    fn fold_unary(&self, op: UnaryOp, arg: ExprId) -> Option<Folded> {
        let value = self.fold_expr(arg)?;
        Some(match op {
            UnaryOp::Void => Folded::Undefined,
            UnaryOp::Typeof => {
                let text = match value {
                    Folded::Number(_) => "number",
                    Folded::Bool(_) => "boolean",
                    Folded::Null => "object",
                    Folded::Undefined => "undefined",
                    Folded::Str(_) => "string",
                };
                Folded::Str(text.encode_utf16().collect())
            }
            UnaryOp::Not => Folded::Bool(!match value {
                Folded::Number(n) => n != 0.0 && !n.is_nan(),
                Folded::Bool(b) => b,
                Folded::Null | Folded::Undefined => false,
                Folded::Str(units) => !units.is_empty(),
            }),
            UnaryOp::Minus => Folded::Number(-const_number(&value)?),
            UnaryOp::Plus => Folded::Number(const_number(&value)?),
            UnaryOp::BitNot => Folded::Number((!to_int32(const_number(&value)?)) as f64),
            UnaryOp::Delete => Folded::Bool(true),
        })
    }

    pub(crate) fn emit_bigint(&mut self, dst: u8, id: StrId, span: Span) -> Result<(), JsError> {
        let text = self.strings.to_lossy_string(id);
        let cleaned = text.trim_end_matches('n');
        let (radix, digits) = if let Some(rest) = cleaned
            .strip_prefix("0x")
            .or_else(|| cleaned.strip_prefix("0X"))
        {
            (16, rest)
        } else if let Some(rest) = cleaned
            .strip_prefix("0b")
            .or_else(|| cleaned.strip_prefix("0B"))
        {
            (2, rest)
        } else if let Some(rest) = cleaned
            .strip_prefix("0o")
            .or_else(|| cleaned.strip_prefix("0O"))
        {
            (8, rest)
        } else {
            (10, cleaned)
        };
        let value = num_bigint::BigInt::parse_bytes(digits.as_bytes(), radix).unwrap_or_default();
        let handle = self.heap.alloc_bigint(value);
        let packed = Value::from_bigint(handle);
        self.emit_const_value(dst, packed, span)
    }

    pub(crate) fn emit_regexp(
        &mut self,
        dst: u8,
        pattern: StrId,
        flags: RegExpFlags,
        span: Span,
    ) -> Result<(), JsError> {
        let strings = self.strings;
        let pattern_id = self.heap.strings.intern_utf16(strings.units(pattern));
        let flag_units = regexp_flag_units(flags);
        let flag_id = self.heap.strings.intern_utf16(&flag_units);
        let pat_idx = self.intern_const(Value::from_string(pattern_id))?;
        let flag_idx = self.intern_const(Value::from_string(flag_id))?;
        let payload = pat_idx as u32 | ((flag_idx as u32) << 16);
        self.emit_ext(ExtOp::NewRegExp, dst as u16, payload, span);
        Ok(())
    }

    pub(crate) fn emit_array_literal(
        &mut self,
        dst: u8,
        elems: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let items = self.arena.array_elems(elems);
        let count = items.len();
        let has_spread = items.iter().any(|e| {
            matches!(
                e,
                ArrayElem::Expr(id)
                    if matches!(self.arena.expr(*id).kind, ExprKind::Spread { .. })
            )
        });
        let mark = self.temp_mark();
        let start = match self.prepare_array_window(items, span) {
            Ok(start) => start,
            Err(err) => {
                self.free_temps(mark);
                return Err(err);
            }
        };
        let payload = start as u32 | ((count as u32) << 8);
        let op = if has_spread {
            ExtOp::NewArrayWithSpread
        } else {
            ExtOp::NewArray
        };
        self.emit_ext(op, dst as u16, payload, span);
        self.free_temps(mark);
        Ok(())
    }

    /// Returns the first register: an element may allocate hidden locals, which moves the
    /// start of the scratch area.
    fn prepare_array_window(&mut self, items: &[ArrayElem], span: Span) -> Result<u8, JsError> {
        let base = self.alloc_temps(items.len() as u16, span)?;
        for (index, elem) in items.iter().enumerate() {
            let reg = base + index as u8;
            match elem {
                ArrayElem::Hole => self.emit_load_prim(PrimKind::Empty, reg, span),
                ArrayElem::Expr(id) => {
                    if let ExprKind::Spread { arg } = self.arena.expr(*id).kind {
                        self.compile_expr_to(arg, reg)?;
                    } else {
                        self.compile_expr_to(*id, reg)?;
                    }
                }
            }
        }
        Ok(base)
    }

    pub(crate) fn emit_object_literal(
        &mut self,
        dst: u8,
        props: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let entries = self.arena.prop_items(props);
        let key_count = entries
            .iter()
            .filter(|id| !matches!(self.arena.props[id.0 as usize], PropAst::Spread { .. }))
            .count();
        let class = if key_count == 0 {
            0u16
        } else if key_count <= 2 {
            1
        } else if key_count <= 4 {
            2
        } else {
            3
        };
        let bx = class << 14;
        self.emit_abx(Opcode::NewObject, dst, bx, span);
        for &prop_id in entries {
            self.emit_object_prop(dst, prop_id, span)?;
        }
        Ok(())
    }

    fn emit_object_prop(&mut self, obj: u8, prop_id: PropId, span: Span) -> Result<(), JsError> {
        let prop = &self.arena.props[prop_id.0 as usize];
        match prop {
            PropAst::Init {
                key,
                value,
                shorthand,
            } => self.emit_define_prop_value(obj, *key, *value, *shorthand, span),
            PropAst::Method { key, kind, func } => {
                let mark = self.temp_mark();
                let value_reg = self.alloc_temp(span)?;
                self.compile_closure_flags(*func, value_reg, ChunkFlags::METHOD, span)?;
                self.emit_ext(ExtOp::SetHomeObject, value_reg as u16, obj as u32, span);
                let result = self.emit_method_define(obj, *key, *kind, value_reg, span);
                self.free_temps(mark);
                result
            }
            PropAst::Spread { arg } => {
                let mark = self.temp_mark();
                let src = self.alloc_temp(span)?;
                self.compile_expr_to(*arg, src)?;
                self.emit_ext(ExtOp::CopyDataProps, obj as u16, src as u32, span);
                self.free_temps(mark);
                Ok(())
            }
            PropAst::CoverInitialized { name, init } => {
                let mark = self.temp_mark();
                let value_reg = self.alloc_temp(span)?;
                self.compile_expr_to(*init, value_reg)?;
                let result = self.emit_literal_data(obj, value_reg, *name, span);
                self.free_temps(mark);
                result
            }
        }
    }

    fn prop_key_atom(&mut self, key: PropKey) -> Result<Option<Atom>, JsError> {
        Ok(match key {
            PropKey::Ident(atom) | PropKey::Private(atom) => Some(atom),
            PropKey::String(id) => {
                let text = self.strings.to_lossy_string(id);
                Some(self.atoms.intern(&text))
            }
            PropKey::Number(n) => {
                let text = crate::builtins::number_ops::number_to_string(n, 10);
                Some(self.atoms.intern(&text))
            }
            PropKey::Computed(_) => None,
        })
    }

    fn emit_literal_data(
        &mut self,
        obj: u8,
        value: u8,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(slot) = self.ctx_mut().literal_ic_slot(atom) {
            self.emit_abc(Opcode::DefinePropIc, obj, value, slot, span);
            return Ok(());
        }
        let idx = self.chunk_atom_idx(atom)?;
        let payload = u32::from(obj) | (u32::from(value) << 8) | (u32::from(idx) << 16);
        self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
        Ok(())
    }

    fn emit_define_prop_value(
        &mut self,
        obj: u8,
        key: PropKey,
        value: ExprId,
        shorthand: bool,
        span: Span,
    ) -> Result<(), JsError> {
        if let PropKey::Computed(key_expr) = key {
            let mark = self.temp_mark();
            let key_reg = self.alloc_temp(span)?;
            let value_reg = self.alloc_temp(span)?;
            self.compile_expr_to(key_expr, key_reg)?;
            self.emit_ext(ExtOp::ToPropertyKey, key_reg as u16, key_reg as u32, span);
            self.compile_expr_to(value, value_reg)?;
            let payload = obj as u32 | ((key_reg as u32) << 8) | ((value_reg as u32) << 16);
            self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
            self.free_temps(mark);
            return Ok(());
        }
        let atom = self
            .prop_key_atom(key)?
            .ok_or_else(|| JsError::new(crate::error::ErrorKind::InternalError, "computed key"))?;
        let mark = self.temp_mark();
        let value_reg = match self.try_direct_local(value)? {
            Some(reg) => reg,
            None => {
                let tmp = self.alloc_temp(span)?;
                self.compile_expr_to(value, tmp)?;
                tmp
            }
        };
        let result = if !shorthand && self.atoms.resolve(atom) == Some("__proto__") {
            let scratch = self.alloc_temp(span)?;
            let payload = u32::from(obj) | (u32::from(value_reg) << 8);
            self.emit_ext(ExtOp::SetProto, u16::from(scratch), payload, span);
            Ok(())
        } else {
            self.emit_literal_data(obj, value_reg, atom, span)
        };
        self.free_temps(mark);
        result
    }

    fn emit_method_define(
        &mut self,
        obj: u8,
        key: PropKey,
        kind: MethodKind,
        value_reg: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let PropKey::Computed(key_expr) = key {
            let mark = self.temp_mark();
            let key_reg = self.alloc_temp(span)?;
            self.compile_expr_to(key_expr, key_reg)?;
            let result = if matches!(kind, MethodKind::Get | MethodKind::Set) {
                self.emit_accessor(obj, key_reg, kind, value_reg, true, span)
            } else {
                let kind_bits = computed_property_kind(kind);
                let payload = obj as u32
                    | ((key_reg as u32) << 8)
                    | ((value_reg as u32) << 16)
                    | (kind_bits << 24);
                self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
                Ok(())
            };
            self.free_temps(mark);
            return result;
        }
        let atom = self
            .prop_key_atom(key)?
            .ok_or_else(|| JsError::new(crate::error::ErrorKind::InternalError, "computed key"))?;
        let op = match kind {
            MethodKind::Get => ExtOp::DefineGetter,
            MethodKind::Set => ExtOp::DefineSetter,
            _ => return self.emit_literal_data(obj, value_reg, atom, span),
        };
        let atom_idx = self.chunk_atom_idx(atom)?;
        let payload = obj as u32 | ((value_reg as u32) << 8) | ((atom_idx as u32) << 16);
        self.emit_ext(op, 0, payload, span);
        Ok(())
    }

    pub(crate) fn emit_set_prop_dynamic(
        &mut self,
        obj: u8,
        value_reg: u8,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let key_reg = self.alloc_temp(span)?;
        let text = self.atoms.resolve(atom).unwrap_or("");
        let mut units: SmallVec<[u16; 32]> = SmallVec::new();
        units.extend(text.encode_utf16());
        let value = self.string_const_value(&units);
        self.emit_const_value(key_reg, value, span)?;
        self.emit_abc(Opcode::SetElem, obj, key_reg, value_reg, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_template(
        &mut self,
        dst: u8,
        parts: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let items = self.arena.template_parts(parts);
        if items.is_empty() {
            self.emit_string_units(dst, &[], span)?;
            return Ok(());
        }
        let mut first = true;
        for part in items {
            match part {
                TemplatePart::Quasi(quasi) => {
                    let id = quasi.cooked.unwrap_or(quasi.raw);
                    let units = self.strings.units(id);
                    if first {
                        self.emit_string_units(dst, units, span)?;
                        first = false;
                    } else {
                        let mark = self.temp_mark();
                        let rhs = self.alloc_temp(span)?;
                        self.emit_string_units(rhs, units, span)?;
                        self.emit_abc(Opcode::Add, dst, dst, rhs, span);
                        self.free_temps(mark);
                    }
                }
                TemplatePart::Expr(expr) => {
                    let mark = self.temp_mark();
                    let rhs = self.alloc_temp(span)?;
                    self.compile_expr_to(*expr, rhs)?;
                    if first {
                        self.emit_undefined(dst, span);
                        first = false;
                    }
                    self.emit_abc(Opcode::Add, dst, dst, rhs, span);
                    self.free_temps(mark);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn emit_tagged_template(
        &mut self,
        dst: u8,
        tag: ExprId,
        parts: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let quasi_ids: Vec<(StrId, StrId)> = self
            .arena
            .template_parts(parts)
            .iter()
            .filter_map(|p| match p {
                TemplatePart::Quasi(q) => Some((q.cooked.unwrap_or(q.raw), q.raw)),
                _ => None,
            })
            .collect();
        let exprs: Vec<ExprId> = self
            .arena
            .template_parts(parts)
            .iter()
            .filter_map(|p| match p {
                TemplatePart::Expr(e) => Some(*e),
                _ => None,
            })
            .collect();
        let argc = 1 + exprs.len();
        if !self.temps_fit(2 + argc as u16) {
            return self.emit_large_tagged_template(dst, tag, &quasi_ids, &exprs, span);
        }
        let mark = self.temp_mark();
        let base = self.alloc_temps(2 + argc as u16, span)?;
        let result = self.emit_tagged_inner(base, dst, tag, &quasi_ids, &exprs, span);
        self.free_temps(mark);
        result
    }

    fn emit_large_tagged_template(
        &mut self,
        dst: u8,
        tag: ExprId,
        quasi_ids: &[(StrId, StrId)],
        exprs: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let base = self.alloc_temps(2, span)?;
        self.emit_callee(tag, base, span)?;
        let tpl = self.alloc_temp(span)?;
        self.emit_template_object(tpl, quasi_ids, span)?;
        let holder_mark = self.temp_mark();
        let holder = self.alloc_temp(span)?;
        let start = self.ctx().locals_next + self.ctx().temp_live;
        self.emit_ext(ExtOp::NewArray, u16::from(holder), u32::from(start), span);
        let index = self.alloc_temp(span)?;
        self.emit_number(index, 0.0, span)?;
        self.emit_abc(Opcode::SetElem, holder, index, tpl, span);
        self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
        for &expr in exprs {
            let elem_mark = self.temp_mark();
            let value = self.alloc_temp(span)?;
            self.compile_expr_to(expr, value)?;
            self.emit_abc(Opcode::SetElem, holder, index, value, span);
            self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
            self.free_temps(elem_mark);
        }
        self.free_temps(holder_mark);
        let payload = u32::from(holder) | (1u32 << 8) | (1u32 << 16);
        self.emit_ext(ExtOp::CallSpread, base as u16, payload, span);
        if base != dst {
            self.emit_mov(dst, base, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_string_array(
        &mut self,
        dst: u8,
        items: &[(StrId, StrId)],
        raw: bool,
        span: Span,
    ) -> Result<(), JsError> {
        let count = items.len();
        let used = usize::from(self.ctx().locals_next + self.ctx().temp_live);
        if used + count + 32 <= usize::from(crate::compiler::emit::MAX_LOCAL_REG) {
            let mark = self.temp_mark();
            let base = self.alloc_temps(count as u16, span)?;
            for (i, &(cooked, raw_id)) in items.iter().enumerate() {
                let units = self.strings.units(if raw { raw_id } else { cooked });
                self.emit_string_units(base + i as u8, units, span)?;
            }
            let payload = u32::from(base) | ((count as u32) << 8);
            self.emit_ext(ExtOp::NewArray, u16::from(dst), payload, span);
            self.free_temps(mark);
            return Ok(());
        }
        let mark = self.temp_mark();
        let start = self.ctx().locals_next + self.ctx().temp_live;
        self.emit_ext(ExtOp::NewArray, u16::from(dst), u32::from(start), span);
        let index = self.alloc_temp(span)?;
        self.emit_number(index, 0.0, span)?;
        for &(cooked, raw_id) in items.iter() {
            let elem_mark = self.temp_mark();
            let value = self.alloc_temp(span)?;
            let units = self.strings.units(if raw { raw_id } else { cooked });
            self.emit_string_units(value, units, span)?;
            self.emit_abc(Opcode::SetElem, dst, index, value, span);
            self.emit_abci(Opcode::AddIntImm, index, index, 1, span);
            self.free_temps(elem_mark);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn emit_template_object(
        &mut self,
        template_reg: u8,
        quasi_ids: &[(StrId, StrId)],
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        self.emit_string_array(template_reg, quasi_ids, false, span)?;
        let raw_reg = self.alloc_temp(span)?;
        self.emit_string_array(raw_reg, quasi_ids, true, span)?;
        let key_reg = self.alloc_temp(span)?;
        let raw_atom = self.atoms.intern("raw");
        self.emit_atom_key_const(raw_atom, key_reg, span)?;
        let raw_prop_payload = template_reg as u32
            | ((key_reg as u32) << 8)
            | ((raw_reg as u32) << 16)
            | (COMPUTED_FROZEN_DATA << 24);
        self.emit_ext(ExtOp::DefineComputedProp, 0, raw_prop_payload, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_tagged_inner(
        &mut self,
        base: u8,
        dst: u8,
        tag: ExprId,
        quasi_ids: &[(StrId, StrId)],
        exprs: &[ExprId],
        span: Span,
    ) -> Result<(), JsError> {
        let argc = 1 + exprs.len();
        self.emit_callee(tag, base, span)?;
        let template_reg = base + 2;
        self.emit_template_object(template_reg, quasi_ids, span)?;
        for (i, expr) in exprs.iter().enumerate() {
            self.compile_expr_to(*expr, base + 3 + i as u8)?;
        }
        self.emit_abc(Opcode::Call, base, argc as u8, 0, span);
        self.emit_mov(dst, base, span);
        Ok(())
    }
}

/// Accessor kind encoded in the high payload byte of `ExtOp::DefineComputedProp`.
pub(crate) fn computed_property_kind(kind: MethodKind) -> u32 {
    match kind {
        MethodKind::Get => 1,
        MethodKind::Set => 2,
        _ => 0,
    }
}

/// High payload byte value selecting a non-writable non-enumerable data property.
pub(crate) const COMPUTED_FROZEN_DATA: u32 = 3;

mod fold;
pub(crate) use fold::Folded;
use crate::builtins::number_ops::to_int32;
use fold::{apply_binary_const, const_number, regexp_flag_units};

#[cfg(test)]
mod tests {
    #[test]
    fn computed_accessors_install_descriptors() {
        let src = r#"(() => {
          const sym = Symbol("s"); const k = "key"; let got = 0;
          const o = {
            get [Symbol.iterator]() { return 7; },
            get [k]() { return 1; }, set [k](v) { got = v; },
            get plain() { return 2; }, [sym]: 3
          };
          const iter = Object.getOwnPropertyDescriptor(o, Symbol.iterator);
          const desc = Object.getOwnPropertyDescriptor(o, k);
          const plain = Object.getOwnPropertyDescriptor(o, "plain");
          const data = Object.getOwnPropertyDescriptor(o, sym);
          o.key = 9;
          return [typeof iter.get, iter.get(), iter.enumerable, iter.configurable,
                  typeof desc.get, typeof desc.set, desc.enumerable, desc.configurable,
                  o.key, got, typeof plain.get, data.value, data.writable].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(src).expect("object accessor"),
            "function|7|true|true|function|function|true|true|1|9|function|3|true"
        );
    }

    #[test]
    fn class_computed_accessors_are_non_enumerable() {
        let src = r#"(() => {
          const sym = Symbol("s");
          class C { get [sym]() { return 4; } set [sym](v) { this.v = v; } }
          const d = Object.getOwnPropertyDescriptor(C.prototype, sym);
          const c = new C(); c[sym] = 5;
          return [typeof d.get, typeof d.set, c[sym], c.v, d.enumerable, d.configurable,
                  Object.getOwnPropertyDescriptor(C, sym)].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(src).expect("class accessor"),
            "function|function|4|5|false|true|"
        );
    }
}
