// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Recursive-descent Pratt parser producing the flat arena AST.

pub mod ast;
mod class;
pub(crate) mod decl_scope;
mod expr;
mod import_scripts;
mod lazy_state;
mod lexer;
pub(crate) mod skip_scan;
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
pub(crate) use lazy_state::{LazyRefs, parse_script_rules_with_scratch};
use lexer::{Kw, Lexer, LexerState, Punct, Token, TokenKind};
use smallvec::SmallVec;

use crate::small_map::SmallSet;
use stmt::FunctionSpec;

/// Base of a private-use range that carries lone surrogates through parser input.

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

/// Converts UTF-16 source units into parser input, mapping lone surrogates only when present.
    if !has_lone_surrogate(units) {
        return (String::from_utf16_lossy(units), false);
    }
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
    lazy_refs_len: u32,
    lazy_declared_len: u32,
    lazy_vars_len: u32,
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
    pub(crate) labels: Vec<(Atom, bool)>,
    pub(crate) label_names: SmallVec<[Atom; 4]>,
    pub(crate) mentions_arguments: bool,
    pub(crate) mentions_new_target: bool,
    pub(crate) has_direct_eval: bool,
    pub(crate) has_var: bool,
    pub(crate) eval_privates: Vec<Atom>,
    pub(crate) failed_arrows: SmallSet<u64>,
    pub(crate) arrow_cache: expr::ArrowCache,
    pub(crate) decode_surrogates: bool,
    pub(crate) proposals: bool,
    pub(crate) preparse_min_bytes: u32,
    pub(crate) lazy_refs: Option<Box<LazyRefs>>,
    pub(crate) lazy_depth: u32,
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
    pub(crate) preparse_min_bytes: u32,
}

pub(crate) fn parse_script_rules(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: EvalRules,
) -> Result<Program, JsError> {
}

pub(crate) use self::parse_script_rules as parse_direct_eval;

    rules: EvalRules,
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
    let _nesting = crate::nesting::start();
    let mut parser = Parser::new_with_scratch(source, atoms, strict, rules.is_module, arena, None)?;
    parser.ctx.allow_super = rules.allow_super;
    parser.ctx.allow_super_call = rules.allow_super_call;
    parser.ctx.in_function = rules.allow_new_target || rules.class_init;
    parser.ctx.class_init = rules.class_init;
    parser.ctx.await_reserved |= rules.await_reserved;
    parser.ctx.yield_reserved |= rules.yield_reserved;
    parser.eval_privates = rules.privates;
    parser.decode_surrogates = rules.decode_surrogates;
    parser.proposals = rules.proposals;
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
    opts: DynamicFunctionParse,
    arena: Option<AstArena>,
    lazy_refs: &mut Option<Box<LazyRefs>>,
    let mut parser = Parser::new_with_scratch(source, atoms, false, false, arena, lazy_refs.take())
        .map_err(PError::into_inner)?;
    parser.proposals = opts.proposals;
    parser.skip_lazy_refs = opts.skip_lazy_refs;
    parser.skip_lazy_blocks = opts.skip_lazy_refs;
    let (result, refs) =
        parser.into_dynamic_function_program_kind(opts.expected_body_open, opts.kind);
    *lazy_refs = refs;
impl<'a> Parser<'a> {
    pub(crate) fn new(
        source: &'a str,
        atoms: &'a mut AtomTable,
        strict: bool,
        is_module: bool,
    ) -> PResult<Self> {
    }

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
        }
        let body = self.arena.append_stmts(&stmts);
        let expr_error = self.take_pending_expr_error(&self.eval_privates);
        self.check_top_level_scope(&stmts, expr_error)?;
            body,
            module_body: Range::EMPTY,
            is_module: false,
            has_top_level_await: false,
    }

    fn parse_dynamic_function_body(
        &mut self,
        expected_body_open: u32,
        kind: DynamicFunctionKind,
    ) -> PResult<(Range, FnId)> {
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
        if body_span.end != (self.source.len() - 1) as u32 {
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
            },
            saved,
        );
        if let Some(error) = self.take_pending_scope_error() {
            return Err(error);
        }
            self.arena.functions[func.0 as usize]
                .lazy
                .set(LazyBits::IMMEDIATE);
        let stmts = [stmt];
        let body = self.arena.append_stmts(&stmts);
        let expr_error = self.take_pending_expr_error(&[]);
        self.check_top_level_scope(&stmts, expr_error)?;
    fn into_dynamic_function_program_kind(
        kind: DynamicFunctionKind,
        let (body, func) = match self.parse_dynamic_function_body(expected_body_open, kind) {
            has_top_level_await: false,
        self.var_scopes.push();
        let items = self.parse_module_statement_list()?;
        let module_body = self.arena.append_module_items(&items);
        let expr_error = self.take_pending_expr_error(&[]);
        self.check_module_scope(&items, expr_error)?;
        let has_top_level_await = self.has_top_level_await;
        Ok(Program {
            body: Range::EMPTY,
            module_body,
            is_module: true,
            strict: true,
            has_top_level_await,
        })
    }

    pub(crate) fn enter_function_scope(&mut self, enter: ScopeEnter) -> SavedContext {
        let saved = self.snapshot(labels, label_names, enter.is_arrow);
        self.mentions_arguments = false;
        self.mentions_new_target = false;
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
            lazy_refs_len,
            lazy_declared_len,
            lazy_vars_len,
            lazy_flags: self.lazy_flags(),
        }
    }
    /// Restores the fields a function scope and a checkpoint share, returning the lazy state.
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
            saved.lazy_refs_len as usize,
            saved.lazy_declared_len as usize,
            saved.lazy_vars_len as usize,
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
    }
    #[inline]
    pub(crate) fn at_punct(&self, p: Punct) -> bool {
    }
    #[inline]
    pub(crate) fn at_kw(&self, k: Kw) -> bool {
    }
    #[inline]
    pub(crate) fn at_ident(&self) -> bool {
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
            && self.at_contextual("async")
    }
    /// The source bytes of a span, with a bounds check only, for comparing against fixed words.
    #[inline]
    pub(crate) fn span_bytes(&self, span: Span) -> &'a [u8] {
        let start = span.start as usize;
        let end = span.end as usize;
        self.source.as_bytes().get(start..end).unwrap_or(&[])
    }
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
