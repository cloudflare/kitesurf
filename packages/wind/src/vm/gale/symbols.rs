// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Symbols that a page makes. Compiled code needs the shapes of objects with such a property before
//! the page made the symbol. So it is made first, and the page gets it when it asks for a new one
//! with that description. Nobody has seen it by then, so the page cannot tell. A visit that makes
//! them in another order has objects of other shapes than compiled code knows, and is only slower.
use rustc_hash::FxHashMap;

use crate::value::{StringId, SymbolId};
use crate::vm::Vm;

/// Before the number of a well-known symbol, or the text for another one. The records and the link
/// data have it where other properties have their name.
const SYMBOL: char = '\u{F8FF}';
/// A page that makes more than this uses them as data, not as names.
const MOST: usize = 1000;

#[derive(Clone, Debug, Default)]
pub(super) struct Symbols {
    /// How many symbols with the same description the page has made.
    made: FxHashMap<String, u32>,
    names: FxHashMap<SymbolId, String>,
    /// Those that the page has not asked for yet.
    waiting: FxHashMap<String, SymbolId>,
}

impl Vm {
    /// A new symbol for the page. `registered` is for `Symbol.for`.
    pub(crate) fn make_symbol(
        &mut self,
        description: Option<StringId>,
        registered: bool,
    ) -> SymbolId {
        if self.gale.mode == super::Mode::Off || self.gale.symbols.names.len() >= MOST {
            return self.heap.alloc_symbol(description, registered);
        }
        let text = description.map(|id| self.heap.strings.to_rust_string_lossy(id));
        let kind = match (&text, registered) {
            (None, _) => '-',
            (_, true) => '!',
            _ => '+',
        };
        let text = format!("{kind}{}", text.unwrap_or_default());
        let symbols = &mut self.gale.symbols;
        let before = symbols.made.entry(text.clone()).or_insert(0);
        let name = format!("{SYMBOL}{before}{text}");
        *before += 1;
        // A lone surrogate looks like any other in the text, so the symbol keeps its own.
        let found = symbols
            .waiting
            .remove(&name)
            .filter(|_| !text.contains('\u{FFFD}'));
        let id = found.unwrap_or_else(|| self.heap.alloc_symbol(description, registered));
        self.gale.symbols.names.insert(id, name);
        id
    }

    /// What another visit can find this symbol by.
    pub(super) fn symbol_name(&self, id: SymbolId) -> Option<String> {
        if id.is_well_known() {
            return Some(format!("{SYMBOL}{}", id.0));
        }
        self.gale.symbols.names.get(&id).cloned()
    }
    /// The symbol with a name from `symbol_name`, or `None` for the name of another property.
    pub(super) fn symbol_named(&mut self, name: &str) -> Option<SymbolId> {
        let rest = name.strip_prefix(SYMBOL)?;
        if let Ok(id) = rest.parse() {
            return Some(SymbolId(id));
        }
        if let Some(&id) = self.gale.symbols.waiting.get(name) {
            return Some(id);
        }
        let text = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        let (kind, text) = text.split_at_checked(1)?;
        let description = (kind != "-").then(|| self.heap.strings.intern_str(text));
        let id = self.heap.alloc_symbol(description, kind == "!");
        // Compiled code knows its number.
        self.heap.pin_symbol(id);
        let symbols = &mut self.gale.symbols;
        symbols.waiting.insert(name.to_owned(), id);
        symbols.names.insert(id, name.to_owned());
        Some(id)
    }
}
pub(super) fn is_symbol_name(name: &str) -> bool {
    name.starts_with(SYMBOL)
}
