// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The string literals of a page script whose value is a wasm binary, found with Boa's parser so
//! the engine can bake the modules before the page isolate that compiles them is loaded.

use std::collections::HashSet;
use std::ops::ControlFlow;

use boa_engine::ast::expression::literal::{Literal, LiteralKind, TemplateElement, TemplateLiteral};
use boa_engine::ast::scope::Scope;
use boa_engine::ast::visitor::{VisitWith, Visitor};
use boa_engine::interner::{Interner, Sym};
use boa_engine::parser::{Parser, Source};

// Of the 1 MiB wasm stack, as in `import_scripts`.
const STACK_BUDGET: usize = 768 * 1024;
const WASM_MAGIC: [u16; 4] = [0x00, 0x61, 0x73, 0x6d];

/// The distinct string literals, in source order, whose value starts with the wasm magic and
/// has only code units of at most 0xFF, as bytes. It stops after `max_literals` and skips a
/// literal longer than what is left of `max_bytes`. A script that does not parse, or nests
/// deeper than the stack budget allows, gives none.
pub(crate) fn wasm_module_literals(
    source: &str,
    max_literals: usize,
    max_bytes: usize,
) -> Vec<Vec<u8>> {
    let mut interner = Interner::default();
    let mut parser = Parser::new(Source::from_bytes(source));
    parser.set_stack_budget(STACK_BUDGET);
    let Ok(script) = parser.parse_script(&Scope::new_global(), &mut interner) else {
        return Vec::new();
    };
    let mut finder = Finder {
        interner: &interner,
        seen: HashSet::new(),
        found: Vec::new(),
        max_literals,
        bytes_left: max_bytes,
    };
    let _ = finder.visit_script(&script);
    finder.found
}

struct Finder<'i> {
    interner: &'i Interner,
    // The interner keeps one symbol per distinct value, so this dedupes by content.
    seen: HashSet<Sym>,
    found: Vec<Vec<u8>>,
    max_literals: usize,
    bytes_left: usize,
}

impl Finder<'_> {
    fn take(&mut self, sym: Sym) -> ControlFlow<()> {
        if !self.seen.insert(sym) {
            return ControlFlow::Continue(());
        }
        let units = self.interner.resolve_expect(sym).utf16();
        if !units.starts_with(&WASM_MAGIC)
            || units.len() > self.bytes_left
            || units.iter().any(|&unit| unit > 0xff)
        {
            return ControlFlow::Continue(());
        }
        self.bytes_left -= units.len();
        self.found
            .push(units.iter().map(|&unit| unit as u8).collect());
        if self.found.len() >= self.max_literals {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }
}

impl<'ast> Visitor<'ast> for Finder<'_> {
    type BreakTy = ();

    fn visit_literal(&mut self, node: &'ast Literal) -> ControlFlow<()> {
        match node.kind() {
            LiteralKind::String(sym) => self.take(*sym),
            _ => ControlFlow::Continue(()),
        }
    }

    fn visit_template_literal(&mut self, node: &'ast TemplateLiteral) -> ControlFlow<()> {
        if let [TemplateElement::String(sym)] = node.elements() {
            return self.take(*sym);
        }
        node.visit_with(self)
    }
}
