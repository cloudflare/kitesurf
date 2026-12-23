// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Post-parse early errors: cover initializers, private names, declarations.

mod flat;

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::{SmallVec, smallvec};

use super::super::ast::{
    ArrayElem, AstArena, ClassAst, ClassElementAst, ClassId, ExportDecl, ExprId, ExprKind, FnId,
    ForHead, ForInit, FunctionAst, ImportSpecifier, MemberProp, ModuleItem, PatId, PatKind,
    PatProp, Program, PropAst, PropKey, Range, StmtId, StmtKind, TemplatePart, VarKind,
};
use crate::atom::{Atom, AtomTable};
use crate::parser::messages::{redeclared, undeclared_private};
use crate::parser::PError as JsError;
use crate::error::Span;

struct Validator<'a> {
    arena: &'a AstArena,
    atoms: &'a AtomTable,
    private_scopes: Vec<SmallVec<[Atom; 8]>>,
    strict: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScopeKind {
    TopLevel,
    Block,
    Module,
}

#[derive(Clone, Copy)]
struct LexName {
    atom: Atom,
    span: Span,
    is_function: bool,
    duplicate_ok: bool,
}

/// How many names of a scope are compared one by one. Most scopes have few names, and a table
/// would allocate for each of them.
const FEW_NAMES: usize = 16;

/// Runs all post-parse early-error validations over a parsed program. Most programs contain no
/// expression that can be an early error, which the parser tells with `check_expressions`.
pub(crate) fn validate_program(
    program: &Program,
    atoms: &AtomTable,
    eval_privates: &[Atom],
    check_expressions: bool,
) -> Result<(), JsError> {
    let arena = &program.arena;
    let mut private_scopes = Vec::new();
    if !eval_privates.is_empty() {
        private_scopes.push(eval_privates.iter().copied().collect());
    }
    let mut validator = Validator {
        arena,
        atoms,
        private_scopes,
        strict: program.strict,
    };
    if program.is_module {
        validator.validate_module(program.module_body, check_expressions)?;
    } else {
        let stmts = arena.stmt_items(program.body);
        let (kind, strict) = (ScopeKind::TopLevel, program.strict);
        check_scope_list(arena, atoms, stmts, Range::EMPTY, &[], strict, kind)?;
        if !check_expressions && validator.check_lists().is_ok() {
            return Ok(());
        }
        for &stmt in stmts {
            validator.visit_stmt(stmt)?;
        }
    }
    Ok(())
}

fn collect_pat_names(arena: &AstArena, pat: PatId, out: &mut SmallVec<[Atom; 8]>) {
    if pat.is_none() {
        return;
    }
    let node = arena.pat(pat);
    match &node.kind {
        PatKind::Ident(atom) => out.push(*atom),
        PatKind::Array { elems } => {
            for &elem in arena.pat_items(*elems) {
                collect_pat_names(arena, elem, out);
            }
        }
        PatKind::Object { props } => {
            for prop in arena.pat_props(*props) {
                match prop {
                    PatProp::KeyValue { value, .. } => collect_pat_names(arena, *value, out),
                    PatProp::Shorthand { name, .. } => out.push(*name),
                    PatProp::Rest(rest) => collect_pat_names(arena, *rest, out),
                }
            }
        }
        PatKind::Default { pat: inner, .. } | PatKind::Rest(inner) => {
            collect_pat_names(arena, *inner, out);
        }
    }
}

fn collect_declarator_names(arena: &AstArena, decls: Range, out: &mut SmallVec<[Atom; 8]>) {
    for decl in arena.declarators(decls) {
        collect_pat_names(arena, decl.pat, out);
    }
}

