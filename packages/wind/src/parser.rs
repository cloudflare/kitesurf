// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Recursive-descent Pratt parser producing the flat arena AST.

pub mod ast;
mod class;
pub(crate) mod decl_scope;
mod expr;
mod ident_cache;
mod import_scripts;
mod lazy_state;
mod lexer;
pub(crate) mod skip_scan;
mod messages;
mod module;
mod pattern;
pub(crate) mod preparse;
mod stmt;
#[cfg(test)]
mod tests;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

pub use ast::*;
pub use import_scripts::import_scripts_literals;

use crate::atom::{Atom, AtomTable};
use crate::error::{JsError, Span};
use crate::string::StringArena;
use crate::value::StringId;
pub(crate) use lazy_state::{LazyRefs, parse_script_rules_with_scratch};
use lexer::{Kw, Lexer, LexerState, Punct, Token, TokenKind};
use smallvec::SmallVec;

use crate::small_map::SmallSet;
use stmt::FunctionSpec;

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

pub(crate) fn is_well_formed_utf16(units: &[u16]) -> bool {
    !has_lone_surrogate(units)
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

/// Compact parser error handle; the inner `JsError` is boxed to keep `Ok` returns small.
#[derive(Debug)]
pub(crate) struct PError(JsError);

impl PError {
    #[inline]
    pub(crate) fn syntax(message: impl Into<String>, span: Span) -> Self {
        Self(JsError::syntax(message, span))
    }

    pub(crate) fn new(kind: crate::error::ErrorKind, message: impl Into<String>) -> Self {
        Self(JsError::new(kind, message))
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
        self.0
    }
}

impl From<JsError> for PError {
    fn from(error: JsError) -> Self {
        Self(error)
    }
}

type PResult<T> = Result<T, PError>;

#[derive(Clone, Copy, Debug, Default)]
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
    pub(crate) bind_arguments: bool,
}

impl ScopeEnter {
    /// A plain function scope: no `super` and `return` allowed.
    pub(crate) fn new(strict: bool, is_async: bool, is_generator: bool) -> Self {
        Self {
            strict,
            is_async,
            is_generator,
            is_arrow: false,
            allow_super: false,
            allow_super_call: false,
            allow_return: true,
            bind_arguments: true,
        }
    }
}

#[derive(Clone)]
pub(crate) struct SavedContext {
    strict: bool,
    ctx: FuncContext,
    labels: Vec<(Atom, bool)>,
    label_names: SmallVec<[Atom; 4]>,
    allow_in: bool,
    module_top_level: bool,
    top_level_code: bool,
    has_top_level_await: bool,
    mentions_arguments: bool,
    mentions_new_target: bool,
    has_direct_eval: bool,
    has_var: bool,
    inner_is_arrow: bool,
    lazy_depth: u16,
    lazy_scopes_len: u16,
    lazy_refs_len: u32,
    lazy_declared_len: u32,
    lazy_vars_len: u32,
    lazy_top_flags: u8,
    lazy_flags: u8,
}

#[derive(Clone)]
pub(crate) struct Checkpoint {
    lexer: LexerState,
    cur: Token,
    prev_end: u32,
    arena: ArenaMark,
    depth: u32,
    saved: SavedContext,
    private_uses_len: u32,
    pending_obj_errors_len: u32,
    var_scopes_len: u32,
}

