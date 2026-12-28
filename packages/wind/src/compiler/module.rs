// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module root compilation (imports, exports, top-level await).

const MAX_FOLD_DEPTH: u32 = 512;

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

pub(crate) enum ModItem {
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

fn collect_decl_names(
    arena: &AstArena,
    stmt_id: StmtId,
    decls: &mut Vec<(Atom, BindingKind)>,
    functions: &mut Vec<(Atom, FnId, Option<Atom>)>,
) -> Result<(), JsError> {
    if stmt_id.is_none() {
        return Ok(());
    }
    let stmt = arena.stmt(stmt_id);
    match &stmt.kind {
        StmtKind::VarDecl { kind, decls: range } => {
            let binding_kind = match kind {
                VarKind::Var => BindingKind::Var,
                VarKind::Let => BindingKind::Let,
                VarKind::Const | VarKind::Using | VarKind::AwaitUsing => BindingKind::Const,
            };
            for decl in arena.declarators(*range) {
                let mut names = NameList::new();
                pattern_names(arena, decl.pat, &mut names);
                for &(atom, _) in &names {
                    decls.push((atom, binding_kind));
                }
            }
        }
        StmtKind::FunctionDecl { func } => {
            if let Some(name) = arena.functions[func.0 as usize].name {
                decls.push((name, BindingKind::Function));
                functions.push((name, *func, None));
            }
        }
        StmtKind::ClassDecl { class } => {
            if let Some(name) = arena.classes[class.0 as usize].name {
                decls.push((name, BindingKind::Class));
            }
        }
        _ => return collect_nested_var_names(arena, stmt_id, decls),
    }
    Ok(())
}

fn push_var_names(arena: &AstArena, range: Range, decls: &mut Vec<(Atom, BindingKind)>) {
    for decl in arena.declarators(range) {
        let mut names = NameList::new();
        pattern_names(arena, decl.pat, &mut names);
        for &(atom, _) in &names {
            decls.push((atom, BindingKind::Var));
        }
    }
}

#[optimize(size)]
fn collect_nested_var_names(
    arena: &AstArena,
    stmt_id: StmtId,
    decls: &mut Vec<(Atom, BindingKind)>,
) -> Result<(), JsError> {
    if stmt_id.is_none() {
        return Ok(());
    }
    let _guard = crate::nesting::guard()?;
    let node = arena.stmt(stmt_id);
    match &node.kind {
        StmtKind::VarDecl {
            kind: VarKind::Var,
            decls: range,
        } => push_var_names(arena, *range, decls),
        StmtKind::Block { body } => {
            for &inner in arena.stmt_items(*body) {
                collect_nested_var_names(arena, inner, decls)?;
            }
        }
        StmtKind::If {
            consequent,
            alternate,
            ..
        } => {
            let mut consequent = *consequent;
            let mut alternate = *alternate;
            loop {
                collect_nested_var_names(arena, consequent, decls)?;
                if alternate.is_none() {
                    break;
                }
                let (next_consequent, next_alternate) = match &arena.stmt(alternate).kind {
                    StmtKind::If {
                        consequent,
                        alternate,
                        ..
                    } => (*consequent, *alternate),
                    _ => {
                        collect_nested_var_names(arena, alternate, decls)?;
                        break;
                    }
                };
                consequent = next_consequent;
                alternate = next_alternate;
            }
        }
        StmtKind::For {
            init: ForInit::Var(VarKind::Var, range),
            body,
            ..
        } => {
            push_var_names(arena, *range, decls);
            collect_nested_var_names(arena, *body, decls)?;
        }
        StmtKind::For { body, .. }
        | StmtKind::While { body, .. }
        | StmtKind::DoWhile { body, .. }
        | StmtKind::Labeled { body, .. } => {
            collect_nested_var_names(arena, *body, decls)?;
        }
        StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
            if let ForHead::Var(VarKind::Var, range) = left {
                push_var_names(arena, *range, decls);
            }
            collect_nested_var_names(arena, *body, decls)?;
        }
        StmtKind::Try {
            block,
            handler,
            finalizer,
        } => {
            collect_nested_var_names(arena, *block, decls)?;
            if let Some(catch) = handler {
                collect_nested_var_names(arena, catch.body, decls)?;
            }
            collect_nested_var_names(arena, *finalizer, decls)?;
        }
        StmtKind::Switch { cases, .. } => {
            for case in arena.cases(*cases) {
                for &inner in arena.stmt_items(case.consequent) {
                    collect_nested_var_names(arena, inner, decls)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[optimize(size)]
fn collect_module_decls(
    arena: &AstArena,
    program: &Program,
    default_binding: Atom,
    default_name: Atom,
    decls: &mut Vec<(Atom, BindingKind)>,
    functions: &mut Vec<(Atom, FnId, Option<Atom>)>,
) -> Result<(), JsError> {
    for &item_id in program.module_items() {
        match &arena.module_items[item_id.0 as usize] {
            ModuleItem::Import(decl) => {
                for spec in arena.import_specs(decl.specifiers) {
                    let local = match spec {
                        ImportSpecifier::Default(atom)
                        | ImportSpecifier::Namespace(atom)
                        | ImportSpecifier::Named { local: atom, .. } => *atom,
                    };
                    decls.push((local, BindingKind::Const));
                }
            }
            ModuleItem::Stmt(stmt) => {
                collect_decl_names(arena, *stmt, decls, functions)?;
            }
            ModuleItem::Export(decl) => match decl {
                ExportDecl::Declaration(stmt) => {
                    collect_decl_names(arena, *stmt, decls, functions)?;
                }
                ExportDecl::DefaultExpr(_) => {
                    decls.push((default_binding, BindingKind::Let));
                }
                ExportDecl::DefaultFunction(func) => match arena.functions[func.0 as usize].name {
                    Some(name) => {
                        decls.push((name, BindingKind::Function));
                        functions.push((name, *func, None));
                    }
                    None => {
                        decls.push((default_binding, BindingKind::Function));
                        functions.push((default_binding, *func, Some(default_name)));
                    }
                },
                ExportDecl::DefaultClass(class) => {
                    let name = arena.classes[class.0 as usize].name;
                    match name {
                        Some(name) => decls.push((name, BindingKind::Class)),
                        None => decls.push((default_binding, BindingKind::Let)),
                    }
                }
                _ => {}
            },
        }
    }
    Ok(())
}

/// Root bindings of a module with whether each one is a `var`-like global declaration.
pub(crate) fn module_root_bindings(
    program: &Program,
    atoms: &mut crate::atom::AtomTable,
) -> Result<Vec<(Atom, bool)>, crate::error::JsError> {
    let default_binding = atoms.intern("*default*");
    let default_name = atoms.intern("default");
    let (mut decls, mut functions) = (Vec::new(), Vec::new());
    collect_module_decls(
        &program.arena,
        program,
        default_binding,
        default_name,
        &mut decls,
        &mut functions,
    )
    .map_err(JsError::into_inner)?;
    let mut seen = rustc_hash::FxHashSet::default();
    Ok(decls
        .into_iter()
        .filter(|(atom, _)| seen.insert(*atom))
        .map(|(atom, kind)| {
            let is_var = matches!(kind, BindingKind::Var | BindingKind::Function);
            (atom, is_var)
        })
        .collect())
}

impl<'a> Compiler<'a> {
    #[optimize(size)]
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
        self.emit_abx(Opcode::Return, 0, RETURN_UNDEFINED, span);
        Ok(())
    }

    #[optimize(size)]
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

    #[optimize(size)]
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
        collect_module_decls(
            self.arena,
            program,
            default_binding,
            default_name,
            &mut decls,
            &mut functions,
        )?;
        for (atom, kind) in decls {
            if self.local_binding(atom).is_some() {
                continue;
            }
            self.bind_local(atom, kind, 0, 0, false, true)?;
            if part == ModulePart::Body {
                continue;
            }
            let target = self.global_atom(atom);
            let idx = self.chunk_atom_idx(target)?;
            let (op, flag) = match kind {
                BindingKind::Var | BindingKind::Function => (ExtOp::DeclareGlobalVar, 0),
                _ => (ExtOp::DeclareGlobalLex, 0),
            };
            self.emit_ext(op, flag, idx as u32, span);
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
            let target = self.global_atom(atom);
            let idx = self.chunk_atom_idx(target)?;
            self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
            self.free_temps(mark);
        }
        Ok(())
    }

    #[optimize(size)]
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
        let target = self.global_atom(target);
        let idx = self.chunk_atom_idx(target)?;
        self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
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
                let target = self.global_atom(atom);
                let idx = self.chunk_atom_idx(target)?;
                self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
            }
        }
        self.free_temps(mark);
        Ok(true)
    }