fn collect_pat_names_span(
    arena: &AstArena,
    pat: PatId,
    span: Span,
    out: &mut SmallVec<[(Atom, Span); 8]>,
) {
    if pat.is_none() {
        return;
    }
    let node = arena.pat(pat);
    match &node.kind {
        PatKind::Ident(atom) => out.push((*atom, span)),
        PatKind::Array { elems } => {
            for &elem in arena.pat_items(*elems) {
                collect_pat_names_span(arena, elem, span, out);
            }
        }
        PatKind::Object { props } => {
            for prop in arena.pat_props(*props) {
                match prop {
                    PatProp::KeyValue { value, .. } => {
                        collect_pat_names_span(arena, *value, span, out);
                    }
                    PatProp::Shorthand { name, .. } => out.push((*name, span)),
                    PatProp::Rest(rest) => collect_pat_names_span(arena, *rest, span, out),
                }
            }
        }
        PatKind::Default { pat: inner, .. } | PatKind::Rest(inner) => {
            collect_pat_names_span(arena, *inner, span, out);
        }
    }
}

fn collect_direct_lexical(arena: &AstArena, stmts: &[StmtId], out: &mut SmallVec<[LexName; 8]>) {
    let mut names: SmallVec<[(Atom, Span); 8]> = SmallVec::new();
    for &stmt in stmts {
        let node = arena.stmt(stmt);
        match &node.kind {
            StmtKind::VarDecl { kind, decls } if *kind != VarKind::Var => {
                names.clear();
                for decl in arena.declarators(*decls) {
                    collect_pat_names_span(arena, decl.pat, node.span, &mut names);
                }
                for &(atom, span) in &names {
                    out.push(LexName {
                        atom,
                        span,
                        is_function: false,
                        duplicate_ok: false,
                    });
                }
            }
            StmtKind::ClassDecl { class } => {
                if let Some(atom) = arena.classes[class.0 as usize].name {
                    out.push(LexName {
                        atom,
                        span: node.span,
                        is_function: false,
                        duplicate_ok: false,
                    });
                }
            }
            StmtKind::FunctionDecl { func } => {
                let function = &arena.functions[func.0 as usize];
                if let Some(atom) = function.name {
                    out.push(LexName {
                        atom,
                        span: node.span,
                        is_function: true,
                        duplicate_ok: !function.is_async && !function.is_generator,
                    });
                }
            }
            _ => {}
        }
    }
}