#[derive(Clone, Copy)]
pub(crate) enum ObjEarlyError {
    CoverInit(Span),
    DupProto(Span),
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
    pub(crate) top_level_code: bool,
    pub(crate) has_top_level_await: bool,
    pub(crate) ctx: FuncContext,
    pub(crate) allow_in: bool,
    pub(crate) depth: u32,
    pub(crate) safe_depth: u32,
    pub(crate) floor: u32,
    pub(crate) initial_safe: u32,
    pub(crate) labels: Vec<(Atom, bool)>,
    pub(crate) label_names: SmallVec<[Atom; 4]>,
    pub(crate) mentions_arguments: bool,
    pub(crate) mentions_new_target: bool,
    pub(crate) mentions_super: bool,
    pub(crate) has_direct_eval: bool,
    pub(crate) has_var: bool,
    pub(crate) eval_privates: Vec<Atom>,
    pub(crate) failed_arrows: SmallSet<u64>,
    pub(crate) arrow_cache: expr::ArrowCache,
    pub(crate) brace_ends: crate::collections::FxHashMap<u32, u32>,
    pub(crate) decode_surrogates: bool,
    pub(crate) proposals: bool,
    pub(crate) skip_lazy_blocks: bool,
    pub(crate) skip_lazy_refs: bool,
    pub(crate) preparse_min_bytes: u32,
    pub(crate) preparse_nested_only: bool,
    pub(crate) in_direct_eval: bool,
    pub(crate) lazy_refs: Option<Box<LazyRefs>>,
    pub(crate) lazy_depth: u32,
    pub(crate) lazy_user: u32,
    pub(crate) ident_cache_epoch: u16,
    pub(crate) has_dynamic: bool,
    pub(crate) has_with: bool,
    pub(crate) has_private: bool,
    /// Private name uses recorded during parsing, checked when the program is finished.
    pub(crate) private_uses: Vec<(Atom, Span)>,
    /// Object literal early errors that an assignment target may yet cancel.
    pub(crate) pending_obj_errors: Vec<(ExprId, ObjEarlyError)>,
    /// Earliest scope error of a construct that cannot return one.
    pub(crate) pending_scope_error: Option<PError>,
    /// Var declarations tracked per open scope as they are parsed.
    pub(crate) var_scopes: decl_scope::VarScopeTracker,
}

/// Parses a script with the given initial strictness.
pub fn parse_script(source: &str, atoms: &mut AtomTable, strict: bool) -> Result<Program, JsError> {
    parse_script_rules(source, atoms, strict, EvalRules::default())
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
    parse_script_rules(source, atoms, strict, rules)
}

/// Parses a script with proposal syntax and zero-AST preparsing above `preparse_min_bytes`.
pub fn parse_script_with_lazy(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    proposals: bool,
    preparse_min_bytes: u32,
) -> Result<Program, JsError> {
    let rules = EvalRules {
        proposals,
        preparse_min_bytes,
        ..EvalRules::default()
    };
    parse_script_rules(source, atoms, strict, rules)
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
    pub(crate) skip_lazy_blocks: bool,
    pub(crate) skip_lazy_refs: bool,
    pub(crate) preparse_min_bytes: u32,
    pub(crate) in_direct_eval: bool,
    pub(crate) in_indirect_eval: bool,
    pub(crate) source_text: Option<crate::compiler::bytecode::SourceText>,
}

pub(crate) fn parse_script_rules(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: EvalRules,
) -> Result<Program, JsError> {
    parse_script_inner(source, atoms, strict, rules, false).map_err(PError::into_inner)
}

#[cfg(test)]
pub(crate) use self::parse_script_rules as parse_direct_eval;

pub(super) fn parse_script_inner(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: EvalRules,
    nested: bool,
) -> PResult<Program> {
    parse_script_inner_with_scratch(source, atoms, strict, rules, nested, None)
}

pub(super) fn parse_script_inner_with_scratch(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: EvalRules,
    nested: bool,
    arena: Option<AstArena>,
) -> PResult<Program> {
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new_with_scratch(source, atoms, strict, rules.is_module, arena, None)?;
    parser.ctx.allow_super = rules.allow_super;
    parser.ctx.allow_super_call = rules.allow_super_call;
    parser.ctx.in_function = rules.allow_new_target || rules.class_init;
    parser.ctx.class_init = rules.class_init;
    parser.ctx.await_reserved |= rules.await_reserved;
    parser.ctx.yield_reserved |= rules.yield_reserved;
    parser.preparse_min_bytes = preparse::entry_min_bytes(&rules, source.len(), nested);
    if let Some(source_text) = rules.source_text {
        parser.arena.strings.attach_source(source_text);
    }
    parser.preparse_nested_only = nested;
    parser.eval_privates = rules.privates;
    parser.decode_surrogates = rules.decode_surrogates;
    parser.proposals = rules.proposals;
    parser.skip_lazy_blocks = rules.skip_lazy_blocks;
    parser.skip_lazy_refs = rules.skip_lazy_refs;
    parser.in_direct_eval = rules.in_direct_eval;
    let (result, lazy_refs) = parser.into_script_program();
    drop(lazy_refs);
    result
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
    (parser.prev_end as usize == text.len()).then(|| (core::mem::take(&mut parser.arena), expr))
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
    parser.into_module_program()
}

