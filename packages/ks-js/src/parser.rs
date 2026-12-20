// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Recursive-descent Pratt parser producing the flat arena AST.

pub mod ast;
mod class;
mod expr;
mod import_scripts;
mod lexer;
mod module;
mod pattern;
mod stmt;
#[cfg(test)]
mod tests;

pub use ast::*;
pub use import_scripts::import_scripts_literals;

use crate::atom::{Atom, AtomTable};
use crate::error::{JsError, Span};
use lexer::{Kw, Lexer, LexerState, Punct, Token, TokenKind};
use smallvec::SmallVec;

/// Maximum parser recursion depth protecting the 1 MiB Wasm stack.
pub const MAX_PARSE_DEPTH: u32 = 256;

#[derive(Clone, Copy, Debug)]
pub(crate) struct FuncContext {
    pub(crate) in_function: bool,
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
}

pub(crate) struct SavedContext {
    strict: bool,
    ctx: FuncContext,
    labels: SmallVec<[(Atom, bool); 4]>,
    allow_in: bool,
    module_top_level: bool,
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
    allow_in: bool,
    module_top_level: bool,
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
}

/// Parses a script with the given initial strictness.
pub fn parse_script(source: &str, atoms: &mut AtomTable, strict: bool) -> Result<Program, JsError> {
    let mut parser = Parser::new(source, atoms, strict, false)?;
    parser.parse_script_program()
}

/// Parses an ES module (always strict).
pub fn parse_module(source: &str, atoms: &mut AtomTable) -> Result<Program, JsError> {
    let mut parser = Parser::new(source, atoms, true, true)?;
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
    pattern::validate_program(&program.arena, &program)?;
    Ok(program)
}

impl<'a> Parser<'a> {
    pub(crate) fn new(
        source: &'a str,
        atoms: &'a mut AtomTable,
        strict: bool,
        is_module: bool,
    ) -> Result<Self, JsError> {
        if source.len() > u32::MAX as usize {
            return Err(JsError::syntax(
                "Source exceeds maximum parser input size",
                Span::new(0, 0),
            ));
        }
        let mut lexer = Lexer::new(source);
        let cur = lexer.next_token()?;
        let ctx = FuncContext {
            in_function: false,
            in_generator: false,
            allow_await: is_module,
            await_reserved: is_module,
            yield_reserved: strict || is_module,
            allow_super: false,
            allow_super_call: false,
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
            arena: AstArena::new(),
            strict: strict || is_module,
            is_module,
            module_top_level: is_module,
            ctx,
            allow_in: true,
            depth: 0,
            labels: SmallVec::new(),
        })
    }

    fn parse_script_program(&mut self) -> Result<Program, JsError> {
        let (stmts, _) = self.parse_statement_list(false)?;
        let body = self.arena.append_stmts(&stmts);
        let program = Program {
            arena: std::mem::take(&mut self.arena),
            body,
            module_body: Range::EMPTY,
            is_module: false,
            strict: self.strict,
        };
        pattern::validate_program(&program.arena, &program)?;
        Ok(program)
    }

    fn parse_module_program(&mut self) -> Result<Program, JsError> {
        let items = self.parse_module_statement_list()?;
        let module_body = self.arena.append_module_items(&items);
        let program = Program {
            arena: std::mem::take(&mut self.arena),
            body: Range::EMPTY,
            module_body,
            is_module: true,
            strict: true,
        };
        pattern::validate_program(&program.arena, &program)?;
        Ok(program)
    }

    pub(crate) fn enter_function_scope(&mut self, enter: ScopeEnter) -> SavedContext {
        let saved = SavedContext {
            strict: self.strict,
            ctx: self.ctx,
            labels: std::mem::take(&mut self.labels),
            allow_in: self.allow_in,
            module_top_level: self.module_top_level,
        };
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
            in_function: true,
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
        self.ctx.in_function = true;
        self.ctx.in_generator = false;
        self.ctx.allow_await = is_async;
        self.ctx.await_reserved = is_async || self.is_module;
        self.ctx.yield_reserved = false;
        self.ctx.allow_return = true;
        self.ctx.in_loop = 0;
        self.ctx.in_switch = 0;
    }

    pub(crate) fn restore_scope(&mut self, saved: SavedContext) {
        self.strict = saved.strict;
        self.ctx = saved.ctx;
        self.labels = saved.labels;
        self.allow_in = saved.allow_in;
        self.module_top_level = saved.module_top_level;
    }

    pub(crate) fn checkpoint(&mut self) -> Checkpoint {
        Checkpoint {
            lexer: self.lexer.state(),
            cur: self.cur.clone(),
            prev_end: self.prev_end,
            arena: self.arena.mark(),
            depth: self.depth,
            strict: self.strict,
            ctx: self.ctx,
            labels: self.labels.clone(),
            allow_in: self.allow_in,
            module_top_level: self.module_top_level,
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
        self.allow_in = cp.allow_in;
        self.module_top_level = cp.module_top_level;
    }

    #[inline]
    pub(crate) fn bump(&mut self) -> Result<Token, JsError> {
        let prev = self.cur.clone();
        self.prev_end = prev.span.end;
        self.cur = self.lexer.next_token()?;
        Ok(prev)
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

    pub(crate) fn eat_punct(&mut self, p: Punct) -> Result<bool, JsError> {
        if self.at_punct(p) {
            self.bump()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn expect_punct(&mut self, p: Punct) -> Result<Span, JsError> {
        if self.at_punct(p) {
            return Ok(self.bump()?.span);
        }
        Err(JsError::syntax(
            format!("Expected '{}'", punct_name(p)),
            self.cur.span,
        ))
    }

    pub(crate) fn eat_kw(&mut self, k: Kw) -> Result<bool, JsError> {
        if self.at_kw(k) {
            self.bump()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn expect_kw(&mut self, k: Kw) -> Result<Span, JsError> {
        if self.at_kw(k) {
            return Ok(self.bump()?.span);
        }
        Err(JsError::syntax(
            format!("Expected '{}'", kw_name(k)),
            self.cur.span,
        ))
    }

    pub(crate) fn eat_contextual(&mut self, name: &str) -> Result<bool, JsError> {
        if self.at_contextual(name) {
            self.bump()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn peek(&mut self) -> Result<Token, JsError> {
        let state = self.lexer.state();
        let token = self.lexer.next_token();
        self.lexer.restore(state);
        token
    }

    pub(crate) fn expect_semicolon(&mut self) -> Result<(), JsError> {
        if self.at_punct(Punct::Semicolon) {
            self.bump()?;
            return Ok(());
        }
        if self.at_eof() || self.at_punct(Punct::RBrace) || self.cur.line_terminator_before {
            return Ok(());
        }
        Err(JsError::syntax("Expected ';'", self.cur.span))
    }

    pub(crate) fn intern_ident_span(
        &mut self,
        span: Span,
        has_escape: bool,
    ) -> Result<Atom, JsError> {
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

    pub(crate) fn push_depth(&mut self, span: Span) -> Result<(), JsError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            self.depth -= 1;
            return Err(JsError::syntax(
                "Maximum parser nesting depth exceeded",
                span,
            ));
        }
        Ok(())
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