fn collect_var_stmt(
    arena: &AstArena,
    stmt: StmtId,
    out: &mut SmallVec<[Atom; 8]>,
) -> Result<(), JsError> {
    let _guard = crate::nesting::guard()?;
    let node = arena.stmt(stmt);
    match &node.kind {
        StmtKind::VarDecl { kind, decls } if *kind == VarKind::Var => {
            collect_declarator_names(arena, *decls, out);
        }
        StmtKind::Block { body } => collect_var_range(arena, *body, out)?,
        StmtKind::If {
            consequent,
            alternate,
            ..
        } => {
            let mut consequent = *consequent;
            let mut alternate = *alternate;
            loop {
                collect_var_stmt(arena, consequent, out)?;
                if alternate.is_none() {
                    break;
                }
                let StmtKind::If {
                    consequent: next_consequent,
                    alternate: next_alternate,
                    ..
                } = arena.stmt(alternate).kind
                else {
                    collect_var_stmt(arena, alternate, out)?;
                    break;
                };
                consequent = next_consequent;
                alternate = next_alternate;
            }
        }
        StmtKind::For { init, body, .. } => {
            if let ForInit::Var(VarKind::Var, decls) = init {
                collect_declarator_names(arena, *decls, out);
            }
            collect_var_stmt(arena, *body, out)?;
        }
        StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
            if let ForHead::Var(VarKind::Var, decls) = left {
                collect_declarator_names(arena, *decls, out);
            }
            collect_var_stmt(arena, *body, out)?;
        }
        StmtKind::While { body, .. }
        | StmtKind::DoWhile { body, .. }
        | StmtKind::With { body, .. } => collect_var_stmt(arena, *body, out)?,
        StmtKind::Labeled { body, .. } => {
            let mut cur = *body;
            loop {
                let StmtKind::Labeled { body, .. } = arena.stmt(cur).kind else {
                    collect_var_stmt(arena, cur, out)?;
                    break;
                };
                cur = body;
            }
        }
        StmtKind::Switch { cases, .. } => {
            for case in arena.cases(*cases) {
                collect_var_range(arena, case.consequent, out)?;
            }
        }
        StmtKind::Try {
            block,
            handler,
            finalizer,
        } => {
            collect_var_stmt(arena, *block, out)?;
            if let Some(clause) = handler {
                collect_var_stmt(arena, clause.body, out)?;
            }
            if !finalizer.is_none() {
                collect_var_stmt(arena, *finalizer, out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn collect_var_range(
    arena: &AstArena,
    range: Range,
    out: &mut SmallVec<[Atom; 8]>,
) -> Result<(), JsError> {
    for &stmt in arena.stmt_items(range) {
        collect_var_stmt(arena, stmt, out)?;
    }
    Ok(())
}

fn check_scope_list(
    arena: &AstArena,
    atoms: &AtomTable,
    stmts: &[StmtId],
    params: Range,
    extra_lexical: &[(Atom, Span)],
    strict: bool,
    kind: ScopeKind,
) -> Result<(), JsError> {
    let mut lexical: SmallVec<[LexName; 8]> = SmallVec::new();
    collect_direct_lexical(arena, stmts, &mut lexical);
    if kind == ScopeKind::TopLevel {
        lexical.retain(|entry| !entry.is_function);
    }
    for &(atom, span) in extra_lexical {
        lexical.push(LexName {
            atom,
            span,
            is_function: false,
            duplicate_ok: false,
        });
    }
    if lexical.is_empty() {
        return Ok(());
    }
    let mut param_names: SmallVec<[Atom; 8]> = SmallVec::new();
    for &param in arena.pat_items(params) {
        collect_pat_names(arena, param, &mut param_names);
    }
    let mut table: FxHashMap<Atom, bool> = FxHashMap::default();
    for (index, entry) in lexical.iter().enumerate() {
        let previous = if lexical.len() > FEW_NAMES {
            table.insert(entry.atom, entry.duplicate_ok)
        } else {
            let mut same = lexical[..index].iter().rev();
            same.find(|other| other.atom == entry.atom)
                .map(|other| other.duplicate_ok)
        };
        let allowed = previous.is_none_or(|ok| ok && entry.duplicate_ok && !strict);
        if !allowed || param_names.contains(&entry.atom) {
            return Err(redeclared(atoms, entry.atom, entry.span));
        }
    }
    let mut vars: SmallVec<[Atom; 8]> = SmallVec::new();
    for &stmt in stmts {
        if kind == ScopeKind::TopLevel
            && let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind
        {
            if let Some(atom) = arena.functions[func.0 as usize].name {
                vars.push(atom);
            }
            continue;
        }
        collect_var_stmt(arena, stmt, &mut vars)?;
    }
    let many = vars.len() > FEW_NAMES && lexical.len() > 1;
    let table: FxHashSet<Atom> = vars.iter().copied().filter(|_| many).collect();
    for entry in &lexical {
        if table.contains(&entry.atom) || (!many && vars.contains(&entry.atom)) {
            return Err(redeclared(atoms, entry.atom, entry.span));
        }
    }
    Ok(())
}

impl Validator<'_> {
    fn validate_module(
        &mut self,
        module_body: Range,
        check_expressions: bool,
    ) -> Result<(), JsError> {
        let items = self.arena.module_item_ids(module_body);
        let mut import_names: SmallVec<[(Atom, Span); 8]> = SmallVec::new();
        let mut stmts: SmallVec<[StmtId; 16]> = SmallVec::new();
        for &item_id in items {
            let item = &self.arena.module_items[item_id.0 as usize];
            match item {
                ModuleItem::Import(import) => {
                    self.collect_import_names(import.specifiers, import.span, &mut import_names);
                }
                ModuleItem::Stmt(stmt) => stmts.push(*stmt),
                ModuleItem::Export(ExportDecl::Declaration(stmt)) => stmts.push(*stmt),
                ModuleItem::Export(_) => {}
            }
        }
        check_scope_list(
            self.arena,
            self.atoms,
            &stmts,
            Range::EMPTY,
            &import_names,
            true,
            ScopeKind::Module,
        )?;
        if !check_expressions && self.check_lists().is_ok() {
            return Ok(());
        }
        for &item_id in items {
            let item = &self.arena.module_items[item_id.0 as usize];
            match item {
                ModuleItem::Stmt(stmt) => self.visit_stmt(*stmt)?,
                ModuleItem::Import(import) => {
                    let _ = import;
                }
                ModuleItem::Export(decl) => self.visit_export(decl)?,
            }
        }
        Ok(())
    }

    fn collect_import_names(
        &self,
        specifiers: Range,
        span: Span,
        out: &mut SmallVec<[(Atom, Span); 8]>,
    ) {
        for spec in self.arena.import_specs(specifiers) {
            let atom = match spec {
                ImportSpecifier::Default(atom)
                | ImportSpecifier::Namespace(atom)
                | ImportSpecifier::Named { local: atom, .. } => *atom,
            };
            out.push((atom, span));
        }
    }

    fn visit_export(&mut self, decl: &ExportDecl) -> Result<(), JsError> {
        match decl {
            ExportDecl::Declaration(stmt) => self.visit_stmt(*stmt),
            ExportDecl::DefaultExpr(expr) => self.visit_expr(*expr, false),
            ExportDecl::DefaultFunction(func) => self.visit_function(*func),
            ExportDecl::DefaultClass(class) => self.visit_class(*class),
            ExportDecl::Named { .. } | ExportDecl::All { .. } => Ok(()),
        }
    }

    fn visit_stmt_list(&mut self, range: Range, kind: ScopeKind) -> Result<(), JsError> {
        let stmts = self.arena.stmt_items(range);
        let (none, strict) = (Range::EMPTY, self.strict);
        check_scope_list(self.arena, self.atoms, stmts, none, &[], strict, kind)?;
        for &stmt in stmts {
            self.visit_stmt(stmt)?;
        }
        Ok(())
    }

    fn visit_stmt(&mut self, stmt: StmtId) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        let node = self.arena.stmt(stmt);
        match &node.kind {
            StmtKind::Block { body } => self.visit_stmt_list(*body, ScopeKind::Block),
            StmtKind::Empty
            | StmtKind::Break { .. }
            | StmtKind::Continue { .. }
            | StmtKind::Debugger => Ok(()),
            StmtKind::Expr { expr } => self.visit_expr(*expr, false),
            StmtKind::VarDecl { decls, .. } => self.visit_declarators(*decls),
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                let mut test = *test;
                let mut consequent = *consequent;
                let mut alternate = *alternate;
                loop {
                    self.visit_expr(test, false)?;
                    self.visit_stmt(consequent)?;
                    if alternate.is_none() {
                        return Ok(());
                    }
                    let StmtKind::If {
                        test: next_test,
                        consequent: next_consequent,
                        alternate: next_alternate,
                    } = self.arena.stmt(alternate).kind
                    else {
                        return self.visit_stmt(alternate);
                    };
                    test = next_test;
                    consequent = next_consequent;
                    alternate = next_alternate;
                }
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                self.visit_for_init(init)?;
                if !test.is_none() {
                    self.visit_expr(*test, false)?;
                }
                if !update.is_none() {
                    self.visit_expr(*update, false)?;
                }
                self.visit_stmt(*body)?;
                self.check_for_lexical_conflicts(init, *body)
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                self.visit_for_head(left)?;
                self.visit_expr(*right, false)?;
                self.visit_stmt(*body)?;
                self.check_for_head_conflicts(left, *body)
            }
            StmtKind::While { test, body } => {
                self.visit_expr(*test, false)?;
                self.visit_stmt(*body)
            }
            StmtKind::DoWhile { body, test } => {
                self.visit_stmt(*body)?;
                self.visit_expr(*test, false)
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.visit_expr(*discriminant, false)?;
                let mut all: SmallVec<[StmtId; 16]> = SmallVec::new();
                for case in self.arena.cases(*cases) {
                    if !case.test.is_none() {
                        self.visit_expr(case.test, false)?;
                    }
                    for &stmt in self.arena.stmt_items(case.consequent) {
                        all.push(stmt);
                    }
                }
                let (none, kind) = (Range::EMPTY, ScopeKind::Block);
                check_scope_list(self.arena, self.atoms, &all, none, &[], self.strict, kind)?;
                for &stmt in &all {
                    self.visit_stmt(stmt)?;
                }
                Ok(())
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.visit_stmt(*block)?;
                if let Some(clause) = handler {
                    self.visit_catch(clause.param, clause.body)?;
                }
                if !finalizer.is_none() {
                    self.visit_stmt(*finalizer)?;
                }
                Ok(())
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } if !arg.is_none() => {
                self.visit_expr(*arg, false)
            }
            StmtKind::Throw { .. } | StmtKind::Return { .. } => Ok(()),
            StmtKind::With { object, body } => {
                self.visit_expr(*object, false)?;
                self.visit_stmt(*body)
            }
            StmtKind::Labeled { body, .. } => {
                let mut cur = *body;
                loop {
                    let StmtKind::Labeled { body, .. } = self.arena.stmt(cur).kind else {
                        return self.visit_stmt(cur);
                    };
                    cur = body;
                }
            }
            StmtKind::FunctionDecl { func } => self.visit_function(*func),
            StmtKind::ClassDecl { class } => self.visit_class(*class),
        }
    }

    fn check_for_lexical_conflicts(&self, init: &ForInit, body: StmtId) -> Result<(), JsError> {
        let ForInit::Var(kind, decls) = init else {
            return Ok(());
        };
        if *kind == VarKind::Var {
            return Ok(());
        }
        self.check_lexical_names_conflict(*kind, *decls, body)
    }

    fn check_for_head_conflicts(&self, head: &ForHead, body: StmtId) -> Result<(), JsError> {
        let ForHead::Var(kind, decls) = head else {
            return Ok(());
        };
        if *kind == VarKind::Var {
            return Ok(());
        }
        self.check_lexical_names_conflict(*kind, *decls, body)
    }

    fn check_lexical_names_conflict(
        &self,
        kind: VarKind,
        decls: Range,
        body: StmtId,
    ) -> Result<(), JsError> {
        let _ = kind;
        let mut lexical: SmallVec<[Atom; 8]> = SmallVec::new();
        collect_declarator_names(self.arena, decls, &mut lexical);
        let mut vars: SmallVec<[Atom; 8]> = SmallVec::new();
        collect_var_stmt(self.arena, body, &mut vars)?;
        for atom in lexical {
            if vars.contains(&atom) {
                return Err(redeclared(self.atoms, atom, self.arena.stmt(body).span));
            }
        }
        Ok(())
    }

    fn catch_names(&self, param: PatId) -> Result<SmallVec<[Atom; 8]>, JsError> {
        let mut names: SmallVec<[Atom; 8]> = SmallVec::new();
        collect_pat_names(self.arena, param, &mut names);
        for (index, atom) in names.iter().enumerate() {
            if names[..index].contains(atom) {
                return Err(redeclared(self.atoms, *atom, self.arena.pat(param).span));
            }
        }
        Ok(names)
    }

    fn check_catch_body(&self, param: PatId, names: &[Atom], body: StmtId) -> Result<(), JsError> {
        if names.is_empty() {
            return Ok(());
        }
        let simple = matches!(self.arena.pat(param).kind, PatKind::Ident(_));
        let mut vars: SmallVec<[Atom; 8]> = SmallVec::new();
        if !simple {
            collect_var_stmt(self.arena, body, &mut vars)?;
        }
        // Annex B lets a `var` in the block have the name of a plain parameter, which old pages
        // do. The names of a pattern are not part of that exception.
        if names.iter().any(|name| vars.contains(name)) {
            return Err(JsError::syntax(
                "Identifier has already been declared",
                self.arena.pat(param).span,
            ));
        }
        if let StmtKind::Block { body: stmts } = &self.arena.stmt(body).kind {
            let mut lexical: SmallVec<[LexName; 8]> = SmallVec::new();
            collect_direct_lexical(self.arena, self.arena.stmt_items(*stmts), &mut lexical);
            for entry in &lexical {
                if names.contains(&entry.atom) {
                    return Err(redeclared(self.atoms, entry.atom, entry.span));
                }
            }
        }
        Ok(())
    }

    fn visit_catch(&mut self, param: PatId, body: StmtId) -> Result<(), JsError> {
        let names = self.catch_names(param)?;
        self.visit_pat_defaults(param)?;
        self.check_catch_body(param, &names, body)?;
        self.visit_stmt(body)
    }

    fn visit_for_init(&mut self, init: &ForInit) -> Result<(), JsError> {
        match init {
            ForInit::None => Ok(()),
            ForInit::Expr(expr) => self.visit_expr(*expr, false),
            ForInit::Var(_, decls) => self.visit_declarators(*decls),
        }
    }

    fn visit_for_head(&mut self, head: &ForHead) -> Result<(), JsError> {
        match head {
            ForHead::Var(_, decls) => self.visit_declarators(*decls),
            ForHead::Expr(expr) => self.visit_expr(*expr, true),
        }
    }

    fn visit_declarators(&mut self, decls: Range) -> Result<(), JsError> {
        for decl in self.arena.declarators(decls) {
            self.visit_pat_defaults(decl.pat)?;
            if !decl.init.is_none() {
                self.visit_expr(decl.init, false)?;
            }
        }
        Ok(())
    }

    fn visit_pat_defaults(&mut self, pat: PatId) -> Result<(), JsError> {
        if pat.is_none() {
            return Ok(());
        }
        let _guard = crate::nesting::guard()?;
        let node = self.arena.pat(pat);
        match &node.kind {
            PatKind::Ident(_) => Ok(()),
            PatKind::Array { elems } => {
                for &elem in self.arena.pat_items(*elems) {
                    self.visit_pat_defaults(elem)?;
                }
                Ok(())
            }
            PatKind::Object { props } => {
                for prop in self.arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            if let PropKey::Computed(expr) = key {
                                self.visit_expr(*expr, false)?;
                            }
                            self.visit_pat_defaults(*value)?;
                        }
                        PatProp::Shorthand { init, .. } => {
                            if !init.is_none() {
                                self.visit_expr(*init, false)?;
                            }
                        }
                        PatProp::Rest(inner) => self.visit_pat_defaults(*inner)?,
                    }
                }
                Ok(())
            }
            PatKind::Default { pat: inner, init } => {
                self.visit_pat_defaults(*inner)?;
                self.visit_expr(*init, false)
            }
            PatKind::Rest(inner) => self.visit_pat_defaults(*inner),
        }
    }

    fn visit_function(&mut self, id: FnId) -> Result<(), JsError> {
        let func: &FunctionAst = &self.arena.functions[id.0 as usize];
        let (params_range, body, expr_body, func_strict) =
            (func.params, func.body, func.expr_body, func.strict);
        let saved_strict = self.strict;
        self.strict = func_strict;
        let result = (|| -> Result<(), JsError> {
            for &param in self.arena.pat_items(params_range) {
                self.visit_pat_defaults(param)?;
            }
            if !expr_body.is_none() {
                return self.visit_expr(expr_body, false);
            }
            let stmts = self.arena.stmt_items(body);
            check_scope_list(
                self.arena,
                self.atoms,
                stmts,
                params_range,
                &[],
                func_strict,
                ScopeKind::TopLevel,
            )?;
            for &stmt in stmts {
                self.visit_stmt(stmt)?;
            }
            Ok(())
        })();
        self.strict = saved_strict;
        result
    }

    fn visit_class(&mut self, id: ClassId) -> Result<(), JsError> {
        let class: &ClassAst = &self.arena.classes[id.0 as usize];
        let (elems, heritage) = (class.elems, class.heritage);
        let mut privates: SmallVec<[Atom; 8]> = SmallVec::new();
        for elem in self.arena.class_elems(elems) {
            let key = match elem {
                ClassElementAst::Method { key, .. } | ClassElementAst::Field { key, .. } => *key,
                ClassElementAst::StaticBlock { .. } => continue,
            };
            if let PropKey::Private(atom) = key {
                privates.push(atom);
            }
        }
        let saved_strict = self.strict;
        self.strict = true;
        let result = (|| -> Result<(), JsError> {
            if !heritage.is_none() {
                self.visit_expr(heritage, false)?;
            }
            self.private_scopes.push(privates);
            let result = self.visit_class_elements(elems);
            self.private_scopes.pop();
            result
        })();
        self.strict = saved_strict;
        result
    }

    fn visit_class_elements(&mut self, range: Range) -> Result<(), JsError> {
        for elem in self.arena.class_elems(range) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    if let PropKey::Computed(expr) = key {
                        self.visit_expr(*expr, false)?;
                    }
                    self.visit_function(*func)?;
                }
                ClassElementAst::Field { key, value, .. } => {
                    if let PropKey::Computed(expr) = key {
                        self.visit_expr(*expr, false)?;
                    }
                    if !value.is_none() {
                        self.visit_expr(*value, false)?;
                    }
                }
                // The functions of a static block are variables, as in the body of a function.
                // Two of one name are fine, and so is a `var` beside one.
                ClassElementAst::StaticBlock { body, .. } => {
                    self.visit_stmt_list(*body, ScopeKind::TopLevel)?;
                }
            }
        }
        Ok(())
    }

    fn check_private_declared(&self, atom: Atom, span: Span) -> Result<(), JsError> {
        let found = self
            .private_scopes
            .iter()
            .any(|scope| scope.contains(&atom));
        if !found {
            return Err(undeclared_private(self.atoms, atom, span));
        }
        Ok(())
    }

    fn visit_expr(&mut self, id: ExprId, target: bool) -> Result<(), JsError> {
        let _guard = crate::nesting::guard()?;
        let mut pending: SmallVec<[(ExprId, bool); 8]> = smallvec![(id, target)];
        while let Some((id, target)) = pending.pop() {
            if id.is_none() {
                continue;
            }
            let node = self.arena.expr(id);
            match &node.kind {
                ExprKind::Number(_)
                | ExprKind::BigInt(_)
                | ExprKind::String(_)
                | ExprKind::RegExp { .. }
                | ExprKind::Boolean(_)
                | ExprKind::Null
                | ExprKind::This
                | ExprKind::Super
                | ExprKind::Identifier(_)
                | ExprKind::MetaProperty { .. } => {}
                ExprKind::PrivateName(atom) => self.check_private_declared(*atom, node.span)?,
                ExprKind::Array { elems } => self.visit_array(elems, target)?,
                ExprKind::Object { props } => self.visit_object(props, target, node.span)?,
                ExprKind::Template { parts } => self.visit_template(*parts)?,
                ExprKind::TaggedTemplate { tag, parts } => {
                    self.visit_template(*parts)?;
                    pending.push((*tag, false));
                }
                ExprKind::Function(func) | ExprKind::Arrow(func) => self.visit_function(*func)?,
                ExprKind::Class(class) => self.visit_class(*class)?,
                ExprKind::Unary { arg, .. }
                | ExprKind::Update { arg, .. }
                | ExprKind::Await { arg } => pending.push((*arg, false)),
                ExprKind::Spread { arg } => pending.push((*arg, target)),
                ExprKind::Yield { arg, .. } => {
                    if !arg.is_none() {
                        pending.push((*arg, false));
                    }
                }
                ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                    pending.push((*right, false));
                    pending.push((*left, false));
                }
                ExprKind::Assign {
                    op,
                    target: lhs,
                    value,
                } => {
                    let is_assign = *op == super::super::AssignOp::Assign;
                    pending.push((*value, false));
                    pending.push((*lhs, is_assign));
                }
                ExprKind::Conditional {
                    test,
                    consequent,
                    alternate,
                } => {
                    pending.push((*alternate, false));
                    pending.push((*consequent, false));
                    pending.push((*test, false));
                }
                ExprKind::Sequence { items } => {
                    for &item in self.arena.expr_items(*items).iter().rev() {
                        pending.push((item, false));
                    }
                }
                ExprKind::Member {
                    object, property, ..
                } => {
                    if let MemberProp::Expr(expr) = property {
                        pending.push((*expr, false));
                    } else if let MemberProp::Private(atom) = property {
                        self.check_private_declared(*atom, node.span)?;
                    }
                    pending.push((*object, false));
                }
                ExprKind::Call { callee, args, .. } => {
                    for &arg in self.arena.expr_items(*args).iter().rev() {
                        pending.push((arg, false));
                    }
                    pending.push((*callee, false));
                }
                ExprKind::New { callee, args } => {
                    for &arg in self.arena.expr_items(*args).iter().rev() {
                        pending.push((arg, false));
                    }
                    pending.push((*callee, false));
                }
                ExprKind::ImportCall { args } => {
                    for &arg in self.arena.expr_items(*args).iter().rev() {
                        pending.push((arg, false));
                    }
                }
                ExprKind::Paren { inner } => pending.push((*inner, false)),
            }
        }
        Ok(())
    }

    fn visit_array(&mut self, elems: &Range, target: bool) -> Result<(), JsError> {
        for elem in self.arena.array_elems(*elems) {
            if let ArrayElem::Expr(id) = elem {
                self.visit_expr(*id, target)?;
            }
        }
        Ok(())
    }

    fn visit_object(&mut self, props: &Range, target: bool, span: Span) -> Result<(), JsError> {
        let mut has_proto = false;
        for &prop_id in self.arena.prop_items(*props) {
            let prop = &self.arena.props[prop_id.0 as usize];
            match prop {
                PropAst::Init { key, value, .. } => {
                    let (key, value) = (*key, *value);
                    if !target
                        && let PropKey::String(id) = key
                        && self.arena.strings.eq_ascii(id, "__proto__")
                    {
                        if has_proto {
                            return Err(JsError::syntax(
                                "Duplicate __proto__ fields are not allowed in object literals",
                                span,
                            ));
                        }
                        has_proto = true;
                    }
                    if let PropKey::Computed(expr) = key {
                        self.visit_expr(expr, false)?;
                    }
                    self.visit_expr(value, target)?;
                }
                PropAst::Method { key, func, .. } => {
                    if target {
                        return Err(JsError::syntax(
                            "Invalid destructuring assignment target",
                            span,
                        ));
                    }
                    if let PropKey::Computed(expr) = key {
                        self.visit_expr(*expr, false)?;
                    }
                    self.visit_function(*func)?;
                }
                PropAst::Spread { arg } => self.visit_expr(*arg, target)?,
                PropAst::CoverInitialized { init, .. } => {
                    if !target {
                        return Err(JsError::syntax(
                            "Invalid shorthand property initializer",
                            span,
                        ));
                    }
                    self.visit_expr(*init, false)?;
                }
            }
        }
        Ok(())
    }

    fn visit_template(&mut self, parts: Range) -> Result<(), JsError> {
        for part in self.arena.template_parts(parts) {
            if let TemplatePart::Expr(expr) = part {
                self.visit_expr(*expr, false)?;
            }
        }
        Ok(())
    }
}
