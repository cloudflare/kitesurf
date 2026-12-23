// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Recursive-descent Pratt parser producing the flat arena AST.

pub mod ast;
mod class;
mod expr;
mod import_scripts;
mod lazy_state;
mod lexer;
mod messages;
mod module;
mod pattern;
mod stmt;
#[cfg(test)]
mod tests;

pub use ast::*;
pub use import_scripts::import_scripts_literals;

use crate::atom::{Atom, AtomTable};
use crate::error::{JsError, Span};
use crate::string::StringArena;
use crate::value::StringId;
use lazy_state::LazyRefs;
use lexer::{Kw, Lexer, LexerState, Punct, Token, TokenKind};
use rustc_hash::FxHashSet;
use smallvec::SmallVec;

/// Base of a private-use range that carries lone surrogates through parser input.
pub(crate) const SURROGATE_PLACEHOLDER_BASE: u32 = 0x10_F000;

fn has_lone_surrogate(units: &[u16]) -> bool {
    let mut index = 0usize;
    while index < units.len() {
        let unit = units[index];
        if (0xD800..=0xDBFF).contains(&unit)
            && let Some(&low) = units.get(index + 1)
            && (0xDC00..=0xDFFF).contains(&low)
        {
            index += 2;
            continue;
        }
        if (0xD800..=0xDFFF).contains(&unit) {
            return true;
        }
        index += 1;
    }
    false
}

/// Returns the parser input for a string, and whether it has placeholders for lone surrogates.
/// Going through UTF-16 for all strings would take as long as reading the tokens.
pub(crate) fn string_source(strings: &StringArena, id: StringId) -> (String, bool) {
    match strings.latin1_to_utf8(id) {
        Some(text) => (text, false),
        None => parser_source(&strings.code_units(id)),
    }
}

/// Converts UTF-16 source units into parser input, mapping lone surrogates only when present.
fn parser_source(units: &[u16]) -> (String, bool) {
    if !has_lone_surrogate(units) {
        return (String::from_utf16_lossy(units), false);
    }
    (crate::names::from_units(units), true)
}

/// Returns the lone surrogate carrying code unit for a placeholder character.
pub(crate) fn surrogate_placeholder_unit(ch: char) -> Option<u16> {
    let cp = ch as u32;
    (SURROGATE_PLACEHOLDER_BASE..SURROGATE_PLACEHOLDER_BASE + 0x800)
        .contains(&cp)
        .then(|| 0xD800 + (cp - SURROGATE_PLACEHOLDER_BASE) as u16)
}

/// Decodes parser text back to UTF-16, restoring lone surrogates from placeholders.
pub(crate) fn parser_units(text: &str) -> Vec<u16> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        if let Some(unit) = surrogate_placeholder_unit(ch) {
            out.push(unit);
        } else {
            let mut buf = [0u16; 2];
            out.extend_from_slice(ch.encode_utf16(&mut buf));
        }
    }
    out
}

/// Compact parser error handle; boxed only on failure to keep Ok returns small.
pub(crate) struct PError(Box<JsError>);

impl PError {
    #[inline]
    pub(crate) fn syntax(message: impl Into<String>, span: Span) -> Self {
        Self(Box::new(JsError::syntax(message, span)))
    }

    pub(crate) fn new(kind: crate::error::ErrorKind, message: impl Into<String>) -> Self {
        Self(Box::new(JsError::new(kind, message)))
    }

    pub(crate) fn with_span(mut self, span: Span) -> Self {
        self.0.span = Some(span);
        self
    }

    /// Whether the compiler gave up only because it ran out of registers.
    pub(crate) fn is_register_limit(&self) -> bool {
        use crate::compiler::spill::{OUT_OF_LOCALS, OUT_OF_REGISTERS};
        [OUT_OF_REGISTERS, OUT_OF_LOCALS].contains(&self.0.message.as_str())
    }

    pub(crate) fn into_inner(self) -> JsError {
        *self.0
    }
}

impl From<JsError> for PError {
    fn from(error: JsError) -> Self {
        Self(Box::new(error))
    }
}

type PResult<T> = Result<T, PError>;