    #[optimize(size)]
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
                    collect_decl_names(arena, *id, &mut decls, &mut functions)?;
                }
                ModuleItem::Export(decl) => match decl {
                    ExportDecl::Declaration(id) => {
                        collect_decl_names(arena, *id, &mut decls, &mut functions)?;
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

    #[optimize(size)]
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
        let target = self.global_atom(target);
        let idx = self.chunk_atom_idx(target)?;
        self.emit_ext(ExtOp::SetGlobalIc, tmp as u16, idx as u32, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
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

    #[optimize(size)]
    pub(crate) fn fold_expr(&self, expr: ExprId) -> Option<Folded> {
        self.fold_expr_depth(expr, 0)
    }

    #[optimize(size)]
    fn fold_expr_depth(&self, expr: ExprId, depth: u32) -> Option<Folded> {
        if expr.is_none() || depth > MAX_FOLD_DEPTH {
            return None;
        }
        let node = self.arena.expr(expr);
        match &node.kind {
            ExprKind::Number(n) => Some(Folded::Number(*n)),
            ExprKind::Boolean(b) => Some(Folded::Bool(*b)),
            ExprKind::Null => Some(Folded::Null),
            ExprKind::String(id) => match self.strings.slice(*id) {
                PoolStr::Ascii(bytes) => {
                    if bytes.len() > 4096 {
                        return None;
                    }
                    Some(Folded::Str(bytes.iter().map(|&b| u16::from(b)).collect()))
                }
                PoolStr::Utf16(units) => {
                    if units.len() > 4096 {
                        return None;
                    }
                    Some(Folded::Str(SmallVec::from_slice(units)))
                }
            },
            ExprKind::Paren { inner } => self.fold_expr_depth(*inner, depth + 1),
            ExprKind::Unary { op, arg } => self.fold_unary(*op, *arg, depth),
            ExprKind::Binary { op, left, right } => {
                let a = self.fold_expr_depth(*left, depth + 1)?;
                let b = self.fold_expr_depth(*right, depth + 1)?;
                apply_binary_const(*op, &a, &b)
            }
            _ => None,
        }
    }

    #[optimize(size)]
    fn fold_unary(&self, op: UnaryOp, arg: ExprId, depth: u32) -> Option<Folded> {
        let value = self.fold_expr_depth(arg, depth + 1)?;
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
            UnaryOp::Minus => Folded::Number(-folded_number(&value)?),
            UnaryOp::Plus => Folded::Number(folded_number(&value)?),
            UnaryOp::BitNot => Folded::Number((!to_int32(folded_number(&value)?)) as f64),
            UnaryOp::Delete => Folded::Bool(true),
        })
    }

    #[optimize(size)]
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
        let value = crate::bigint::BigInt::try_parse_bytes(digits.as_bytes(), radix)
            .map_err(|_| {
                JsError::new(
                    crate::error::ErrorKind::RangeError,
                    "Maximum BigInt size exceeded",
                )
            })?
            .unwrap_or_default();
        let handle = self.heap.alloc_bigint(value);
        let packed = Value::from_bigint(handle);
        self.emit_const_value(dst, packed, span)
    }

    #[optimize(size)]
    pub(crate) fn emit_regexp(
        &mut self,
        dst: u8,
        pattern: StrId,
        flags: RegExpFlags,
        span: Span,
    ) -> Result<(), JsError> {
        let pattern_id = self.intern_pool_str(pattern);
        let pat_idx = self.intern_const(Value::from_string(pattern_id))?;
        if let Ok(pat) = u16::try_from(pat_idx) {
            let payload = u32::from(pat) | (u32::from(flags.0) << 16);
            self.emit_ext(ExtOp::NewRegExp, dst as u16, payload, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let pat = self.alloc_temp(span)?;
        self.emit_const_value(pat, Value::from_string(pattern_id), span)?;
        let arg0 = u16::from(dst) | (u16::from(pat) << 8);
        self.emit_ext(ExtOp::NewRegExpRegs, arg0, u32::from(flags.0), span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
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
    #[optimize(size)]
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

    #[optimize(size)]
    pub(crate) fn emit_object_literal(
        &mut self,
        dst: u8,
        props: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let entries = self.arena.prop_items(props);
        // How many properties a spread adds is unknown. Assuming a few keeps the most common
        // copies in one allocation.
        let expected = |id: &PropId| match self.arena.props[id.0 as usize] {
            PropAst::Spread { .. } => 3,
            _ => 1,
        };
        let key_count: usize = entries.iter().map(expected).sum();
        let class = match key_count {
            0 | 3..=4 => 2u16,
            1..=2 => 1,
            5..=6 => 3,
            _ => 4,
        };
        let entries = if let Some((&first_id, rest)) = entries.split_first()
            && let PropAst::Spread { arg } = self.arena.props[first_id.0 as usize]
        {
            let (src, mark) = self.operand_reg(arg)?;
            let arg0 = u16::from(dst) | ((class + 1) << 8);
            self.emit_ext(ExtOp::CopyDataProps, arg0, u32::from(src), span);
            self.free_temps(mark);
            rest
        } else {
            let presize = (9..=0x0FFF).contains(&key_count);
            let count = if presize { key_count as u16 } else { 0 };
            let flag = if presize {
                crate::compiler::bytecode::NEW_OBJECT_PRESIZE
            } else if key_count <= 2 {
                crate::compiler::bytecode::NEW_OBJECT_LEARN
            } else {
                0
            };
            self.emit_abx(Opcode::NewObject, dst, (class << 13) | flag | count, span);
            entries
        };
        for &prop_id in entries {
            self.emit_object_prop(dst, prop_id, span)?;
        }
        Ok(())
    }

    /// Compiles a closure child chunk with a compile-time name, then creates the closure in `dst`.
    #[optimize(size)]
    fn compile_named_closure(
        &mut self,
        func: FnId,
        dst: u8,
        extra_flags: u16,
        name: Option<Atom>,
        span: Span,
    ) -> Result<(), JsError> {
        let parent = self.cur;
        let child = self.compile_child_function(func, parent, extra_flags)?;
        if let Some(atom) = name
            && let Some(chunk) = self.chunks.get_mut(child)
        {
            match &mut chunk.storage {
                ChunkStorage::Resident(body) => body.as_body_mut().name = atom,
                ChunkStorage::Lazy(id) => {
                    if let Some(store) = self.lazy_store.as_mut()
                        && let Some(entry) = store.entry_mut(*id)
                    {
                        entry.set_name(atom);
                    }
                }
                ChunkStorage::Swapped(_) | ChunkStorage::Freed(_) => {}
            }
        }
        let idx = self.push_child_chunk(child)?;
        let source = self.scope_source().unwrap_or(0);
        let payload = u32::from(idx) | (u32::from(source) << 16);
        self.emit_ext(ExtOp::NewClosure, dst as u16, payload, span);
        Ok(())
    }

    #[optimize(size)]
    fn method_name_atom(
        &mut self,
        key: PropKey,
        kind: MethodKind,
    ) -> Result<Option<Atom>, JsError> {
        let Some(atom) = self.pat_key_atom(key)? else {
            return Ok(None);
        };
        let name = match kind {
            MethodKind::Get => format!("get {}", self.atoms.resolve(atom).unwrap_or("")),
            MethodKind::Set => format!("set {}", self.atoms.resolve(atom).unwrap_or("")),
            _ => return Ok(Some(atom)),
        };
        Ok(Some(self.atoms.intern(&name)))
    }

    #[optimize(size)]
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
                let name = self.method_name_atom(*key, *kind)?;
                let func_ast = &self.arena.functions[func.0 as usize];
                let needs_home = func_ast.mentions_super || func_ast.has_direct_eval;
                self.compile_named_closure(*func, value_reg, ChunkFlags::METHOD, name, span)?;
                if needs_home {
                    self.emit_ext(ExtOp::SetHomeObject, value_reg as u16, obj as u32, span);
                }
                let result = self.emit_method_define(obj, *key, *kind, value_reg, span);
                self.free_temps(mark);
                result
            }
            PropAst::Spread { arg } => {
                let (src, mark) = self.operand_reg(*arg)?;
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

    #[optimize(size)]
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
        if let Some(idx) = self.property_atom_idx(atom) {
            let payload = u32::from(obj) | (u32::from(value) << 8) | (u32::from(idx) << 16);
            self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.emit_name_const(atom, key, span)?;
        let payload = u32::from(obj) | (u32::from(key) << 8) | (u32::from(value) << 16);
        self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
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
            if self.is_anonymous_function_definition(value) {
                self.apply_computed_member_name(value_reg, key_reg, MethodKind::Method, span)?;
            }
            let payload = obj as u32 | ((key_reg as u32) << 8) | ((value_reg as u32) << 16);
            self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
            self.free_temps(mark);
            return Ok(());
        }
        let atom = self
            .pat_key_atom(key)?
            .ok_or_else(|| JsError::new(crate::error::ErrorKind::InternalError, "computed key"))?;
        let mark = self.temp_mark();
        let is_proto = !shorthand && self.atoms.resolve(atom) == Some("__proto__");
        let value_reg = if !shorthand && !is_proto && self.is_anonymous_function_definition(value) {
            let id = unwrap_paren(self.arena, value);
            let node = self.arena.expr(id);
            let node_span = node.span;
            let class_kind = match &node.kind {
                ExprKind::Class(class) => Some(*class),
                _ => None,
            };
            let func_kind = match &node.kind {
                ExprKind::Function(func) | ExprKind::Arrow(func) => Some(*func),
                _ => None,
            };
            let tmp = self.alloc_temp(span)?;
            if let Some(class) = class_kind {
                self.compile_named_class_into(class, tmp, Some(atom), node_span)?;
            } else if let Some(func) = func_kind {
                self.compile_named_closure(func, tmp, 0, Some(atom), span)?;
            } else {
                self.compile_expr_to(value, tmp)?;
            }
            tmp
        } else if let Some(reg) = self.try_direct_local(value)? {
            reg
        } else {
            let tmp = self.alloc_temp(span)?;
            self.compile_expr_to(value, tmp)?;
            tmp
        };
        let result = if is_proto {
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

    #[optimize(size)]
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
            self.emit_ext(ExtOp::ToPropertyKey, key_reg as u16, key_reg as u32, span);
            self.apply_computed_member_name(value_reg, key_reg, kind, span)?;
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
            .pat_key_atom(key)?
            .ok_or_else(|| JsError::new(crate::error::ErrorKind::InternalError, "computed key"))?;
        let op = match kind {
            MethodKind::Get => ExtOp::DefineGetter,
            MethodKind::Set => ExtOp::DefineSetter,
            _ => return self.emit_literal_data(obj, value_reg, atom, span),
        };
        if let Some(atom_idx) = self.property_atom_idx(atom) {
            let payload = obj as u32 | ((value_reg as u32) << 8) | ((atom_idx as u32) << 16);
            self.emit_ext(op, 0, payload, span);
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp(span)?;
        self.emit_name_const(atom, key, span)?;
        self.emit_accessor(obj, key, kind, value_reg, true, span)?;
        self.free_temps(mark);
        Ok(())
    }

    #[optimize(size)]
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
}

/// Accessor kind encoded in the high payload byte of `ExtOp::DefineComputedProp`.
#[optimize(size)]
pub(crate) fn computed_property_kind(kind: MethodKind) -> u32 {
    match kind {
        MethodKind::Get => 1,
        MethodKind::Set => 2,
        _ => 0,
    }
}

mod templates;
pub(crate) use crate::compiler::const_fold::Folded;
use crate::builtins::number_ops::to_int32;
use crate::compiler::const_fold::{apply_binary_const, folded_number};

#[cfg(test)]
mod tests;
