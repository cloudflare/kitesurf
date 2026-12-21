// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module items: `import` and `export` declarations and import attributes.

use smallvec::SmallVec;

use super::ast::{
    ExportDecl, ExportSpecifier, ImportAttrAst, ImportDecl, ImportSpecifier, ModuleExportName,
    ModuleItem, ModuleItemId, PatId, PatKind, Range, StmtId, StrId, VarKind,
};
use super::lexer::{Kw, Punct, TokenKind};
use super::stmt::FunctionMode;
use super::Parser;
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::error::Span;

impl Parser<'_> {
    pub(crate) fn parse_module_statement_list(
        &mut self,
    ) -> Result<SmallVec<[ModuleItemId; 16]>, JsError> {
        check_no_html_comments(self.source)?;
        let mut items: SmallVec<[ModuleItemId; 16]> = SmallVec::new();
        while !self.at_eof() {
            let item = self.parse_module_item()?;
            items.push(item);
        }
        self.validate_module_items(&items)?;
        Ok(items)
    }

    fn validate_module_items(&self, items: &[ModuleItemId]) -> Result<(), JsError> {
        let mut lex: Vec<(Atom, Span)> = Vec::new();
        let mut vars: Vec<(Atom, Span)> = Vec::new();
        let mut exports: Vec<(String, Span)> = Vec::new();
        let mut locals: Vec<Atom> = Vec::new();
        for &item_id in items {
            let item = &self.arena.module_items[item_id.0 as usize];
            let span = self.item_span(item);
            match item {
                ModuleItem::Import(decl) => {
                    for spec in self.arena.import_specs(decl.specifiers) {
                        let atom = match spec {
                            ImportSpecifier::Default(atom)
                            | ImportSpecifier::Namespace(atom)
                            | ImportSpecifier::Named { local: atom, .. } => *atom,
                        };
                        lex.push((atom, span));
                        locals.push(atom);
                    }
                }
                ModuleItem::Stmt(stmt) => {
                    self.collect_stmt_decls(*stmt, &mut lex, &mut vars, &mut locals);
                }
                ModuleItem::Export(decl) => match decl {
                    ExportDecl::Declaration(stmt) => {
                        self.collect_stmt_decls(*stmt, &mut lex, &mut vars, &mut locals);
                        self.collect_exported_decls(*stmt, &mut exports, span);
                    }
                    ExportDecl::DefaultExpr(_) => exports.push(("default".into(), span)),
                    ExportDecl::DefaultFunction(func) => {
                        if let Some(name) = self.arena.functions[func.0 as usize].name {
                            lex.push((name, span));
                            locals.push(name);
                        }
                        exports.push(("default".into(), span));
                    }
                    ExportDecl::DefaultClass(class) => {
                        if let Some(name) = self.arena.classes[class.0 as usize].name {
                            lex.push((name, span));
                            locals.push(name);
                        }
                        exports.push(("default".into(), span));
                    }
                    ExportDecl::Named { specifiers, .. } => {
                        for spec in self.arena.export_specs(*specifiers) {
                            let exported = self.module_name_text(spec.exported);
                            exports.push((exported, span));
                        }
                    }
                    ExportDecl::All {
                        exported: Some(name),
                        ..
                    } => exports.push((self.module_name_text(*name), span)),
                    ExportDecl::All { exported: None, .. } => {}
                },
            }
        }
        for (index, &(atom, span)) in lex.iter().enumerate() {
            if lex[..index].iter().any(|&(other, _)| other == atom) {
                return Err(JsError::syntax(
                    "Identifier has already been declared",
                    span,
                ));
            }
            if vars.iter().any(|&(other, _)| other == atom) {
                return Err(JsError::syntax(
                    "Identifier has already been declared",
                    span,
                ));
            }
        }
        for (index, (name, span)) in exports.iter().enumerate() {
            if exports[..index].iter().any(|(other, _)| other == name) {
                return Err(JsError::syntax("Duplicate export of name", *span));
            }
        }
        Ok(())
    }

    fn item_span(&self, item: &ModuleItem) -> Span {
        match item {
            ModuleItem::Stmt(stmt) => self.arena.stmt(*stmt).span,
            ModuleItem::Import(decl) => decl.span,
            ModuleItem::Export(decl) => match decl {
                ExportDecl::Declaration(stmt) => self.arena.stmt(*stmt).span,
                ExportDecl::DefaultExpr(expr) => self.arena.expr(*expr).span,
                ExportDecl::DefaultFunction(func) => self.arena.functions[func.0 as usize].span,
                ExportDecl::DefaultClass(class) => self.arena.classes[class.0 as usize].span,
                _ => Span::new(0, 0),
            },
        }
    }

    fn module_name_text(&self, name: ModuleExportName) -> String {
        match name {
            ModuleExportName::Ident(atom) => self.atoms.resolve(atom).unwrap_or("").to_owned(),
            ModuleExportName::String(id) => self.arena.strings.to_lossy_string(id),
        }
    }

    fn collect_stmt_decls(
        &self,
        stmt_id: StmtId,
        lex: &mut Vec<(Atom, Span)>,
        vars: &mut Vec<(Atom, Span)>,
        locals: &mut Vec<Atom>,
    ) {
        if stmt_id.is_none() {
            return;
        }
        let node = self.arena.stmt(stmt_id);
        match &node.kind {
            super::ast::StmtKind::VarDecl { kind, decls } => {
                let mut names = Vec::new();
                for decl in self.arena.declarators(*decls) {
                    self.pat_names(decl.pat, &mut names);
                }
                for (atom, span) in names {
                    if *kind == VarKind::Var {
                        vars.push((atom, span));
                    } else {
                        lex.push((atom, span));
                    }
                    locals.push(atom);
                }
            }
            super::ast::StmtKind::FunctionDecl { func } => {
                if let Some(name) = self.arena.functions[func.0 as usize].name {
                    lex.push((name, node.span));
                    locals.push(name);
                }
            }
            super::ast::StmtKind::ClassDecl { class } => {
                if let Some(name) = self.arena.classes[class.0 as usize].name {
                    lex.push((name, node.span));
                    locals.push(name);
                }
            }
            _ => self.collect_nested_vars(stmt_id, vars),
        }
    }

    fn collect_exported_decls(
        &self,
        stmt_id: StmtId,
        exports: &mut Vec<(String, Span)>,
        span: Span,
    ) {
        let node = self.arena.stmt(stmt_id);
        match &node.kind {
            super::ast::StmtKind::VarDecl { decls, .. } => {
                let mut names = Vec::new();
                for decl in self.arena.declarators(*decls) {
                    self.pat_names(decl.pat, &mut names);
                }
                for (atom, _) in names {
                    exports.push((self.atoms.resolve(atom).unwrap_or("").to_owned(), span));
                }
            }
            super::ast::StmtKind::FunctionDecl { func } => {
                if let Some(name) = self.arena.functions[func.0 as usize].name {
                    exports.push((self.atoms.resolve(name).unwrap_or("").to_owned(), span));
                }
            }
            super::ast::StmtKind::ClassDecl { class } => {
                if let Some(name) = self.arena.classes[class.0 as usize].name {
                    exports.push((self.atoms.resolve(name).unwrap_or("").to_owned(), span));
                }
            }
            _ => {}
        }
    }

    fn pat_names(&self, pat_id: PatId, out: &mut Vec<(Atom, Span)>) {
        if pat_id.is_none() {
            return;
        }
        let node = self.arena.pat(pat_id);
        match &node.kind {
            PatKind::Ident(atom) => out.push((*atom, node.span)),
            PatKind::Array { elems } => {
                for &item in self.arena.pat_items(*elems) {
                    self.pat_names(item, out);
                }
            }
            PatKind::Object { props } => {
                for prop in self.arena.pat_props(*props) {
                    match prop {
                        super::ast::PatProp::KeyValue { value, .. } => self.pat_names(*value, out),
                        super::ast::PatProp::Shorthand { name, .. } => {
                            out.push((*name, node.span));
                        }
                        super::ast::PatProp::Rest(rest) => self.pat_names(*rest, out),
                    }
                }
            }
            PatKind::Default { pat, .. } => self.pat_names(*pat, out),
            PatKind::Rest(inner) => self.pat_names(*inner, out),
        }
    }

    fn collect_nested_vars(&self, stmt_id: StmtId, vars: &mut Vec<(Atom, Span)>) {
        if stmt_id.is_none() {
            return;
        }
        let node = self.arena.stmt(stmt_id);
        match &node.kind {
            super::ast::StmtKind::VarDecl { kind, decls } if *kind == VarKind::Var => {
                let mut names = Vec::new();
                for decl in self.arena.declarators(*decls) {
                    self.pat_names(decl.pat, &mut names);
                }
                vars.extend(names);
            }
            super::ast::StmtKind::Block { body } => {
                for &inner in self.arena.stmt_items(*body) {
                    self.collect_nested_vars(inner, vars);
                }
            }
            super::ast::StmtKind::If {
                consequent,
                alternate,
                ..
            } => {
                self.collect_nested_vars(*consequent, vars);
                self.collect_nested_vars(*alternate, vars);
            }
            super::ast::StmtKind::For {
                init: super::ast::ForInit::Var(VarKind::Var, decls),
                body,
                ..
            } => {
                let mut names = Vec::new();
                for decl in self.arena.declarators(*decls) {
                    self.pat_names(decl.pat, &mut names);
                }
                vars.extend(names);
                self.collect_nested_vars(*body, vars);
            }
            super::ast::StmtKind::For { body, .. }
            | super::ast::StmtKind::While { body, .. }
            | super::ast::StmtKind::DoWhile { body, .. }
            | super::ast::StmtKind::Labeled { body, .. } => {
                self.collect_nested_vars(*body, vars);
            }
            super::ast::StmtKind::ForIn { left, body, .. }
            | super::ast::StmtKind::ForOf { left, body, .. } => {
                if let super::ast::ForHead::Var(VarKind::Var, decls) = left {
                    let mut names = Vec::new();
                    for decl in self.arena.declarators(*decls) {
                        self.pat_names(decl.pat, &mut names);
                    }
                    vars.extend(names);
                }
                self.collect_nested_vars(*body, vars);
            }
            super::ast::StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.collect_nested_vars(*block, vars);
                if let Some(catch) = handler {
                    self.collect_nested_vars(catch.body, vars);
                }
                self.collect_nested_vars(*finalizer, vars);
            }
            super::ast::StmtKind::Switch { cases, .. } => {
                for case in self.arena.cases(*cases) {
                    for &inner in self.arena.stmt_items(case.consequent) {
                        self.collect_nested_vars(inner, vars);
                    }
                }
            }
            _ => {}
        }
    }

    fn parse_module_item(&mut self) -> Result<ModuleItemId, JsError> {
        if self.at_kw(Kw::Import) {
            let next = self.peek()?;
            let is_expression = matches!(
                next.kind,
                TokenKind::Punct(Punct::LParen) | TokenKind::Punct(Punct::Dot)
            );
            if !is_expression {
                let global = self.parse_import_declaration()?;
                return Ok(self.arena.push_module_item(ModuleItem::Import(global)));
            }
        }
        if self.at_kw(Kw::Export) {
            let decl = self.parse_export_declaration()?;
            return Ok(self.arena.push_module_item(ModuleItem::Export(decl)));
        }
        let stmt = self.parse_statement(false)?;
        Ok(self.arena.push_module_item(ModuleItem::Stmt(stmt)))
    }

    fn parse_import_declaration(&mut self) -> Result<ImportDecl, JsError> {
        let start = self.expect_kw(Kw::Import)?.start;
        let mut specs: Vec<ImportSpecifier> = Vec::new();
        let mut names: SmallVec<[(Atom, Span); 8]> = SmallVec::new();
        if matches!(self.cur.kind, TokenKind::String) {
            let (source, _) = self.parse_string_token()?;
            let attrs = self.parse_import_attributes()?;
            self.expect_semicolon()?;
            return Ok(ImportDecl {
                specifiers: Range::EMPTY,
                source,
                attrs,
                span: Span::new(start, self.prev_end),
            });
        }
        let deferred = self.at_contextual("defer")
            && matches!(self.peek()?.kind, TokenKind::Punct(Punct::Star));
        if deferred {
            self.bump()?;
            self.expect_punct(Punct::Star)?;
            self.expect_contextual("as")?;
            let (atom, span) = self.parse_binding_identifier(true)?;
            names.push((atom, span));
            // StrId::NONE marks a deferred namespace binding in the AST.
            specs.push(ImportSpecifier::Named {
                imported: ModuleExportName::String(StrId::NONE),
                local: atom,
            });
        } else {
            if !self.at_punct(Punct::Star) && !self.at_punct(Punct::LBrace) {
                let (atom, span) = self.parse_binding_identifier(true)?;
                specs.push(ImportSpecifier::Default(atom));
                names.push((atom, span));
                let _ = self.eat_punct(Punct::Comma)?;
            }
            if self.at_punct(Punct::Star) {
                self.parse_namespace_import(&mut specs, &mut names)?;
            } else if self.at_punct(Punct::LBrace) {
                self.parse_named_imports(&mut specs, &mut names)?;
            }
        }
        self.check_duplicate_import_names(&names)?;
        self.expect_contextual("from")?;
        let (source, _) = self.parse_string_token()?;
        let attrs = self.parse_import_attributes()?;
        self.expect_semicolon()?;
        let specifiers = self.arena.append_import_specs(specs);
        Ok(ImportDecl {
            specifiers,
            source,
            attrs,
            span: Span::new(start, self.prev_end),
        })
    }

    fn parse_namespace_import(
        &mut self,
        specs: &mut Vec<ImportSpecifier>,
        names: &mut SmallVec<[(Atom, Span); 8]>,
    ) -> Result<(), JsError> {
        self.expect_punct(Punct::Star)?;
        self.expect_contextual("as")?;
        let (atom, span) = self.parse_binding_identifier(true)?;
        names.push((atom, span));
        specs.push(ImportSpecifier::Namespace(atom));
        Ok(())
    }

    fn parse_named_imports(
        &mut self,
        specs: &mut Vec<ImportSpecifier>,
        names: &mut SmallVec<[(Atom, Span); 8]>,
    ) -> Result<(), JsError> {
        self.expect_punct(Punct::LBrace)?;
        while !self.at_punct(Punct::RBrace) {
            let (imported, import_span, imported_is_ident) = self.parse_module_export_name()?;
            let local = if self.eat_contextual("as")? {
                let (atom, span) = self.parse_binding_identifier(true)?;
                names.push((atom, span));
                atom
            } else {
                let ModuleExportName::Ident(atom) = imported else {
                    return Err(JsError::syntax(
                        "Expected 'as' after string import name",
                        import_span,
                    ));
                };
                if !imported_is_ident {
                    return Err(JsError::syntax(
                        "Expected 'as' after reserved import name",
                        import_span,
                    ));
                }
                let has_escape = self.slice(import_span).as_bytes().contains(&b'\\');
                self.check_binding_identifier(atom, import_span, true, has_escape)?;
                names.push((atom, import_span));
                atom
            };
            specs.push(ImportSpecifier::Named { imported, local });
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        self.expect_punct(Punct::RBrace)?;
        Ok(())
    }

    fn check_duplicate_import_names(&self, names: &[(Atom, Span)]) -> Result<(), JsError> {
        for (index, &(atom, span)) in names.iter().enumerate() {
            if names[..index].iter().any(|&(other, _)| other == atom) {
                return Err(JsError::syntax(
                    "Identifier has already been declared",
                    span,
                ));
            }
        }
        Ok(())
    }

    fn parse_import_attributes(&mut self) -> Result<Range, JsError> {
        if !self.at_kw(Kw::With) || !matches!(self.peek()?.kind, TokenKind::Punct(Punct::LBrace)) {
            return Ok(Range::EMPTY);
        }
        self.bump()?;
        self.expect_punct(Punct::LBrace)?;
        let mut attrs: Vec<ImportAttrAst> = Vec::new();
        while !self.at_punct(Punct::RBrace) {
            let (key, key_span, _) = self.parse_module_export_name()?;
            self.expect_punct(Punct::Colon)?;
            if !matches!(self.cur.kind, TokenKind::String) {
                return Err(JsError::syntax(
                    "Import attribute value must be a string literal",
                    self.cur.span,
                ));
            }
            let (value, _) = self.parse_string_token()?;
            if attrs
                .iter()
                .any(|attr| self.export_names_equal(attr.key, key))
            {
                return Err(JsError::syntax("Duplicate import attribute", key_span));
            }
            attrs.push(ImportAttrAst { key, value });
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        self.expect_punct(Punct::RBrace)?;
        Ok(self.arena.append_import_attrs(attrs))
    }

    fn parse_module_export_name(&mut self) -> Result<(ModuleExportName, Span, bool), JsError> {
        let token = self.cur;
        match token.kind {
            TokenKind::String => {
                let (id, span) = self.parse_string_token()?;
                if !is_well_formed_utf16(self.arena.strings.units(id)) {
                    return Err(JsError::syntax(
                        "String export name must be well-formed Unicode",
                        span,
                    ));
                }
                Ok((ModuleExportName::String(id), span, false))
            }
            TokenKind::Ident { has_escape } => {
                self.bump()?;
                let atom = self.intern_ident_span(token.span, has_escape)?;
                Ok((ModuleExportName::Ident(atom), token.span, true))
            }
            TokenKind::Keyword(_) => {
                self.bump()?;
                let atom = self.atoms.intern(self.slice(token.span));
                Ok((ModuleExportName::Ident(atom), token.span, false))
            }
            _ => Err(JsError::syntax(
                "Expected identifier or string literal",
                token.span,
            )),
        }
    }

    fn export_names_equal(&self, left: ModuleExportName, right: ModuleExportName) -> bool {
        match (left, right) {
            (ModuleExportName::Ident(a), ModuleExportName::Ident(b)) => a == b,
            (ModuleExportName::String(a), ModuleExportName::String(b)) => {
                self.arena.strings.units(a) == self.arena.strings.units(b)
            }
            _ => false,
        }
    }

    fn parse_export_declaration(&mut self) -> Result<ExportDecl, JsError> {
        self.expect_kw(Kw::Export)?;
        match self.cur.kind {
            TokenKind::Keyword(Kw::Default) => self.parse_export_default(),
            TokenKind::Punct(Punct::Star) => self.parse_export_all(),
            TokenKind::Punct(Punct::LBrace) => self.parse_export_named(),
            TokenKind::Keyword(Kw::Var | Kw::Const | Kw::Function | Kw::Class) => {
                let stmt = self.parse_exported_declaration()?;
                Ok(ExportDecl::Declaration(stmt))
            }
            TokenKind::Ident { .. } => {
                let stmt = self.parse_exported_declaration()?;
                Ok(ExportDecl::Declaration(stmt))
            }
            _ => Err(JsError::syntax(
                "Unexpected token after export",
                self.cur.span,
            )),
        }
    }

    fn parse_exported_declaration(&mut self) -> Result<StmtId, JsError> {
        let start = self.cur.span.start;
        match self.cur.kind {
            TokenKind::Keyword(Kw::Var) => self.parse_var_statement(super::ast::VarKind::Var),
            TokenKind::Keyword(Kw::Const) => self.parse_var_statement(super::ast::VarKind::Const),
            TokenKind::Keyword(Kw::Function) => {
                self.parse_function_declaration(start, false, false)
            }
            TokenKind::Keyword(Kw::Class) => self.parse_class_declaration_statement(),
            TokenKind::Ident { .. } => {
                if self.at_contextual("let") && self.let_starts_declaration()? {
                    return self.parse_var_statement(super::ast::VarKind::Let);
                }
                if self.at_contextual("async") {
                    let next = self.peek()?;
                    if matches!(next.kind, TokenKind::Keyword(Kw::Function))
                        && !next.line_terminator_before
                    {
                        return self.parse_function_declaration(start, true, false);
                    }
                }
                Err(JsError::syntax(
                    "Unexpected token after export",
                    self.cur.span,
                ))
            }
            _ => Err(JsError::syntax(
                "Unexpected token after export",
                self.cur.span,
            )),
        }
    }

    fn parse_export_default(&mut self) -> Result<ExportDecl, JsError> {
        self.expect_kw(Kw::Default)?;
        if self.at_kw(Kw::Function) {
            let start = self.cur.span.start;
            let (func, _) = self.parse_function_after_keyword(
                start,
                false,
                FunctionMode::DefaultExport,
                Some(true),
            )?;
            return Ok(ExportDecl::DefaultFunction(func));
        }
        if self.at_contextual("async") {
            let next = self.peek()?;
            if matches!(next.kind, TokenKind::Keyword(Kw::Function)) && !next.line_terminator_before
            {
                let start = self.cur.span.start;
                self.bump()?;
                let (func, _) = self.parse_function_after_keyword(
                    start,
                    true,
                    FunctionMode::DefaultExport,
                    Some(true),
                )?;
                return Ok(ExportDecl::DefaultFunction(func));
            }
        }
        if self.at_kw(Kw::Class) {
            let (class, _) = self.parse_class_after_keyword(false)?;
            return Ok(ExportDecl::DefaultClass(class));
        }
        let expr = self.parse_assignment_expression()?;
        self.expect_semicolon()?;
        Ok(ExportDecl::DefaultExpr(expr))
    }

    fn parse_export_all(&mut self) -> Result<ExportDecl, JsError> {
        self.expect_punct(Punct::Star)?;
        let exported = if self.eat_contextual("as")? {
            let (name, _, _) = self.parse_module_export_name()?;
            Some(name)
        } else {
            None
        };
        self.expect_contextual("from")?;
        let (source, _) = self.parse_string_token()?;
        let attrs = self.parse_import_attributes()?;
        self.expect_semicolon()?;
        Ok(ExportDecl::All {
            exported,
            source,
            attrs,
        })
    }

    fn parse_export_named(&mut self) -> Result<ExportDecl, JsError> {
        self.expect_punct(Punct::LBrace)?;
        let mut specs: Vec<ExportSpecifier> = Vec::new();
        while !self.at_punct(Punct::RBrace) {
            let (local, local_span, _) = self.parse_module_export_name()?;
            let exported = if self.eat_contextual("as")? {
                self.parse_module_export_name()?.0
            } else {
                local
            };
            if specs
                .iter()
                .any(|spec| self.export_names_equal(spec.exported, exported))
            {
                return Err(JsError::syntax("Duplicate export of name", local_span));
            }
            specs.push(ExportSpecifier { local, exported });
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        self.expect_punct(Punct::RBrace)?;
        let source = if self.eat_contextual("from")? {
            let (id, _) = self.parse_string_token()?;
            Some(id)
        } else {
            None
        };
        let attrs = self.parse_import_attributes()?;
        self.expect_semicolon()?;
        if source.is_none() {
            for spec in &specs {
                if matches!(spec.local, ModuleExportName::String(_)) {
                    return Err(JsError::syntax(
                        "A string export name requires a 'from' clause",
                        Span::new(self.prev_end, self.prev_end),
                    ));
                }
            }
        }
        let specifiers = self.arena.append_export_specs(specs);
        Ok(ExportDecl::Named {
            specifiers,
            source,
            attrs,
        })
    }

    fn expect_contextual(&mut self, name: &str) -> Result<Span, JsError> {
        if !self.at_contextual(name) {
            return Err(JsError::syntax(
                format!("Expected '{}'", name),
                self.cur.span,
            ));
        }
        self.bump()
    }
}

fn is_well_formed_utf16(units: &[u16]) -> bool {
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if (0xD800..=0xDBFF).contains(&unit) {
            let Some(&next) = units.get(index + 1) else {
                return false;
            };
            if !(0xDC00..=0xDFFF).contains(&next) {
                return false;
            }
            index += 2;
            continue;
        }
        if (0xDC00..=0xDFFF).contains(&unit) {
            return false;
        }
        index += 1;
    }
    true
}

fn check_no_html_comments(source: &str) -> Result<(), JsError> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut index = 0;
    let mut line_start = true;
    while index < len {
        let byte = bytes[index];
        let next = bytes.get(index + 1).copied();
        if byte == b'/' && next == Some(b'/') {
            index += 2;
            while index < len && bytes[index] != b'\n' && bytes[index] != b'\r' {
                index += 1;
            }
            continue;
        }
        if byte == b'/' && next == Some(b'*') {
            index += 2;
            let mut found_line = false;
            while index + 1 < len {
                if bytes[index] == b'\n' || bytes[index] == b'\r' {
                    found_line = true;
                }
                if bytes[index] == b'*' && bytes[index + 1] == b'/' {
                    index += 2;
                    break;
                }
                index += 1;
            }
            if found_line {
                line_start = true;
            }
            continue;
        }
        if matches!(byte, b'\'' | b'"' | b'`') {
            let quote = byte;
            index += 1;
            while index < len {
                if bytes[index] == b'\\' {
                    index += 2;
                    continue;
                }
                if bytes[index] == quote {
                    index += 1;
                    break;
                }
                index += 1;
            }
            line_start = false;
            continue;
        }
        if byte == b'<' && bytes.get(index..index + 4) == Some(b"<!--") {
            return Err(JsError::syntax(
                "HTML-like comments are not allowed in module code",
                Span::new(index as u32, index as u32 + 4),
            ));
        }
        if line_start && byte == b'-' && bytes.get(index..index + 3) == Some(b"-->") {
            return Err(JsError::syntax(
                "HTML-like comments are not allowed in module code",
                Span::new(index as u32, index as u32 + 3),
            ));
        }
        match byte {
            b'\n' | b'\r' => line_start = true,
            b' ' | b'\t' | 0x0B | 0x0C => {}
            _ => line_start = false,
        }
        index += 1;
    }
    Ok(())
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use crate::builtins::sval;
    use crate::error::{ErrorKind, JsError as CoreError};
    use crate::module::runtime::{ModuleRuntime, ModuleSource, ModuleSourceLoader};
    use crate::realm::Realm;
    use crate::value::Value;
    use crate::vm::ops::to_string_value_with_host;
    use crate::vm::{Vm, get_property, own_enumerable_keys, set_property};
    use rustc_hash::FxHashMap;

    type Res<T> = Result<T, CoreError>;

    #[derive(Default)]
    struct MemoryLoader {
        files: FxHashMap<(String, Option<String>), ModuleSource>,
    }

    impl MemoryLoader {
        fn add(&mut self, url: &str, mt: Option<&str>, source: ModuleSource) {
            self.files
                .insert((url.to_owned(), mt.map(str::to_owned)), source);
        }
        fn source(&mut self, url: &str, text: &str) {
            let source = ModuleSource::Source(text.to_owned());
            self.add(url, None, source);
        }
        fn json(&mut self, url: &str, text: &str) {
            self.add(url, Some("json"), ModuleSource::Json(text.to_owned()));
        }
        fn text(&mut self, url: &str, text: &str) {
            self.add(url, Some("text"), ModuleSource::Text(text.to_owned()));
        }
    }

    impl ModuleSourceLoader for MemoryLoader {
        fn resolve_specifier(
            &mut self,
            spec: &str,
            refer: Option<&str>,
            _mt: Option<&str>,
        ) -> Res<String> {
            let Some(rest) = spec.strip_prefix("./") else {
                return Ok(spec.to_owned());
            };
            let Some((dir, _)) = refer.and_then(|url| url.rsplit_once('/')) else {
                return Ok(rest.to_owned());
            };
            Ok(format!("{dir}/{rest}"))
        }
        fn load_source(&mut self, url: &str, mt: Option<&str>) -> Res<ModuleSource> {
            let key = (url.to_owned(), mt.map(str::to_owned));
            let source = self.files.get(&key).cloned();
            source.ok_or_else(|| CoreError::new(ErrorKind::SyntaxError, url))
        }
    }

    fn realm() -> Realm {
        Realm::new().expect("realm")
    }
    fn load(rt: &mut ModuleRuntime, r: &mut Realm, l: &mut MemoryLoader, u: &str) -> Value {
        rt.load_and_evaluate(r, l, u).expect("load")
    }
    fn get_atom(vm: &mut Vm, object: Value, atom: Atom) -> Value {
        let mut host = crate::DefaultHost;
        get_property(vm, &mut host, object, atom).expect("get")
    }
    fn get(vm: &mut Vm, object: Value, name: &str) -> Value {
        let atom = vm.atoms.intern(name);
        get_atom(vm, object, atom)
    }
    fn set_strict(vm: &mut Vm, object: Value, name: &str, value: Value) -> Res<bool> {
        let atom = vm.atoms.intern(name);
        let mut host = crate::DefaultHost;
        set_property(vm, &mut host, object, atom, value, true)
    }
    fn keys(vm: &mut Vm, object: Value) -> Vec<String> {
        let mut host = crate::DefaultHost;
        let list = own_enumerable_keys(vm, &mut host, object).expect("keys");
        let ids: Vec<_> = list.iter().filter_map(|v| v.as_string()).collect();
        let strings = &vm.heap.strings;
        ids.into_iter()
            .map(|id| strings.to_rust_string_lossy(id))
            .collect()
    }
    fn as_text(vm: &mut Vm, value: Value) -> String {
        let mut host = crate::DefaultHost;
        let text = to_string_value_with_host(vm, &mut host, value).expect("string");
        let id = text.as_string().expect("string value");
        vm.heap.strings.to_rust_string_lossy(id)
    }
    fn call(vm: &mut Vm, function: Value, args: &[Value]) -> Value {
        let mut host = crate::DefaultHost;
        let out = vm.call_value(function, Value::UNDEFINED, args, &mut host);
        out.expect("call")
    }

    #[test]
    fn cyclic_live_bindings_and_tdz() {
        let mut l = MemoryLoader::default();
        let a_src = "import{b}from'./b';export let a=1;export function bump(){a+=1;}\
            export function sum(){return a+b;}";
        let b_src = "import{a}from'./a';export let b=2;export function total(){return a+b;}";
        let x = "import{b}from'./y';export const a=1;export const s=b;";
        let y = "import{a}from'./x';export const b=a+1;";
        l.source("a", a_src);
        l.source("b", b_src);
        l.source("x", x);
        l.source("y", y);
        let (mut r, mut rt) = (realm(), ModuleRuntime::new());
        let a = load(&mut rt, &mut r, &mut l, "a");
        let b_id = rt.module_id("b", None).expect("b id");
        let b = rt.namespace(b_id).expect("b ns");
        assert_eq!(get(&mut r.vm, a, "a").as_i32(), Some(1));
        assert_eq!(get(&mut r.vm, b, "b").as_i32(), Some(2));
        let bump = get(&mut r.vm, a, "bump");
        call(&mut r.vm, bump, &[]);
        assert_eq!(get(&mut r.vm, a, "a").as_i32(), Some(2));
        let total = get(&mut r.vm, b, "total");
        assert_eq!(call(&mut r.vm, total, &[]).as_i32(), Some(4));
        let sum = get(&mut r.vm, a, "sum");
        assert_eq!(call(&mut r.vm, sum, &[]).as_i32(), Some(4));
        let error = rt.load_and_evaluate(&mut r, &mut l, "x").expect_err("tdz");
        assert_eq!(error.kind, ErrorKind::ReferenceError);
        assert_eq!(crate::eval_fresh("1 + 1").expect("control"), "2");
    }

    #[test]
    fn star_reexports_and_namespace_metadata() {
        let mut l = MemoryLoader::default();
        let leaf_src = "export const b=2;export const a=1;export default 9;";
        let star_src = "export*from'./leaf';export const c=3;";
        l.source("leaf", leaf_src);
        l.source("star", star_src);
        let (mut r, mut rt) = (realm(), ModuleRuntime::new());
        let star = load(&mut rt, &mut r, &mut l, "star");
        assert_eq!(keys(&mut r.vm, star), vec!["a", "b", "c"]);
        let object = star.as_object().expect("object");
        assert!(r.vm.heap.header(object).proto.is_none());
        let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
        let tag = get_atom(&mut r.vm, star, tag_atom);
        assert_eq!(as_text(&mut r.vm, tag), "Module");
        let error = set_strict(&mut r.vm, star, "a", Value::from_i32(7));
        assert_eq!(error.expect_err("immutable").kind, ErrorKind::TypeError);
        let leaf_id = rt.module_id("leaf", None).expect("leaf id");
        let leaf = rt.namespace(leaf_id).expect("leaf ns");
        assert_eq!(keys(&mut r.vm, leaf), vec!["a", "b", "default"]);
        assert_eq!(get(&mut r.vm, leaf, "default").as_i32(), Some(9));
    }

    #[test]
    fn json_text_and_dual_url_modules() {
        let mut l = MemoryLoader::default();
        l.json("d.json", "{\"n\":7}");
        l.text("n.txt", "hello");
        l.source("dual", "export const kind='js';");
        l.json("dual", "{\"kind\":\"json\"}");
        let main_src = "import data from'./d.json'with{type:'json'};\
            import note from'./n.txt'with{type:'text'};\
            import{kind as jsKind}from'./dual';import dual from'./dual'with{type:'json'};\
            export{data,note,jsKind,dual};";
        l.source("main", main_src);
        let (mut r, mut rt) = (realm(), ModuleRuntime::new());
        let main = load(&mut rt, &mut r, &mut l, "main");
        let data = get(&mut r.vm, main, "data");
        assert_eq!(get(&mut r.vm, data, "n").as_i32(), Some(7));
        let note = get(&mut r.vm, main, "note");
        assert_eq!(as_text(&mut r.vm, note), "hello");
        let js_kind = get(&mut r.vm, main, "jsKind");
        assert_eq!(as_text(&mut r.vm, js_kind), "js");
        let dual = get(&mut r.vm, main, "dual");
        let kind = get(&mut r.vm, dual, "kind");
        assert_eq!(as_text(&mut r.vm, kind), "json");
        let js_id = rt.module_id("dual", None).expect("js dual");
        let json_id = rt.module_id("dual", Some("json")).expect("json dual");
        assert_ne!(js_id, json_id);
    }

    #[test]
    fn import_meta_and_dynamic_import() {
        let mut l = MemoryLoader::default();
        let src = "export const url=import.meta.url;\
            export const resolved=import.meta.resolve('./other.js');";
        l.source("meta/main.js", src);
        l.source("dyn/entry.js", "export const value=10;");
        let (mut r, mut rt) = (realm(), ModuleRuntime::new());
        let ns = load(&mut rt, &mut r, &mut l, "meta/main.js");
        let url = get(&mut r.vm, ns, "url");
        assert_eq!(as_text(&mut r.vm, url), "meta/main.js");
        let resolved = get(&mut r.vm, ns, "resolved");
        assert_eq!(as_text(&mut r.vm, resolved), "meta/other.js");
        let spec = sval(&mut r.vm, "./entry.js");
        let referrer = Some("dyn/main.js");
        let promise = rt
            .dynamic_import(&mut r, &mut l, referrer, spec, Value::UNDEFINED)
            .expect("dynamic");
        assert_eq!(get(&mut r.vm, promise, "__ks_state").as_i32(), Some(1));
        let result = get(&mut r.vm, promise, "__ks_value");
        assert_eq!(get(&mut r.vm, result, "value").as_i32(), Some(10));
    }
}