/// Maximum prefix/right-assoc chain operators. Chains parse iteratively; the AST still
/// recurses in the compiler, whose wasm32 limit is measured at 3874 unary / 5168 `**` nodes.
pub(crate) const MAX_CHAIN_LENGTH: u32 = 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) struct FuncContext {
    /// Inside a non-arrow function or class initializer, where `new.target` is allowed.
    pub(crate) in_function: bool,
    /// Inside a class field initializer or static block, where `arguments` is not.
    pub(crate) class_init: bool,
    pub(crate) in_generator: bool,
    pub(crate) allow_await: bool,
    pub(crate) await_reserved: bool,
    pub(crate) yield_reserved: bool,
    pub(crate) allow_super: bool,
    pub(crate) allow_super_call: bool,
    pub(crate) in_arrow: bool,
    pub(crate) in_loop: u16,
    pub(crate) in_switch: u16,
    pub(crate) allow_return: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ScopeEnter {
    pub(crate) strict: bool,
    pub(crate) is_async: bool,
    pub(crate) is_generator: bool,
    pub(crate) is_arrow: bool,
    pub(crate) allow_super: bool,
    pub(crate) allow_super_call: bool,
    pub(crate) allow_return: bool,
}

pub(crate) struct SavedContext {
    strict: bool,
    ctx: FuncContext,
    labels: SmallVec<[(Atom, bool); 4]>,
    label_names: FxHashSet<Atom>,
    allow_in: bool,
    module_top_level: bool,
    mentions_arguments: bool,
    mentions_new_target: bool,
    has_direct_eval: bool,
    has_var: bool,
    inner_is_arrow: bool,
    lazy_depth: u16,
    lazy_refs_len: u32,
    lazy_flags: u8,
}

#[derive(Clone)]
pub(crate) struct Checkpoint {
    lexer: LexerState,
    cur: Token,
    prev_end: u32,
    arena: ArenaMark,
    depth: u32,
    strict: bool,
    ctx: FuncContext,
    labels: SmallVec<[(Atom, bool); 4]>,
    label_names: FxHashSet<Atom>,
    allow_in: bool,
    module_top_level: bool,
    mentions_arguments: bool,
    mentions_new_target: bool,
    has_direct_eval: bool,
    has_var: bool,
    lazy_refs_len: u32,
    lazy_depth: u16,
    lazy_flags: u8,
}

pub(crate) struct Parser<'a> {
    pub(crate) source: &'a str,
    pub(crate) atoms: &'a mut AtomTable,
    pub(crate) lexer: Lexer<'a>,
    pub(crate) cur: Token,
    pub(crate) prev_end: u32,
    pub(crate) arena: AstArena,
    pub(crate) strict: bool,
    pub(crate) is_module: bool,
    pub(crate) module_top_level: bool,
    pub(crate) ctx: FuncContext,
    pub(crate) allow_in: bool,
    pub(crate) depth: u32,
    pub(crate) labels: SmallVec<[(Atom, bool); 4]>,
    pub(crate) label_names: FxHashSet<Atom>,
    pub(crate) mentions_arguments: bool,
    pub(crate) mentions_new_target: bool,
    pub(crate) has_direct_eval: bool,
    pub(crate) has_var: bool,
    pub(crate) eval_privates: Vec<Atom>,
    pub(crate) failed_arrows: FxHashSet<u64>,
    pub(crate) decode_surrogates: bool,
    pub(crate) proposals: bool,
    pub(crate) lazy_refs: Option<Box<LazyRefs>>,
    pub(crate) lazy_depth: u32,
    pub(crate) has_dynamic: bool,
    pub(crate) has_with: bool,
    pub(crate) has_private: bool,
    /// Set by syntax that may be an error depending on what comes later or on what is around it:
    /// private names, `{ a = 1 }` and `__proto__`. See `validate_program`.
    pub(crate) check_expressions: bool,
}

/// Parses a script with the given initial strictness.
pub fn parse_script(source: &str, atoms: &mut AtomTable, strict: bool) -> Result<Program, JsError> {
    parse_script_inner(source, atoms, strict, EvalRules::default()).map_err(PError::into_inner)
}

