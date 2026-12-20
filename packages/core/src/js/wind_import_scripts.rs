// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The literal URLs a classic worker script passes to `importScripts`, found with Wind's parser
//! so the engine can fetch them before V8 runs the script.

use wind::atom::Atom;
use wind::atom::AtomTable;
use wind::parser::ast::{
    ArrayElem, AstArena, ClassElementAst, ClassId, ExprId, ExprKind, FnId, ForHead, ForInit,
    MemberProp, PatId, PatKind, PatProp, PropAst, PropKey, Range, StmtId, StmtKind, TemplatePart,
};
use wind::parser::parse_script;

/// The string-literal arguments of each `importScripts(...)` or `<object>.importScripts(...)`
/// call, in source order, up to the first argument of any other kind. A script that does not
/// parse, or nests deeper than the stack budget allows, gives none.
pub(crate) fn import_scripts_literals(source: &str) -> Vec<String> {
    let f: fn(&str) -> Vec<String> = find_import_scripts_literals;
    std::hint::black_box(f)(source)
}

#[inline(never)]
fn find_import_scripts_literals(source: &str) -> Vec<String> {
    let mut atoms = AtomTable::new();
    let Ok(program) = parse_script(source, &mut atoms, false) else {
        return Vec::new();
    };
    let target = atoms.intern("importScripts");
    let mut finder = Finder {
        arena: &program.arena,
        target,
        urls: Vec::new(),
    };
    // parse_script caps AST depth, so this walk cannot outrun its stack budget.
    finder.visit_stmts(program.body);
    finder.urls
}

struct Finder<'a> {
    arena: &'a AstArena,
    target: Atom,
    urls: Vec<String>,
}

