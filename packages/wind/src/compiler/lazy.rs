// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared lazy-compilation snapshot state and function-slice source helpers.

#![forbid(unsafe_code)]

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::compiler::bytecode::{ChunkArena, ChunkMark};
use crate::error::{ErrorKind, Span};
use crate::parser::PError as CError;
use crate::parser::ast::{ClassElementAst, ExprKind, FnId, Program, PropAst, StmtKind};

/// Parent compiler scope snapshot recorded when a function body was deferred.
#[derive(Clone, Debug)]
pub(crate) struct LazyParentSnapshot {
    pub(crate) strict: bool,
    pub(crate) class_init: bool,
    pub(crate) super_call: bool,
    pub(crate) scopes: Vec<alloc::sync::Arc<crate::compiler::scope::ScopeSnapshot>>,
    pub(crate) dynamic_scopes: Vec<crate::compiler::dynamic_scope::DynamicScope>,
    pub(crate) eval: crate::compiler::dynamic_scope::EvalState,
    pub(crate) const_regs: Vec<(u8, crate::value::Value)>,
    pub(crate) const_atoms: smallvec::SmallVec<[Atom; 8]>,
    pub(crate) const_scan_done: bool,
    pub(crate) func_scope: usize,
    pub(crate) checks_uninitialized_this: bool,
    pub(crate) this_initialized: bool,
    pub(crate) prove_this_initialized: bool,
    pub(crate) origin_shift: i64,
}

/// Compiler context for a deferred function: ancestor scopes, private names, and binding ids.
#[derive(Clone, Debug)]
pub struct LazyCompilerSnapshot {
    pub(crate) parents: Vec<alloc::sync::Arc<LazyParentSnapshot>>,
    pub(crate) private_scopes: Vec<Vec<(Atom, Atom)>>,
    pub(crate) next_binding_id: u32,
}

pub(crate) fn skip_trivia(bytes: &[u8], mut pos: usize) -> usize {
    loop {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let Some(&b) = bytes.get(pos) else {
            return pos;
        };
        if b != b'/' && b != b'<' {
            return pos;
        }
        if bytes
            .get(pos..)
            .is_some_and(|rest| rest.starts_with(b"<!--"))
        {
            pos += 4;
            while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
            continue;
        }
        if bytes.get(pos) != Some(&b'/') {
            return pos;
        }
        match bytes.get(pos + 1) {
            Some(b'/') => {
                pos += 2;
                while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                    pos += 1;
                }
            }
            Some(b'*') => {
                pos += 2;
                while pos + 1 < bytes.len() && !(bytes[pos] == b'*' && bytes[pos + 1] == b'/') {
                    pos += 1;
                }
                pos = (pos + 2).min(bytes.len());
            }
            _ => return pos,
        }
    }
}

fn skip_quoted(bytes: &[u8], mut pos: usize) -> Option<usize> {
    let quote = *bytes.get(pos)?;
    pos += 1;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => pos += 2,
            byte if byte == quote => return Some(pos + 1),
            _ => pos += 1,
        }
    }
    None
}

fn skip_computed_key(bytes: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    let mut depth = 0u32;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\'' | b'"' | b'`' => pos = skip_quoted(bytes, pos)?,
            b'/' => {
                let next = skip_trivia(bytes, pos);
                pos = if next == pos { pos + 1 } else { next };
            }
            b'[' => {
                depth += 1;
                pos += 1;
            }
            b']' => {
                depth = depth.checked_sub(1)?;
                pos += 1;
                if depth == 0 {
                    return Some(pos);
                }
            }
            _ => pos += 1,
        }
    }
    None
}

/// Byte offset of the formal parameter list in a method source slice.
pub(crate) fn method_params_offset(source: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    loop {
        pos = skip_trivia(bytes, pos);
        match *bytes.get(pos)? {
            b'(' => return Some(pos),
            b'[' => pos = skip_computed_key(bytes, pos)?,
            b'\'' | b'"' | b'`' => pos = skip_quoted(bytes, pos)?,
            byte if is_method_name_byte(byte) => {
                pos += 1;
                while pos < bytes.len() && is_method_name_byte(bytes[pos]) {
                    pos += 1;
                }
            }
            _ => return None,
        }
    }
}

#[inline]
fn is_method_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'#' | b'.' | b'\\' | b'*') || b >= 0x80
}

pub(crate) fn wrapper_offset(source: &str, flags: u16) -> u32 {
    if flags & crate::compiler::lazy_store::FLAG_ARROW != 0 {
        return 0;
    }
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    if source.starts_with("async")
        && !bytes
            .get(5)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$')
    {
        pos = 5;
    }
    pos = skip_trivia(bytes, pos);
    if !bytes
        .get(pos..)
        .is_some_and(|rest| rest.starts_with(b"function"))
    {
        return 0;
    }
    pos = skip_trivia(bytes, pos + 8);
    if bytes.get(pos) == Some(&b'*') {
        pos = skip_trivia(bytes, pos + 1);
    }
    u32::from(bytes.get(pos) == Some(&b'('))
}

pub(crate) fn find_function_id(program: &Program) -> Option<FnId> {
    let arena = &program.arena;
    for &stmt_id in program.statements() {
        match &arena.stmt(stmt_id).kind {
            StmtKind::FunctionDecl { func } => return Some(*func),
            StmtKind::Expr { expr } => {
                let mut kind = &arena.expr(*expr).kind;
                while let ExprKind::Paren { inner } = kind {
                    kind = &arena.expr(*inner).kind;
                }
                if let ExprKind::Function(func) | ExprKind::Arrow(func) = kind {
                    return Some(*func);
                }
                if let ExprKind::Object { props } = kind {
                    return arena.prop_items(*props).iter().find_map(|prop_id| {
                        match &arena.props[prop_id.0 as usize] {
                            PropAst::Method { func, .. } => Some(*func),
                            _ => None,
                        }
                    });
                }
                if let ExprKind::Class(class) = kind {
                    let elems = arena.classes[class.0 as usize].elems;
                    return arena.class_elems(elems).iter().find_map(|elem| match elem {
                        ClassElementAst::Method { func, .. } => Some(*func),
                        _ => None,
                    });
                }
            }
            _ => {}
        }
    }
    None
}

fn shift_span(span: Span, delta: i64) -> Result<Span, CError> {
    let start = i64::from(span.start) + delta;
    let end = i64::from(span.end) + delta;
    if !(0..=i64::from(u32::MAX)).contains(&start) || !(0..=i64::from(u32::MAX)).contains(&end) {
        return Err(shift_overflow());
    }
    Ok(Span::new(start as u32, end as u32))
}

fn shift_overflow() -> CError {
    CError::new(ErrorKind::InternalError, "lazy span shift overflow")
}

pub(crate) fn shift_chunk_spans(
    chunks: &mut ChunkArena,
    mark: ChunkMark,
    delta: i64,
) -> Result<(), CError> {
    for id in chunks.since(mark).to_vec() {
        let Some(body) = chunks.get_mut(id).and_then(|chunk| chunk.as_verified_mut()) else {
            continue;
        };
        body.set_source_span(shift_span(body.source_span, delta)?);
        if !body.shift_spans(delta) {
            return Err(shift_overflow());
        }
    }
    chunks.shift_text_spans(mark, |span| shift_span(span, delta))?;
    Ok(())
}