/// Parses a script, enabling or disabling proposal syntax.
pub fn parse_script_with_proposals(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    proposals: bool,
) -> Result<Program, JsError> {
    let rules = EvalRules {
        proposals,
        ..EvalRules::default()
    };
    parse_script_inner(source, atoms, strict, rules).map_err(PError::into_inner)
}

/// What direct eval or lazy function source may name, taken from enclosing code.
#[derive(Clone, Default)]
pub(crate) struct EvalRules {
    pub(crate) allow_super: bool,
    pub(crate) allow_super_call: bool,
    pub(crate) allow_new_target: bool,
    pub(crate) class_init: bool,
    pub(crate) privates: Vec<Atom>,
    pub(crate) decode_surrogates: bool,
    pub(crate) is_module: bool,
    pub(crate) await_reserved: bool,
    pub(crate) yield_reserved: bool,
    pub(crate) proposals: bool,
}

pub(crate) fn parse_direct_eval(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: EvalRules,
) -> Result<Program, JsError> {
    parse_script_inner(source, atoms, strict, rules).map_err(PError::into_inner)
}

pub(crate) fn parse_script_rules(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: EvalRules,
) -> Result<Program, JsError> {
    parse_script_inner(source, atoms, strict, rules).map_err(PError::into_inner)
}

fn parse_script_inner(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: EvalRules,
) -> PResult<Program> {
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new(source, atoms, strict, rules.is_module)?;
    parser.ctx.allow_super = rules.allow_super;
    parser.ctx.allow_super_call = rules.allow_super_call;
    parser.ctx.in_function = rules.allow_new_target || rules.class_init;
    parser.ctx.class_init = rules.class_init;
    parser.ctx.await_reserved |= rules.await_reserved;
    parser.ctx.yield_reserved |= rules.yield_reserved;
    parser.eval_privates = rules.privates;
    parser.decode_surrogates = rules.decode_surrogates;
    parser.proposals = rules.proposals;
    parser.parse_script_program()
}

/// Parses the text of an expression that compiled before, to name it in an error message.
pub(crate) fn parse_site_text(text: &str, atoms: &mut AtomTable) -> Option<(AstArena, ExprId)> {
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new(text, atoms, false, false).ok()?;
    parser.ctx.in_function = true;
    parser.ctx.allow_super = true;
    parser.ctx.allow_super_call = true;
    parser.ctx.allow_await = true;
    let expr = parser.parse_expression().ok()?;
    (parser.prev_end as usize == text.len()).then(|| (std::mem::take(&mut parser.arena), expr))
}

/// Parses an ES module (always strict).
pub fn parse_module(source: &str, atoms: &mut AtomTable) -> Result<Program, JsError> {
    parse_module_inner(source, atoms, false).map_err(PError::into_inner)
}

/// Parses an ES module, enabling or disabling proposal syntax.
pub fn parse_module_with_proposals(
    source: &str,
    atoms: &mut AtomTable,
    proposals: bool,
) -> Result<Program, JsError> {
    parse_module_inner(source, atoms, proposals).map_err(PError::into_inner)
}

fn parse_module_inner(source: &str, atoms: &mut AtomTable, proposals: bool) -> PResult<Program> {
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new(source, atoms, true, true)?;
    parser.proposals = proposals;
    parser.parse_module_program()
}

/// Parses statements of a function body (without surrounding braces).
pub fn parse_function_body(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    is_async: bool,
    is_generator: bool,
) -> Result<Program, JsError> {
    parse_function_body_inner(source, atoms, strict, is_async, is_generator)
        .map_err(PError::into_inner)
}

fn parse_function_body_inner(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    is_async: bool,
    is_generator: bool,
) -> PResult<Program> {
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new(source, atoms, strict, false)?;
    parser.enter_function_scope(ScopeEnter {
        strict,
        is_async,
        is_generator,
        is_arrow: false,
        allow_super: false,
        allow_super_call: false,
        allow_return: true,
    });
    let (stmts, had_use_strict) = parser.parse_statement_list(false)?;
    let body = parser.arena.append_stmts(&stmts);
    let _ = had_use_strict;
    let program = Program {
        arena: parser.arena,
        body,
        module_body: Range::EMPTY,
        is_module: false,
        strict: parser.strict,
    };
    pattern::validate_program(&program, parser.atoms, &[], parser.check_expressions)?;
    Ok(program)
}