impl Finder<'_> {
    fn visit_stmts(&mut self, range: Range) {
        for &stmt in self.arena.stmt_items(range) {
            self.visit_stmt(stmt);
        }
    }
    fn visit_exprs(&mut self, range: Range) {
        for &expr in self.arena.expr_items(range) {
            self.visit_expr(expr);
        }
    }
    fn visit_stmt(&mut self, id: StmtId) {
        if id.is_none() {
            return;
        }
        match &self.arena.stmt(id).kind {
            StmtKind::Block { body } => self.visit_stmts(*body),
            StmtKind::Expr { expr } => self.visit_expr(*expr),
            StmtKind::VarDecl { decls, .. } => self.visit_declarators(*decls),
            StmtKind::If {
                test,
                consequent,
                alternate,
            } => {
                self.visit_expr(*test);
                self.visit_stmt(*consequent);
                self.visit_stmt(*alternate);
            }
            StmtKind::For {
                init,
                test,
                update,
                body,
            } => {
                match init {
                    ForInit::None => {}
                    ForInit::Expr(expr) => self.visit_expr(*expr),
                    ForInit::Var(_, decls) => self.visit_declarators(*decls),
                }
                self.visit_expr(*test);
                self.visit_expr(*update);
                self.visit_stmt(*body);
            }
            StmtKind::ForIn { left, right, body }
            | StmtKind::ForOf {
                left, right, body, ..
            } => {
                match left {
                    ForHead::Var(_, decls) => self.visit_declarators(*decls),
                    ForHead::Expr(expr) => self.visit_expr(*expr),
                }
                self.visit_expr(*right);
                self.visit_stmt(*body);
            }
            StmtKind::While { test, body } => {
                self.visit_expr(*test);
                self.visit_stmt(*body);
            }
            StmtKind::DoWhile { body, test } => {
                self.visit_stmt(*body);
                self.visit_expr(*test);
            }
            StmtKind::Switch {
                discriminant,
                cases,
            } => {
                self.visit_expr(*discriminant);
                for case in self.arena.cases(*cases) {
                    self.visit_expr(case.test);
                    self.visit_stmts(case.consequent);
                }
            }
            StmtKind::Try {
                block,
                handler,
                finalizer,
            } => {
                self.visit_stmt(*block);
                if let Some(clause) = handler {
                    self.visit_pat(clause.param);
                    self.visit_stmt(clause.body);
                }
                self.visit_stmt(*finalizer);
            }
            StmtKind::Throw { arg } | StmtKind::Return { arg } => self.visit_expr(*arg),
            StmtKind::With { object, body } => {
                self.visit_expr(*object);
                self.visit_stmt(*body);
            }
            StmtKind::Labeled { body, .. } => self.visit_stmt(*body),
            StmtKind::FunctionDecl { func } => self.visit_function(*func),
            StmtKind::ClassDecl { class } => self.visit_class(*class),
            StmtKind::Empty
            | StmtKind::Break { .. }
            | StmtKind::Continue { .. }
            | StmtKind::Debugger => {}
        }
    }
    fn visit_declarators(&mut self, decls: Range) {
        for decl in self.arena.declarators(decls) {
            self.visit_pat(decl.pat);
            self.visit_expr(decl.init);
        }
    }
    fn visit_pat(&mut self, id: PatId) {
        if id.is_none() {
            return;
        }
        match &self.arena.pat(id).kind {
            PatKind::Ident(_) => {}
            PatKind::Array { elems } => {
                for &elem in self.arena.pat_items(*elems) {
                    self.visit_pat(elem);
                }
            }
            PatKind::Object { props } => {
                for prop in self.arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { key, value } => {
                            self.visit_prop_key(*key);
                            self.visit_pat(*value);
                        }
                        PatProp::Shorthand { init, .. } => self.visit_expr(*init),
                        PatProp::Rest(inner) => self.visit_pat(*inner),
                    }
                }
            }
            PatKind::Default { pat, init } => {
                self.visit_pat(*pat);
                self.visit_expr(*init);
            }
            PatKind::Rest(inner) => self.visit_pat(*inner),
        }
    }
    fn visit_prop_key(&mut self, key: PropKey) {
        if let PropKey::Computed(expr) = key {
            self.visit_expr(expr);
        }
    }
    fn visit_function(&mut self, id: FnId) {
        let func = &self.arena.functions[id.0 as usize];
        for &param in self.arena.pat_items(func.params) {
            self.visit_pat(param);
        }
        if !func.expr_body.is_none() {
            self.visit_expr(func.expr_body);
        } else {
            self.visit_stmts(func.body);
        }
    }
    fn visit_class(&mut self, id: ClassId) {
        let class = &self.arena.classes[id.0 as usize];
        self.visit_expr(class.heritage);
        for elem in self.arena.class_elems(class.elems) {
            match elem {
                ClassElementAst::Method { key, func, .. } => {
                    self.visit_prop_key(*key);
                    self.visit_function(*func);
                }
                ClassElementAst::Field { key, value, .. } => {
                    self.visit_prop_key(*key);
                    self.visit_expr(*value);
                }
                ClassElementAst::StaticBlock { body, .. } => self.visit_stmts(*body),
            }
        }
    }
    fn visit_expr(&mut self, id: ExprId) {
        if id.is_none() {
            return;
        }
        match &self.arena.expr(id).kind {
            ExprKind::Number(_)
            | ExprKind::BigInt(_)
            | ExprKind::String(_)
            | ExprKind::RegExp { .. }
            | ExprKind::Boolean(_)
            | ExprKind::Null
            | ExprKind::This
            | ExprKind::Super
            | ExprKind::Identifier(_)
            | ExprKind::PrivateName(_)
            | ExprKind::MetaProperty { .. } => {}
            ExprKind::Array { elems } => {
                for elem in self.arena.array_elems(*elems) {
                    if let ArrayElem::Expr(item) = elem {
                        self.visit_expr(*item);
                    }
                }
            }
            ExprKind::Object { props } => self.visit_object_props(*props),
            ExprKind::Template { parts } => self.visit_template_parts(*parts),
            ExprKind::TaggedTemplate { tag, parts } => {
                self.visit_expr(*tag);
                self.visit_template_parts(*parts);
            }
            ExprKind::Function(func) | ExprKind::Arrow(func) => self.visit_function(*func),
            ExprKind::Class(class) => self.visit_class(*class),
            ExprKind::Unary { arg, .. }
            | ExprKind::Update { arg, .. }
            | ExprKind::Await { arg }
            | ExprKind::Spread { arg }
            | ExprKind::Yield { arg, .. } => self.visit_expr(*arg),
            ExprKind::Binary { left, right, .. } | ExprKind::Logical { left, right, .. } => {
                self.visit_expr(*left);
                self.visit_expr(*right);
            }
            ExprKind::Assign { target, value, .. } => {
                self.visit_expr(*target);
                self.visit_expr(*value);
            }
            ExprKind::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.visit_expr(*test);
                self.visit_expr(*consequent);
                self.visit_expr(*alternate);
            }
            ExprKind::Sequence { items } => self.visit_exprs(*items),
            ExprKind::Member {
                object, property, ..
            } => {
                self.visit_expr(*object);
                if let MemberProp::Expr(expr) = property {
                    self.visit_expr(*expr);
                }
            }
            ExprKind::Call { callee, args, .. } => self.visit_call(*callee, *args),
            ExprKind::New { callee, args } => {
                self.visit_expr(*callee);
                self.visit_exprs(*args);
            }
            ExprKind::ImportCall { args } => self.visit_exprs(*args),
            ExprKind::Paren { inner } => self.visit_expr(*inner),
        }
    }
    fn visit_object_props(&mut self, props: Range) {
        for &prop_id in self.arena.prop_items(props) {
            match &self.arena.props[prop_id.0 as usize] {
                PropAst::Init { key, value, .. } => {
                    self.visit_prop_key(*key);
                    self.visit_expr(*value);
                }
                PropAst::Method { key, func, .. } => {
                    self.visit_prop_key(*key);
                    self.visit_function(*func);
                }
                PropAst::Spread { arg } => self.visit_expr(*arg),
                PropAst::CoverInitialized { init, .. } => self.visit_expr(*init),
            }
        }
    }
    fn visit_template_parts(&mut self, parts: Range) {
        for part in self.arena.template_parts(parts) {
            if let TemplatePart::Expr(expr) = part {
                self.visit_expr(*expr);
            }
        }
    }
    fn visit_call(&mut self, callee: ExprId, args: Range) {
        if self.names_import_scripts(callee) {
            for &arg in self.arena.expr_items(args) {
                let Some(url) = self.literal(arg) else {
                    break;
                };
                self.urls.push(url);
            }
        }
        self.visit_expr(callee);
        self.visit_exprs(args);
    }
    fn names_import_scripts(&self, callee: ExprId) -> bool {
        match &self.arena.expr(callee).kind {
            ExprKind::Identifier(atom) => *atom == self.target,
            ExprKind::Member {
                object,
                property: MemberProp::Ident(atom),
                optional: false,
            } => *atom == self.target && !matches!(self.arena.expr(*object).kind, ExprKind::Super),
            _ => false,
        }
    }
    fn literal(&self, argument: ExprId) -> Option<String> {
        let id = match &self.arena.expr(argument).kind {
            ExprKind::String(id) => *id,
            ExprKind::Template { parts } => {
                let [TemplatePart::Quasi(quasi)] = self.arena.template_parts(*parts) else {
                    return None;
                };
                quasi.cooked?
            }
            _ => return None,
        };
        Some(self.arena.strings.to_lossy_string(id))
    }
}