/// Syntactic form compiled by the dynamic function constructors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DynamicFunctionKind {
    Normal,
    Async,
    Generator,
    AsyncGenerator,
}

impl DynamicFunctionKind {
    pub(crate) const fn is_async(self) -> bool {
        matches!(self, Self::Async | Self::AsyncGenerator)
    }

    pub(crate) const fn is_generator(self) -> bool {
        matches!(self, Self::Generator | Self::AsyncGenerator)
    }
}

/// Options for parsing a dynamic function constructor wrapper with reusable scratch storage.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DynamicFunctionParse {
    pub(crate) proposals: bool,
    pub(crate) expected_body_open: u32,
    pub(crate) kind: DynamicFunctionKind,
    pub(crate) skip_lazy_refs: bool,
}

/// Parses any dynamic function constructor wrapper (`Function`, `AsyncFunction`,
/// `GeneratorFunction`, `AsyncGeneratorFunction`) with strict body-brace boundary checks.
pub(crate) fn parse_dynamic_function_kind_with_scratch(
    source: &str,
    atoms: &mut AtomTable,
    opts: DynamicFunctionParse,
    arena: Option<AstArena>,
    lazy_refs: &mut Option<Box<LazyRefs>>,
) -> Result<(Program, FnId), JsError> {
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new_with_scratch(source, atoms, false, false, arena, lazy_refs.take())
        .map_err(PError::into_inner)?;
    parser.proposals = opts.proposals;
    parser.skip_lazy_refs = opts.skip_lazy_refs;
    parser.skip_lazy_blocks = opts.skip_lazy_refs;
    let (result, refs) =
        parser.into_dynamic_function_program_kind(opts.expected_body_open, opts.kind);
    *lazy_refs = refs;
    result.map_err(PError::into_inner)
}

impl<'a> Parser<'a> {
    pub(crate) fn new(
        source: &'a str,
        atoms: &'a mut AtomTable,
        strict: bool,
        is_module: bool,
    ) -> PResult<Self> {
        Self::new_with_scratch(source, atoms, strict, is_module, None, None)
    }