/// Parses `(function (<params>\n) {\n<body>\n})` for `new Function` in one pass.
/// Checking the body braces rejects parameters or bodies that close the wrapper early.
pub(crate) fn parse_dynamic_function(
    source: &str,
    atoms: &mut AtomTable,
    proposals: bool,
    expected_body_open: u32,
) -> Result<Program, JsError> {
    parse_dynamic_function_inner(source, atoms, proposals, expected_body_open)
        .map_err(PError::into_inner)
}
fn parse_dynamic_function_inner(
    source: &str,
    atoms: &mut AtomTable,
    proposals: bool,
    expected_body_open: u32,
) -> PResult<Program> {
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new(source, atoms, false, false)?;
    parser.proposals = proposals;
    parser.parse_dynamic_function_program(expected_body_open)
}

impl<'a> Parser<'a> {
    pub(crate) fn new(
        source: &'a str,
        atoms: &'a mut AtomTable,
        strict: bool,
        is_module: bool,
    ) -> PResult<Self> {
        if source.len() > u32::MAX as usize {
            return Err(PError::syntax(
                "Source exceeds maximum parser input size",
                Span::new(0, 0),
            ));
        }
        atoms.reserve(source.len() / 256);
        let mut lexer = if is_module {
            Lexer::new_module(source)
        } else {
            Lexer::new(source)
        };
        let cur = lexer.next_token()?;
        let ctx = FuncContext {
            in_function: false,
            class_init: false,
            in_generator: false,
            allow_await: is_module,
            await_reserved: is_module,
            yield_reserved: strict || is_module,
            allow_super: false,
            allow_super_call: false,
            in_arrow: false,
            in_loop: 0,
            in_switch: 0,
            allow_return: false,
        };
        Ok(Self {
            source,
            atoms,
            lexer,
            cur,
            prev_end: 0,
            arena: AstArena::with_source_hint(source.len()),
            strict: strict || is_module,
            is_module,
            module_top_level: true,
            ctx,
            allow_in: true,
            depth: 0,
            labels: SmallVec::new(),
            label_names: FxHashSet::default(),
            mentions_arguments: false,
            mentions_new_target: false,
            has_direct_eval: false,
            has_var: false,
            eval_privates: Vec::new(),
            failed_arrows: FxHashSet::default(),
            decode_surrogates: false,
            proposals: false,
            lazy_refs: None,
            lazy_depth: 0,
            has_dynamic: false,
            has_with: false,
            has_private: false,
            check_expressions: false,
        })
    }

    fn parse_script_program(&mut self) -> PResult<Program> {
        let (stmts, _) = self.parse_statement_list(false)?;
        let single_expr = match stmts.as_slice() {
            [stmt] => match self.arena.stmt(*stmt).kind {
                StmtKind::Expr { expr } => Some(expr),
                _ => None,
            },
            _ => None,
        };
        if let Some(expr) = single_expr
            && self.source.len() < crate::compiler::lazy_store::MIN_LAZY_EVAL_SOURCE
        {
            self.mark_immediate_callee(expr);
        }
        let body = self.arena.append_stmts(&stmts);
        let program = Program {
            arena: std::mem::take(&mut self.arena),
            body,
            module_body: Range::EMPTY,
            is_module: false,
            strict: self.strict,
        };
        let (privates, check) = (&self.eval_privates, self.check_expressions);
        pattern::validate_program(&program, self.atoms, privates, check)?;
        Ok(program)
    }

