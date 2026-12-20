// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module items: `import` and `export` declarations and import attributes.

use smallvec::SmallVec;

use super::ast::{
    ExportDecl, ExportSpecifier, ImportAttrAst, ImportDecl, ImportSpecifier, ModuleExportName,
    ModuleItem, ModuleItemId, Range, StmtId,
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
        let mut items: SmallVec<[ModuleItemId; 16]> = SmallVec::new();
        while !self.at_eof() {
            let item = self.parse_module_item()?;
            items.push(item);
        }
        Ok(items)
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