    fn parse_script_body(&mut self) -> PResult<Range> {
        self.var_scopes.push();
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
            self.mark_immediate_function(expr);
        }
        let body = self.arena.append_stmts(&stmts);
        let expr_error = self.take_pending_expr_error(&self.eval_privates);
        self.check_top_level_scope(&stmts, expr_error)?;
        Ok(body)
    }

    fn into_script_program(mut self) -> (PResult<Program>, Option<Box<LazyRefs>>) {
        let body = match self.parse_script_body() {
            Ok(body) => body,
            Err(err) => return (Err(err), self.lazy_refs),
        };
        let Self {
            arena,
            lazy_refs,
            strict,
            ..
        } = self;
        let program = Program {
            arena,
            body,
            module_body: Range::EMPTY,
            is_module: false,
            strict,
            has_top_level_await: false,
        };
        (Ok(program), lazy_refs)
    }

    fn parse_dynamic_function_body(
        &mut self,
        expected_body_open: u32,
        kind: DynamicFunctionKind,
    ) -> PResult<(Range, FnId)> {
        let invalid = |span| PError::syntax("invalid function constructor source", span);
        let open_paren = self.expect_punct(Punct::LParen)?;
        let fn_start = if kind.is_async() {
            if !self.at_contextual("async") {
                return Err(invalid(self.cur.span));
            }
            let start = self.cur.span.start;
            self.bump()?;
            self.expect_kw(Kw::Function)?;
            start
        } else {
            self.expect_kw(Kw::Function)?.start
        };
        if kind.is_generator() {
            self.expect_punct(Punct::Star)?;
        }
        let saved =
            self.enter_function_scope(ScopeEnter::new(false, kind.is_async(), kind.is_generator()));
        let params = self.parse_formal_parameters()?;
        if !self.at_punct(Punct::LBrace) || self.cur.span.start != expected_body_open {
            return Err(invalid(self.cur.span));
        }
        self.push_lazy_body_scope();
        let (body_range, had_use_strict, body_span) = self.parse_function_body_block()?;
        if body_span.end != (self.source.len() - 1) as u32 {
            return Err(invalid(body_span));
        }
        let final_strict = self.strict;
        self.validate_params(&params, final_strict, false, had_use_strict)?;
        let fn_span = Span::new(fn_start, body_span.end);
        let func = self.finish_function(
            FunctionSpec {
                name: None,
                params: params.range,
                body: body_range,
                expr_body: ExprId::NONE,
                strict: final_strict,
                is_async: kind.is_async(),
                is_generator: kind.is_generator(),
                kind: FunctionKind::Expression,
                span: fn_span,
                lazy_allowed: true,
                preparsed: false,
                no_refs: false,
            },
            saved,
        );
        if let Some(error) = self.take_pending_scope_error() {
            return Err(error);
        }
        if self.source.len() < crate::compiler::lazy_store::MIN_LAZY_EVAL_SOURCE {
            self.arena.functions[func.0 as usize]
                .lazy
                .set(LazyBits::IMMEDIATE);
        }
        let inner = self.arena.push_expr(ExprKind::Function(func), fn_span);
        let close_paren = self.expect_punct(Punct::RParen)?;
        if !self.at_eof() || close_paren.end != self.source.len() as u32 {
            return Err(invalid(self.cur.span));
        }
        let expr_span = Span::new(open_paren.start, close_paren.end);
        let expr = self.arena.push_expr(ExprKind::Paren { inner }, expr_span);
        let stmt = self.arena.push_stmt(StmtKind::Expr { expr }, expr_span);
        let stmts = [stmt];
        let body = self.arena.append_stmts(&stmts);
        let expr_error = self.take_pending_expr_error(&[]);
        self.check_top_level_scope(&stmts, expr_error)?;
        Ok((body, func))
    }

    fn into_dynamic_function_program_kind(
        mut self,
        expected_body_open: u32,
        kind: DynamicFunctionKind,
    ) -> (PResult<(Program, FnId)>, Option<Box<LazyRefs>>) {
        let (body, func) = match self.parse_dynamic_function_body(expected_body_open, kind) {
            Ok(parsed) => parsed,
            Err(err) => return (Err(err), self.lazy_refs),
        };
        let Self {
            arena, lazy_refs, ..
        } = self;
        let program = Program {
            arena,
            body,
            module_body: Range::EMPTY,
            is_module: false,
            strict: false,
            has_top_level_await: false,
        };
        (Ok((program, func)), lazy_refs)
    }

    fn into_module_program(mut self) -> PResult<Program> {
        self.var_scopes.push();
        let items = self.parse_module_statement_list()?;
        let module_body = self.arena.append_module_items(&items);
        let expr_error = self.take_pending_expr_error(&[]);
        self.check_module_scope(&items, expr_error)?;
        let has_top_level_await = self.has_top_level_await;
        let Self { arena, .. } = self;
        Ok(Program {
            arena,
            body: Range::EMPTY,
            module_body,
            is_module: true,
            strict: true,
            has_top_level_await,
        })
    }

    pub(crate) fn enter_function_scope(&mut self, enter: ScopeEnter) -> SavedContext {
        let labels = core::mem::take(&mut self.labels);
        let label_names = core::mem::take(&mut self.label_names);
        let saved = self.snapshot(labels, label_names, enter.is_arrow);
        self.mentions_arguments = false;
        self.mentions_new_target = false;
        self.mentions_super = false;
        self.has_direct_eval = false;
        self.has_var = false;
        self.enter_lazy_scope();
        if !enter.is_arrow {
            self.declare_lazy_specials(enter.bind_arguments);
        }
        self.has_dynamic = false;
        self.has_with = false;
        self.has_private = false;
        let outer_await_reserved = self.ctx.await_reserved;
        let outer_yield_reserved = self.ctx.yield_reserved || self.ctx.in_generator;
        let outer_super = self.ctx.allow_super;
        let outer_super_call = self.ctx.allow_super_call;
        self.strict = enter.strict;
        self.allow_in = true;
        self.module_top_level = false;
        self.top_level_code = false;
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
    fn snapshot(
        &self,
        labels: Vec<(Atom, bool)>,
        label_names: SmallVec<[Atom; 4]>,
        inner_is_arrow: bool,
    ) -> SavedContext {
        let (lazy_scopes_len, lazy_refs_len, lazy_declared_len, lazy_vars_len, lazy_top_flags) =
            self.lazy_lens();
        SavedContext {
            strict: self.strict,
            ctx: self.ctx,
            labels,
            label_names,
            allow_in: self.allow_in,
            module_top_level: self.module_top_level,
            top_level_code: self.top_level_code,
            has_top_level_await: self.has_top_level_await,
            mentions_arguments: self.mentions_arguments,
            mentions_new_target: self.mentions_new_target,
            has_direct_eval: self.has_direct_eval,
            has_var: self.has_var,
            inner_is_arrow,
            lazy_depth: self.lazy_depth as u16,
            lazy_scopes_len,
            lazy_refs_len,
            lazy_declared_len,
            lazy_vars_len,
            lazy_top_flags,
            lazy_flags: self.lazy_flags(),
        }
    }
    /// Restores the fields a function scope and a checkpoint share, returning the lazy state.
    fn restore_common(
        &mut self,
        saved: SavedContext,
    ) -> (u32, (usize, usize, usize, usize, u8), u8) {
        self.strict = saved.strict;
        self.ctx = saved.ctx;
        self.labels = saved.labels;
        self.label_names = saved.label_names;
        self.allow_in = saved.allow_in;
        self.module_top_level = saved.module_top_level;
        self.top_level_code = saved.top_level_code;
        self.has_top_level_await = saved.has_top_level_await;
        self.mentions_arguments = saved.mentions_arguments;
        self.mentions_new_target = saved.mentions_new_target;
        self.has_direct_eval = saved.has_direct_eval;
        self.has_var = saved.has_var;
        let lazy_lens = (
            saved.lazy_scopes_len as usize,
            saved.lazy_refs_len as usize,
            saved.lazy_declared_len as usize,
            saved.lazy_vars_len as usize,
            saved.lazy_top_flags,
        );
        (u32::from(saved.lazy_depth), lazy_lens, saved.lazy_flags)
    }
    pub(crate) fn restore_scope(
        &mut self,
        saved: SavedContext,
        body: Range,
        sloppy: bool,
        own_name: Option<Atom>,
    ) -> Range {
        // Direct eval in an arrow can name `arguments` and `new.target`, which resolve outside
        // the arrow; the enclosing function must store both so the arrow can capture them.
        let inner_mentions_arguments = self.mentions_arguments || self.has_direct_eval;
        let inner_mentions_new_target = self.mentions_new_target || self.has_direct_eval;
        let is_arrow = saved.inner_is_arrow;
        self.restore_scope_flags(saved.lazy_flags, is_arrow);
        let (depth, _lazy_lens, _flags) = self.restore_common(saved);
        self.mentions_arguments |= is_arrow && inner_mentions_arguments;
        self.mentions_new_target |= is_arrow && inner_mentions_new_target;
        self.finish_lazy_function_scope(depth, body, sloppy, own_name, is_arrow)
    }
    pub(crate) fn checkpoint(&mut self) -> Checkpoint {
        let labels = self.labels.clone();
        let label_names = self.label_names.clone();
        Checkpoint {
            lexer: self.lexer.state(),
            cur: self.cur,
            prev_end: self.prev_end,
            arena: self.arena.mark(),
            depth: self.depth,
            saved: self.snapshot(labels, label_names, false),
            private_uses_len: self.private_uses.len() as u32,
            pending_obj_errors_len: self.pending_obj_errors.len() as u32,
            var_scopes_len: self.var_scopes.depth() as u32,
        }
    }
    pub(crate) fn restore_checkpoint(&mut self, cp: Checkpoint) {
        self.lexer.restore(cp.lexer);
        self.cur = cp.cur;
        self.prev_end = cp.prev_end;
        self.arena.rewind(cp.arena);
        self.private_uses.truncate(cp.private_uses_len as usize);
        self.pending_obj_errors
            .truncate(cp.pending_obj_errors_len as usize);
        self.var_scopes.truncate(cp.var_scopes_len as usize);
        self.depth = cp.depth;
        self.clamp_safe_depth();
        let (depth, (scopes_len, refs_len, declared_len, vars_len, top_flags), flags) =
            self.restore_common(cp.saved);
        self.restore_lazy_checkpoint(
            depth,
            scopes_len,
            refs_len,
            declared_len,
            vars_len,
            top_flags,
        );
        self.restore_checkpoint_flags(flags);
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
        self.cur.kind == TokenKind::Eof
    }
    #[inline]
    pub(crate) fn at_punct(&self, p: Punct) -> bool {
        self.cur.kind == p
    }
    #[inline]
    pub(crate) fn at_kw(&self, k: Kw) -> bool {
        self.cur.kind == k
    }
    #[inline]
    pub(crate) fn at_ident(&self) -> bool {
        self.cur.kind.is_ident()
    }
    #[inline]
    pub(crate) fn at_contextual(&self, name: &str) -> bool {
        self.cur.kind == TokenKind::Ident && self.span_bytes(self.cur.span) == name.as_bytes()
    }
    /// Whether the current token is the contextual keyword `async`, usually without a compare.
    #[inline]
    pub(crate) fn at_async_keyword(&self) -> bool {
        let span = self.cur.span;
        span.end - span.start == 5
            && self.source.as_bytes().get(span.start as usize) == Some(&b'a')
            && self.at_contextual("async")
    }
    /// The source bytes of a span, with a bounds check only, for comparing against fixed words.
    #[inline]
    pub(crate) fn span_bytes(&self, span: Span) -> &'a [u8] {
        let start = span.start as usize;
        let end = span.end as usize;
        self.source.as_bytes().get(start..end).unwrap_or(&[])
    }
    #[inline]
    pub(crate) fn slice(&self, span: Span) -> &'a str {
        let start = span.start as usize;
        let end = span.end as usize;
        debug_assert!(start <= end && end <= self.source.len());
        debug_assert!(self.source.is_char_boundary(start) && self.source.is_char_boundary(end));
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
    #[inline]
    pub(crate) fn intern_ident_span(&mut self, span: Span, has_escape: bool) -> PResult<Atom> {
        if !has_escape {
            return Ok(self.intern_plain_ident(span));
        }
        self.intern_ident_escaped(span)
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn intern_ident_escaped(&mut self, span: Span) -> PResult<Atom> {
        let text = lexer::decode_identifier(self.source, span)?;
        Ok(self.atoms.intern(&text))
    }
    /// Interns the name of a private identifier token, without its leading `#`.
    pub(crate) fn intern_private_name(&mut self, token: Token, has_escape: bool) -> PResult<Atom> {
        let inner = Span::new(token.span.start + 1, token.span.end);
        if has_escape {
            return self.intern_ident_span(inner, true);
        }
        Ok(self.atoms.intern(self.slice(inner)))
    }
    pub(crate) fn atom_text(&self, atom: Atom) -> &str {
        self.atoms.resolve(atom).unwrap_or("")
    }
    pub(crate) fn atom_is(&self, atom: Atom, text: &str) -> bool {
        self.atom_text(atom) == text
    }
    /// Builds a `MetaProperty` expression from the names of its two halves.
    pub(crate) fn push_meta(&mut self, meta: &str, property: &str, span: Span) -> ExprId {
        let meta = self.atoms.intern(meta);
        let property = self.atoms.intern(property);
        self.arena
            .push_expr(ExprKind::MetaProperty { meta, property }, span)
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
        _ => "",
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
        _ => "",
    }
}