    fn parse_dynamic_function_program(&mut self, expected_body_open: u32) -> PResult<Program> {
        let invalid = |span| PError::syntax("invalid function constructor source", span);
        let open_paren = self.expect_punct(Punct::LParen)?;
        let fn_start = self.expect_kw(Kw::Function)?.start;
        let saved = self.enter_function_scope(ScopeEnter {
            strict: false,
            is_async: false,
            is_generator: false,
            is_arrow: false,
            allow_super: false,
            allow_super_call: false,
            allow_return: true,
        });
        let params = self.parse_formal_parameters()?;
        if !self.at_punct(Punct::LBrace) || self.cur.span.start != expected_body_open {
            return Err(invalid(self.cur.span));
        }
        let (body_range, had_use_strict, body_span) = self.parse_function_body_block()?;
        let expected_close = (self.source.len() - 1) as u32;
        if body_span.end != expected_close {
            return Err(invalid(body_span));
        }
        let final_strict = self.strict;
        self.validate_params(&params, final_strict, false, had_use_strict)?;
        let mentions_arguments = self.mentions_arguments;
        let mentions_new_target = self.mentions_new_target;
        let has_direct_eval = self.has_direct_eval;
        let has_var = self.has_var;
        let mut lazy = self.function_lazy_bits(true);
        if self.source.len() < crate::compiler::lazy_store::MIN_LAZY_EVAL_SOURCE {
            lazy.set(LazyBits::IMMEDIATE);
        }
        let lazy_refs = self.restore_scope(saved);
        let fn_span = Span::new(fn_start, body_span.end);
        let func = self.arena.push_function(FunctionAst {
            name: None,
            params: params.range,
            body: body_range,
            expr_body: ExprId::NONE,
            strict: final_strict,
            is_async: false,
            is_generator: false,
            is_arrow: false,
            kind: FunctionKind::Expression,
            span: fn_span,
            mentions_arguments,
            mentions_new_target,
            has_direct_eval,
            has_var,
            lazy,
            lazy_refs,
        });
        let inner = self.arena.push_expr(ExprKind::Function(func), fn_span);
        let close_paren = self.expect_punct(Punct::RParen)?;
        if !self.at_eof() || close_paren.end != self.source.len() as u32 {
            return Err(invalid(self.cur.span));
        }
        let expr_span = Span::new(open_paren.start, close_paren.end);
        let expr = self.arena.push_expr(ExprKind::Paren { inner }, expr_span);
        let stmt = self.arena.push_stmt(StmtKind::Expr { expr }, expr_span);
        let body = self.arena.append_stmts(&[stmt]);
        let program = Program {
            arena: std::mem::take(&mut self.arena),
            body,
            module_body: Range::EMPTY,
            is_module: false,
            strict: false,
        };
        pattern::validate_program(&program, self.atoms, &[], self.check_expressions)?;
        Ok(program)
    }

    fn parse_module_program(&mut self) -> PResult<Program> {
        let items = self.parse_module_statement_list()?;
        let module_body = self.arena.append_module_items(&items);
        let program = Program {
            arena: std::mem::take(&mut self.arena),
            body: Range::EMPTY,
            module_body,
            is_module: true,
            strict: true,
        };
        pattern::validate_program(&program, self.atoms, &[], self.check_expressions)?;
        Ok(program)
    }

    pub(crate) fn enter_function_scope(&mut self, enter: ScopeEnter) -> SavedContext {
        let saved = SavedContext {
            strict: self.strict,
            ctx: self.ctx,
            labels: std::mem::take(&mut self.labels),
            label_names: std::mem::take(&mut self.label_names),
            allow_in: self.allow_in,
            module_top_level: self.module_top_level,
            mentions_arguments: self.mentions_arguments,
            mentions_new_target: self.mentions_new_target,
            has_direct_eval: self.has_direct_eval,
            has_var: self.has_var,
            inner_is_arrow: enter.is_arrow,
            lazy_depth: self.lazy_depth as u16,
            lazy_refs_len: self.lazy_refs_len(),
            lazy_flags: self.lazy_flags(),
        };
        self.mentions_arguments = false;
        self.mentions_new_target = false;
        self.has_direct_eval = false;
        self.has_var = false;
        self.enter_lazy_scope();
        self.has_dynamic = false;
        self.has_with = false;
        self.has_private = false;
        let outer_allow_await = self.ctx.allow_await;
        let outer_await_reserved = self.ctx.await_reserved;
        let outer_yield_reserved = self.ctx.yield_reserved || self.ctx.in_generator;
        let outer_super = self.ctx.allow_super;
        let outer_super_call = self.ctx.allow_super_call;
        self.strict = enter.strict;
        self.allow_in = true;
        self.module_top_level = false;
        let _ = outer_allow_await;
        self.ctx = FuncContext {
            in_function: !enter.is_arrow || self.ctx.in_function,
            class_init: enter.is_arrow && self.ctx.class_init,
            in_generator: if enter.is_arrow {
                false
            } else {
                enter.is_generator
            },
            allow_await: if enter.is_arrow {
                false
            } else {
                enter.is_async
            },
            await_reserved: if enter.is_arrow {
                enter.is_async || outer_await_reserved
            } else {
                enter.is_async || self.is_module
            },
            yield_reserved: if enter.is_arrow {
                outer_yield_reserved
            } else {
                enter.strict || enter.is_generator
            },
            allow_super: if enter.is_arrow {
                outer_super
            } else {
                enter.allow_super
            },
            allow_super_call: if enter.is_arrow {
                outer_super_call
            } else {
                enter.allow_super_call
            },
            in_arrow: enter.is_arrow,
            in_loop: 0,
            in_switch: 0,
            allow_return: enter.allow_return,
        };
        saved
    }

