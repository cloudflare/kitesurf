// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The literal URLs a classic worker script passes to `importScripts`, found with Boa's parser
//! so the engine can fetch them before V8 runs the script.

use std::ops::ControlFlow;

use boa_engine::ast::expression::access::{PropertyAccess, PropertyAccessField};
use boa_engine::ast::expression::literal::{LiteralKind, TemplateElement};
use boa_engine::ast::expression::Call;
use boa_engine::ast::scope::Scope;
use boa_engine::ast::visitor::{VisitWith, Visitor};
use boa_engine::ast::Expression;
use boa_engine::interner::{Interner, Sym};
use boa_engine::parser::{Parser, Source};

// Of the 1 MiB wasm stack; the walks over the tree after the parse use the rest. In a release
// build this parses about 150 nested parentheses or 450 nested blocks.
const STACK_BUDGET: usize = 768 * 1024;

/// The string-literal arguments of each `importScripts(...)` or `<object>.importScripts(...)`
/// call, in source order, up to the first argument of any other kind. A script that does not
/// parse, or nests deeper than the stack budget allows, gives none.
pub(crate) fn import_scripts_literals(source: &str) -> Vec<String> {
    let mut interner = Interner::default();
    let mut parser = Parser::new(Source::from_bytes(source));
    parser.set_stack_budget(STACK_BUDGET);
    let Ok(script) = parser.parse_script(&Scope::new_global(), &mut interner) else {
        return Vec::new();
    };
    let name = interner.get_or_intern("importScripts");
    let mut finder = Finder {
        interner: &interner,
        name,
        urls: Vec::new(),
    };
    let _ = finder.visit_script(&script);
    finder.urls
}

struct Finder<'i> {
    interner: &'i Interner,
    name: Sym,
    urls: Vec<String>,
}

impl Finder<'_> {
    fn names_import_scripts(&self, callee: &Expression) -> bool {
        match callee {
            Expression::Identifier(id) => id.sym() == self.name,
            Expression::PropertyAccess(PropertyAccess::Simple(access)) => {
                matches!(access.field(), PropertyAccessField::Const(id) if id.sym() == self.name)
            }
            _ => false,
        }
    }

    fn literal(&self, argument: &Expression) -> Option<String> {
        let sym = match argument {
            Expression::Literal(literal) => match literal.kind() {
                LiteralKind::String(sym) => *sym,
                _ => return None,
            },
            Expression::TemplateLiteral(template) => match template.elements() {
                [TemplateElement::String(sym)] => *sym,
                _ => return None,
            },
            _ => return None,
        };
        Some(self.interner.resolve_expect(sym).to_string())
    }
}

impl<'ast> Visitor<'ast> for Finder<'_> {
    type BreakTy = ();

    fn visit_call(&mut self, node: &'ast Call) -> ControlFlow<()> {
        if self.names_import_scripts(node.function()) {
            for argument in node.args() {
                let Some(url) = self.literal(argument) else {
                    break;
                };
                self.urls.push(url);
            }
        }
        node.visit_with(self)
    }
}