#[cfg(test)]
mod tests {
    use super::import_scripts_literals;

    fn urls(source: &str) -> Vec<String> {
        import_scripts_literals(source)
    }
    #[test]
    fn lists_literal_arguments_in_source_order() {
        assert_eq!(
            urls(r#"importScripts("a.js", 'b.js'); importScripts(`c.js`);"#),
            ["a.js", "b.js", "c.js"]
        );
        assert_eq!(
            urls(r#"self.importScripts("a.js"); globalThis.importScripts("b.js")"#),
            ["a.js", "b.js"]
        );
        assert_eq!(
            urls(r#"function load() { if (x) importScripts("lazy.js"); }"#),
            ["lazy.js"]
        );
    }
    #[test]
    fn only_calls_named_import_scripts_count() {
        assert!(
            urls(r#"myimportScripts("a.js"); importScripts(); x.importScripts2("b.js")"#)
                .is_empty()
        );
    }
    #[test]
    fn stops_at_the_first_argument_that_is_not_a_literal() {
        assert_eq!(
            urls(r#"importScripts("a.js", base + "b.js", "c.js")"#),
            ["a.js"]
        );
        assert!(urls(r#"importScripts(`${base}a.js`, "b.js")"#).is_empty());
        assert!(urls(r#"importScripts(...list)"#).is_empty());
    }
    #[test]
    fn decodes_escapes_and_skips_comments() {
        assert_eq!(
            urls(
                r#"importScripts(/* lib */ "https:\/\/cdn\/x\u002ejs" // done
    )"#
            ),
            ["https://cdn/x.js"]
        );
        assert_eq!(urls("importScripts(`a\\x2ejs`)"), ["a.js"]);
        assert_eq!(
            urls("importScripts('\\x64.js', '\\u{65}.js', 'a\\\nb.js')"),
            ["d.js", "e.js", "ab.js"]
        );
    }
    #[test]
    fn ignores_calls_in_comments_strings_and_regexes() {
        let source = r#"
            // importScripts("comment.js")
            /* importScripts("block.js") */
            const help = "call importScripts('string.js') first";
            const re = /importScripts("regex.js")/;
            const t = `importScripts("template.js")`;
            importScripts("real.js");
        "#;
        assert_eq!(urls(source), ["real.js"]);
    }
    #[test]
    fn a_script_that_does_not_parse_gives_none() {
        assert!(urls(r#"importScripts("a.js"); let let = 1;"#).is_empty());
    }
    #[test]
    fn deep_nesting_gives_none_instead_of_overflowing() {
        for (open, close) in [("(", ")"), ("[", "]"), ("{", "}"), ("f(", ")"), ("!", "")] {
            let source = format!(
                "importScripts('a.js');{}1{}",
                open.repeat(100_000),
                close.repeat(100_000)
            );
            assert!(urls(&source).is_empty(), "{open}");
        }
        let shallow = format!("importScripts('a.js');{}1{}", "(".repeat(3), ")".repeat(3));
        assert_eq!(urls(&shallow), ["a.js"]);
    }
    #[test]
    fn negative_controls_and_shadowed_bindings() {
        assert!(urls("const u = 'a.js'; importScripts(u);").is_empty());
        assert!(urls(r#"self["importScripts"]("computed.js");"#).is_empty());
        assert!(urls(r#"importScripts(`a${b}c`);"#).is_empty());
        assert!(urls(r#"importScripts(("paren.js"));"#).is_empty());
        assert!(urls(r#"x?.importScripts("opt.js");"#).is_empty());
        assert_eq!(
            urls(r#"function f(importScripts) { importScripts("shadow.js"); }"#),
            ["shadow.js"]
        );
        assert_eq!(
            urls(r#"function f() { const importScripts = other; importScripts("local.js"); }"#),
            ["local.js"]
        );
    }
}