    pub(crate) fn enter_arrow_body_context(&mut self, is_async: bool) {
        self.ctx.in_generator = false;
        self.ctx.allow_await = is_async;
        self.ctx.await_reserved = is_async || self.is_module;
        self.ctx.yield_reserved = false;
        self.ctx.allow_return = true;
        self.ctx.in_loop = 0;
        self.ctx.in_switch = 0;
    }

    pub(crate) fn restore_scope(&mut self, saved: SavedContext) -> Range {
        // Direct eval in an arrow can name `arguments` and `new.target`, which resolve outside
        // the arrow; the enclosing function must store both so the arrow can capture them.
        let inner_mentions_arguments = self.mentions_arguments || self.has_direct_eval;
        let inner_mentions_new_target = self.mentions_new_target || self.has_direct_eval;
        let inner_dynamic =
            self.has_dynamic || self.has_direct_eval || self.has_with || self.has_private;
        let inner_with = self.has_with;
        let inner_private = self.has_private;
        let saved_dynamic = saved.lazy_flags & 1 != 0;
        let saved_with = saved.lazy_flags & 2 != 0;
        let saved_private = saved.lazy_flags & 4 != 0;
        let saved_depth = u32::from(saved.lazy_depth);
        let saved_refs_len = saved.lazy_refs_len as usize;
        self.strict = saved.strict;
        self.ctx = saved.ctx;
        self.labels = saved.labels;
        self.label_names = saved.label_names;
        self.allow_in = saved.allow_in;
        self.module_top_level = saved.module_top_level;
        self.mentions_arguments =
            saved.mentions_arguments || (saved.inner_is_arrow && inner_mentions_arguments);
        self.mentions_new_target =
            saved.mentions_new_target || (saved.inner_is_arrow && inner_mentions_new_target);
        self.has_direct_eval = saved.has_direct_eval;
        self.has_var = saved.has_var;
        self.has_dynamic = saved_dynamic || inner_dynamic;
        self.has_with = saved_with || inner_with;
        self.has_private = saved_private || inner_private;
        self.finish_lazy_scope(saved_depth, saved_refs_len, saved.inner_is_arrow)
    }
    pub(crate) fn checkpoint(&mut self) -> Checkpoint {
        Checkpoint {
            lexer: self.lexer.state(),
            cur: self.cur,
            prev_end: self.prev_end,
            arena: self.arena.mark(),
            depth: self.depth,
            strict: self.strict,
            ctx: self.ctx,
            labels: self.labels.clone(),
            label_names: self.label_names.clone(),
            allow_in: self.allow_in,
            module_top_level: self.module_top_level,
            mentions_arguments: self.mentions_arguments,
            mentions_new_target: self.mentions_new_target,
            has_direct_eval: self.has_direct_eval,
            has_var: self.has_var,
            lazy_refs_len: self.checkpoint_lazy_len(),
            lazy_depth: self.lazy_depth as u16,
            lazy_flags: self.lazy_flags(),
        }
    }
    pub(crate) fn restore_checkpoint(&mut self, cp: Checkpoint) {
        self.lexer.restore(cp.lexer);
        self.cur = cp.cur;
        self.prev_end = cp.prev_end;
        self.arena.rewind(cp.arena);
        self.depth = cp.depth;
        self.strict = cp.strict;
        self.ctx = cp.ctx;
        self.labels = cp.labels;
        self.label_names = cp.label_names;
        self.allow_in = cp.allow_in;
        self.module_top_level = cp.module_top_level;
        self.mentions_arguments = cp.mentions_arguments;
        self.mentions_new_target = cp.mentions_new_target;
        self.has_direct_eval = cp.has_direct_eval;
        self.has_var = cp.has_var;
        let cp_depth = u32::from(cp.lazy_depth);
        let cp_refs_len = cp.lazy_refs_len as usize;
        self.restore_lazy_checkpoint(cp_depth, cp_refs_len);
        self.has_dynamic = cp.lazy_flags & 1 != 0;
        self.has_with = cp.lazy_flags & 2 != 0;
        self.has_private = cp.lazy_flags & 4 != 0;
    }

