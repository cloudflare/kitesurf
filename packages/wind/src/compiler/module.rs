// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module root compilation (imports, exports, top-level await).

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{pattern_names, BindingKind, NameList};
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::parser::ast::*;
use crate::value::Value;

enum ModItem {
    Stmt(StmtId),
    DefaultExpr(ExprId),
    DefaultClass(ClassId, Option<Atom>),
    DefaultFunction,
    Skip,
}

impl<'a> Compiler<'a> {
    pub(crate) fn compile_module_root(&mut self, program: &Program) -> Result<(), JsError> {
        let span = Span::default();
        self.hoist_module(program, span)?;
        let items = self.collect_module_items(program);
        for item in items {
            match item {
                ModItem::Stmt(stmt) => self.compile_stmt(stmt)?,
                ModItem::DefaultExpr(expr) => self.emit_discard_expr(expr)?,
                ModItem::DefaultClass(class, name) => {
                    self.emit_module_class(class, name, span)?;
                }
                ModItem::DefaultFunction | ModItem::Skip => {}
            }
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
                        let name = self.arena.classes[class.0 as usize].name;
                        ModItem::DefaultClass(*class, name)
                    }
                    ExportDecl::Named { .. } | ExportDecl::All { .. } => ModItem::Skip,
                },
            };
            out.push(item);
        }
        out
    }

    fn hoist_module(&mut self, program: &Program, span: Span) -> Result<(), JsError> {
        let mut decls: Vec<(Atom, BindingKind)> = Vec::new();
        let mut functions: Vec<(Atom, FnId)> = Vec::new();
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
                    ExportDecl::DefaultFunction(func) => {
                        if let Some(name) = self.arena.functions[func.0 as usize].name {
                            decls.push((name, BindingKind::Function));
                            functions.push((name, *func));
                        }
                    }
                    ExportDecl::DefaultClass(class) => {
                        if let Some(name) = self.arena.classes[class.0 as usize].name {
                            decls.push((name, BindingKind::Class));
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
            let idx = self.chunk_atom_idx(atom)?;
            let op = match kind {
                BindingKind::Var | BindingKind::Function => ExtOp::DeclareGlobalVar,
                _ => ExtOp::DeclareGlobalLex,
            };
            self.emit_ext(op, 0, idx as u32, span);
        }
        for (atom, func) in functions {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp(span)?;
            self.compile_closure_into(func, tmp, span)?;
            let idx = self.chunk_atom_idx(atom)?;
            self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
            self.free_temps(mark);
        }
        Ok(())
    }

    fn collect_decl_names(
        &self,
        stmt_id: StmtId,
        decls: &mut Vec<(Atom, BindingKind)>,
        functions: &mut Vec<(Atom, FnId)>,
    ) {
        let stmt = self.arena.stmt(stmt_id);
        match &stmt.kind {
            StmtKind::VarDecl { kind, decls: range } => {
                let binding_kind = match kind {
                    VarKind::Var => BindingKind::Var,
                    VarKind::Let => BindingKind::Let,
                    VarKind::Const => BindingKind::Const,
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
                    functions.push((name, *func));
                }
            }
            StmtKind::ClassDecl { class } => {
                if let Some(name) = self.arena.classes[class.0 as usize].name {
                    decls.push((name, BindingKind::Class));
                }
            }
            _ => {}
        }
    }

    fn emit_module_class(
        &mut self,
        class: ClassId,
        name: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.compile_class_into(class, tmp, span)?;
        if let Some(atom) = name {
            let idx = self.chunk_atom_idx(atom)?;
            self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
        }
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
        if let Err(err) = self.prepare_array_window(items, span) {
            self.free_temps(mark);
            return Err(err);
        }
        let start = (self.ctx().locals_next + mark) as u8;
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

    fn prepare_array_window(&mut self, items: &[ArrayElem], span: Span) -> Result<(), JsError> {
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
        Ok(())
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
            PropAst::Init { key, value, .. } => {
                self.emit_define_prop_value(obj, *key, *value, span)
            }
            PropAst::Method { key, kind, func } => {
                let mark = self.temp_mark();
                let value_reg = self.alloc_temp(span)?;
                self.compile_closure_into(*func, value_reg, span)?;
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
                let ic = self.ic_slot(*name);
                let result = match ic {
                    Some(slot) => {
                        self.emit_abc(Opcode::SetPropIc, obj, value_reg, slot, span);
                        Ok(())
                    }
                    None => self.emit_set_prop_dynamic(obj, value_reg, *name, span),
                };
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
            PropKey::Number(n) => Some(self.atoms.intern(&format!("{}", n))),
            PropKey::Computed(_) => None,
        })
    }

    fn emit_define_prop_value(
        &mut self,
        obj: u8,
        key: PropKey,
        value: ExprId,
        span: Span,
    ) -> Result<(), JsError> {
        if let PropKey::Computed(key_expr) = key {
            let mark = self.temp_mark();
            let key_reg = self.alloc_temp(span)?;
            let value_reg = self.alloc_temp(span)?;
            self.compile_expr_to(key_expr, key_reg)?;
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
        let result = match self.ic_slot(atom) {
            Some(slot) => {
                self.emit_abc(Opcode::SetPropIc, obj, value_reg, slot, span);
                Ok(())
            }
            None => self.emit_set_prop_dynamic(obj, value_reg, atom, span),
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
            let kind_bits = computed_property_kind(kind);
            let payload = obj as u32
                | ((key_reg as u32) << 8)
                | ((value_reg as u32) << 16)
                | (kind_bits << 24);
            self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
            self.free_temps(mark);
            return Ok(());
        }
        let atom = self
            .prop_key_atom(key)?
            .ok_or_else(|| JsError::new(crate::error::ErrorKind::InternalError, "computed key"))?;
        let atom_idx = self.chunk_atom_idx(atom)?;
        let payload = obj as u32 | ((value_reg as u32) << 8) | ((atom_idx as u32) << 16);
        if (kind == MethodKind::Method || kind == MethodKind::Constructor)
            && let Some(slot) = self.ic_slot(atom)
        {
            self.emit_abc(Opcode::SetPropIc, obj, value_reg, slot, span);
            return Ok(());
        }
        let op = match kind {
            MethodKind::Get => ExtOp::DefineGetter,
            MethodKind::Set => ExtOp::DefineSetter,
            _ => ExtOp::DefineDataProp,
        };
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
        let mark = self.temp_mark();
        let base = self.alloc_temps(2 + argc as u16, span)?;
        let result = self.emit_tagged_inner(base, dst, tag, &quasi_ids, &exprs, span);
        self.free_temps(mark);
        result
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
        self.compile_expr_to(tag, base)?;
        self.emit_undefined(base + 1, span);
        let template_reg = base + 2;
        let mark = self.temp_mark();
        let quasi_count = quasi_ids.len();
        let quasi_base = self.alloc_temps(quasi_count as u16, span)?;
        for (i, &(cooked, _)) in quasi_ids.iter().enumerate() {
            let units = self.strings.units(cooked);
            self.emit_string_units(quasi_base + i as u8, units, span)?;
        }
        let template_payload = quasi_base as u32 | ((quasi_count as u32) << 8);
        self.emit_ext(ExtOp::NewArray, template_reg as u16, template_payload, span);
        let raw_base = self.alloc_temps(quasi_count as u16, span)?;
        for (i, &(_, raw)) in quasi_ids.iter().enumerate() {
            let units = self.strings.units(raw);
            self.emit_string_units(raw_base + i as u8, units, span)?;
        }
        let raw_reg = self.alloc_temp(span)?;
        let raw_payload = raw_base as u32 | ((quasi_count as u32) << 8);
        self.emit_ext(ExtOp::NewArray, raw_reg as u16, raw_payload, span);
        let key_reg = self.alloc_temp(span)?;
        let raw_atom = self.atoms.intern("raw");
        self.emit_atom_key_const(raw_atom, key_reg, span)?;
        let raw_prop_payload = template_reg as u32
            | ((key_reg as u32) << 8)
            | ((raw_reg as u32) << 16)
            | (COMPUTED_FROZEN_DATA << 24);
        self.emit_ext(ExtOp::DefineComputedProp, 0, raw_prop_payload, span);
        self.free_temps(mark);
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

pub(crate) enum Folded {
    Number(f64),
    Bool(bool),
    Null,
    Undefined,
    Str(SmallVec<[u16; 16]>),
}

fn to_int32(number: f64) -> i32 {
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    let truncated = number.trunc();
    let wrapped = truncated.rem_euclid(4294967296.0);
    wrapped as u32 as i32
}

fn const_number(value: &Folded) -> Option<f64> {
    match value {
        Folded::Number(n) => Some(*n),
        Folded::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Folded::Null => Some(0.0),
        Folded::Undefined => Some(f64::NAN),
        Folded::Str(_) => None,
    }
}

pub(crate) fn folded_number_i8(value: &Folded) -> Option<i8> {
    let Folded::Number(n) = value else {
        return None;
    };
    if n.fract() != 0.0 || *n < i8::MIN as f64 || *n > i8::MAX as f64 {
        return None;
    }
    Some(*n as i8)
}

fn apply_binary_const(op: BinaryOp, left: &Folded, right: &Folded) -> Option<Folded> {
    use BinaryOp::*;
    if let (Folded::Str(a), Folded::Str(b)) = (left, right) {
        return match op {
            Add => {
                let mut out = a.clone();
                out.extend_from_slice(b);
                Some(Folded::Str(out))
            }
            StrictEq => Some(Folded::Bool(a == b)),
            StrictNeq => Some(Folded::Bool(a != b)),
            Lt => Some(Folded::Bool(a < b)),
            Le => Some(Folded::Bool(a <= b)),
            Gt => Some(Folded::Bool(a > b)),
            Ge => Some(Folded::Bool(a >= b)),
            _ => None,
        };
    }
    let (Some(a), Some(b)) = (const_number(left), const_number(right)) else {
        return None;
    };
    let value = match op {
        Add => a + b,
        Sub => a - b,
        Mul => a * b,
        Div => a / b,
        Mod => a % b,
        Exp => a.powf(b),
        Shl => (to_int32(a).wrapping_shl(to_int32(b) as u32 & 31)) as f64,
        Shr => (to_int32(a).wrapping_shr(to_int32(b) as u32 & 31)) as f64,
        Ushr => ((to_int32(a) as u32).wrapping_shr(to_int32(b) as u32 & 31)) as f64,
        BitAnd => (to_int32(a) & to_int32(b)) as f64,
        BitOr => (to_int32(a) | to_int32(b)) as f64,
        BitXor => (to_int32(a) ^ to_int32(b)) as f64,
        StrictEq | Eq => return Some(Folded::Bool(a == b)),
        StrictNeq | Neq => return Some(Folded::Bool(a != b)),
        Lt => return Some(Folded::Bool(a < b)),
        Le => return Some(Folded::Bool(a <= b)),
        Gt => return Some(Folded::Bool(a > b)),
        Ge => return Some(Folded::Bool(a >= b)),
        In | Instanceof => return None,
    };
    Some(Folded::Number(value))
}

fn regexp_flag_units(flags: RegExpFlags) -> SmallVec<[u16; 8]> {
    let mut out = SmallVec::new();
    let table = [
        (RegExpFlags::HAS_INDICES, u16::from(b'd')),
        (RegExpFlags::GLOBAL, u16::from(b'g')),
        (RegExpFlags::IGNORE_CASE, u16::from(b'i')),
        (RegExpFlags::MULTILINE, u16::from(b'm')),
        (RegExpFlags::DOT_ALL, u16::from(b's')),
        (RegExpFlags::UNICODE, u16::from(b'u')),
        (RegExpFlags::UNICODE_SETS, u16::from(b'v')),
        (RegExpFlags::STICKY, u16::from(b'y')),
    ];
    for (bit, ch) in table {
        if flags.0 & bit != 0 {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).expect("eval")
    }

    #[test]
    fn computed_object_accessors_and_proto_key_define_own_data() {
        let computed = r#"(() => {
          const key = "v";
          const o = { [key]: 3, get [key + "2"]() { return this[key] * 2; } };
          const p = {
            _v: 0,
            set [key](value) { this._v = value; },
            get [key]() { return this._v; },
          };
          p.v = 5;
          return [o.v, o.v2, p.v].join();
        })()"#;
        assert_eq!(eval(computed), "3,6,5");
        assert_eq!(
            eval(r#"Object.keys({ ["__proto__"]: null }).join()"#),
            "__proto__"
        );
    }

    #[test]
    fn tagged_template_exposes_raw_strings() {
        let source = r#"(() => {
          function tag(s) {
            const d = Object.getOwnPropertyDescriptor(s, "raw");
            return [s.raw[0], s[0].length, d.enumerable, d.writable, d.configurable].join("|");
          }
          return tag`a\nb`;
        })()"#;
        assert_eq!(eval(source), "a\\nb|3|false|false|false");
    }

    #[test]
    fn for_loop_let_binding_is_fresh_per_iteration() {
        let source = r#"(() => {
          const fns = [];
          for (let i = 0; i < 3; i++) fns.push(() => i);
          return fns.map((f) => f()).join();
        })()"#;
        assert_eq!(eval(source), "0,1,2");
        let fallback = r#"(() => {
          const fns = [];
          try {
            for (let i = 0; i < 3; i++) fns.push(() => i);
          } catch (e) {}
          return fns.map((f) => f()).join();
        })()"#;
        assert_eq!(eval(fallback), "0,1,2");
    }

    #[test]
    fn spread_calls_flatten_arguments_and_keep_receiver() {
        let source = r#"(() => {
          const o = { x: 5, m(...a) { return this.x + a.length; } };
          return [Math.max(...[1, 3, 2]), o.m(...[1, 2])].join();
        })()"#;
        assert_eq!(eval(source), "3,7");
    }

    #[test]
    fn invalid_regex_literal_throws_syntax_error() {
        let error = crate::eval_fresh("/(").expect_err("invalid regex");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        assert_eq!(eval("(/a/g).source"), "a");
    }

    #[test]
    fn bigint_bit_not_and_zero_shift_follow_ecma() {
        let result = eval("String([~0n, ~(-1n), 1n << 0n, 1n >> 128n])");
        assert_eq!(result, "-1,0,1,0");
    }
}