    #[inline]
    pub(crate) fn bump(&mut self) -> PResult<Span> {
        let prev = self.cur;
        self.prev_end = prev.span.end;
        self.lexer.next_token_into(&mut self.cur)?;
        Ok(prev.span)
    }

    #[inline]
    pub(crate) fn at_eof(&self) -> bool {
        matches!(self.cur.kind, TokenKind::Eof)
    }

    #[inline]
    pub(crate) fn at_punct(&self, p: Punct) -> bool {
        matches!(self.cur.kind, TokenKind::Punct(q) if q == p)
    }

    #[inline]
    pub(crate) fn at_kw(&self, k: Kw) -> bool {
        matches!(self.cur.kind, TokenKind::Keyword(q) if q == k)
    }

    #[inline]
    pub(crate) fn at_ident(&self) -> bool {
        matches!(self.cur.kind, TokenKind::Ident { .. })
    }

    pub(crate) fn at_contextual(&self, name: &str) -> bool {
        if !matches!(self.cur.kind, TokenKind::Ident { has_escape: false }) {
            return false;
        }
        self.slice(self.cur.span) == name
    }

    pub(crate) fn slice(&self, span: Span) -> &'a str {
        let start = span.start as usize;
        let end = span.end as usize;
        &self.source[start..end]
    }

    #[inline]
    pub(crate) fn eat_punct(&mut self, p: Punct) -> PResult<bool> {
        if self.at_punct(p) {
            self.bump()?;
            return Ok(true);
        }
        Ok(false)
    }

    #[inline]
    pub(crate) fn expect_punct(&mut self, p: Punct) -> PResult<Span> {
        if self.at_punct(p) {
            return self.bump();
        }
        Err(self.unexpected())
    }

    #[inline]
    pub(crate) fn eat_kw(&mut self, k: Kw) -> PResult<bool> {
        if self.at_kw(k) {
            self.bump()?;
            return Ok(true);
        }
        Ok(false)
    }

    #[inline]
    pub(crate) fn expect_kw(&mut self, k: Kw) -> PResult<Span> {
        if self.at_kw(k) {
            return self.bump();
        }
        Err(self.unexpected())
    }

    pub(crate) fn eat_contextual(&mut self, name: &str) -> PResult<bool> {
        if self.at_contextual(name) {
            self.bump()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn peek(&mut self) -> PResult<Token> {
        let state = self.lexer.state();
        let token = self.lexer.next_token();
        self.lexer.restore(state);
        token
    }

    pub(crate) fn expect_semicolon(&mut self) -> PResult<()> {
        if self.at_punct(Punct::Semicolon) {
            self.bump()?;
            return Ok(());
        }
        if self.at_eof() || self.at_punct(Punct::RBrace) || self.cur.line_terminator_before {
            return Ok(());
        }
        Err(self.unfinished_statement())
    }

    pub(crate) fn intern_ident_span(&mut self, span: Span, has_escape: bool) -> PResult<Atom> {
        if !has_escape {
            return Ok(self.atoms.intern(self.slice(span)));
        }
        let text = lexer::decode_identifier(self.source, span)?;
        Ok(self.atoms.intern(&text))
    }

    pub(crate) fn intern_text(&mut self, text: &str) -> Atom {
        self.atoms.intern(text)
    }

    pub(crate) fn atom_text(&self, atom: Atom) -> &str {
        self.atoms.resolve(atom).unwrap_or("")
    }

    pub(crate) fn atom_is(&self, atom: Atom, text: &str) -> bool {
        self.atom_text(atom) == text
    }

    #[inline]
    pub(crate) fn push_depth(&mut self, span: Span) -> PResult<()> {
        self.depth += 1;
        if !crate::nesting::check_level(self.depth) {
            self.depth -= 1;
            return Err(self.depth_limit_error(span));
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn depth_limit_error(&self, span: Span) -> PError {
        PError::new(
            crate::nesting::limit_error_kind(),
            "Maximum parser nesting depth exceeded",
        )
        .with_span(span)
    }

    #[inline]
    pub(crate) fn pop_depth(&mut self) {
        self.depth -= 1;
    }

    pub(crate) fn current_is_string_token(&self) -> bool {
        matches!(self.cur.kind, TokenKind::String)
    }
}

fn kw_name(k: Kw) -> &'static str {
    match k {
        Kw::Break => "break",
        Kw::Case => "case",
        Kw::Catch => "catch",
        Kw::Class => "class",
        Kw::Const => "const",
        Kw::Continue => "continue",
        Kw::Debugger => "debugger",
        Kw::Default => "default",
        Kw::Delete => "delete",
        Kw::Do => "do",
        Kw::Else => "else",
        Kw::Enum => "enum",
        Kw::Export => "export",
        Kw::Extends => "extends",
        Kw::False => "false",
        Kw::Finally => "finally",
        Kw::For => "for",
        Kw::Function => "function",
        Kw::If => "if",
        Kw::Import => "import",
        Kw::In => "in",
        Kw::Instanceof => "instanceof",
        Kw::New => "new",
        Kw::Null => "null",
        Kw::Return => "return",
        Kw::Super => "super",
        Kw::Switch => "switch",
        Kw::This => "this",
        Kw::Throw => "throw",
        Kw::True => "true",
        Kw::Try => "try",
        Kw::Typeof => "typeof",
        Kw::Var => "var",
        Kw::Void => "void",
        Kw::While => "while",
        Kw::With => "with",
    }
}

fn punct_name(p: Punct) -> &'static str {
    match p {
        Punct::LBrace => "{",
        Punct::RBrace => "}",
        Punct::LParen => "(",
        Punct::RParen => ")",
        Punct::LBracket => "[",
        Punct::RBracket => "]",
        Punct::Dot => ".",
        Punct::Ellipsis => "...",
        Punct::Semicolon => ";",
        Punct::Comma => ",",
        Punct::Lt => "<",
        Punct::Gt => ">",
        Punct::Le => "<=",
        Punct::Ge => ">=",
        Punct::EqEq => "==",
        Punct::Neq => "!=",
        Punct::EqEqEq => "===",
        Punct::NeqEq => "!==",
        Punct::Plus => "+",
        Punct::Minus => "-",
        Punct::Star => "*",
        Punct::Slash => "/",
        Punct::Percent => "%",
        Punct::StarStar => "**",
        Punct::PlusPlus => "++",
        Punct::MinusMinus => "--",
        Punct::Shl => "<<",
        Punct::Shr => ">>",
        Punct::Ushr => ">>>",
        Punct::BitAnd => "&",
        Punct::BitOr => "|",
        Punct::BitXor => "^",
        Punct::Not => "!",
        Punct::Tilde => "~",
        Punct::AndAnd => "&&",
        Punct::OrOr => "||",
        Punct::Question => "?",
        Punct::QuestionQuestion => "??",
        Punct::QuestionDot => "?.",
        Punct::Colon => ":",
        Punct::Arrow => "=>",
        Punct::Assign => "=",
        Punct::PlusAssign => "+=",
        Punct::MinusAssign => "-=",
        Punct::StarAssign => "*=",
        Punct::SlashAssign => "/=",
        Punct::PercentAssign => "%=",
        Punct::StarStarAssign => "**=",
        Punct::ShlAssign => "<<=",
        Punct::ShrAssign => ">>=",
        Punct::UshrAssign => ">>>=",
        Punct::BitAndAssign => "&=",
        Punct::BitOrAssign => "|=",
        Punct::BitXorAssign => "^=",
        Punct::AndAndAssign => "&&=",
        Punct::OrOrAssign => "||=",
        Punct::NullishAssign => "??=",
    }
}
