// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared lazy-compilation snapshot state and function-slice source helpers.

#![forbid(unsafe_code)]

use crate::atom::Atom;
use crate::compiler::bytecode::ChunkArena;
use crate::error::{ErrorKind, Span};
use crate::parser::PError as CError;
use crate::parser::ast::{ExprKind, FnId, Program, StmtKind};
use crate::value::ChunkId;

/// Parent compiler scope snapshot recorded when a function body was deferred.
#[derive(Clone, Debug)]
pub(crate) struct LazyParentSnapshot {
    pub(crate) strict: bool,
    pub(crate) class_init: bool,
    pub(crate) scopes: Vec<crate::compiler::scope::ScopeSnapshot>,
    pub(crate) dynamic_scopes: Vec<crate::compiler::dynamic_scope::DynamicScope>,
    pub(crate) eval: crate::compiler::dynamic_scope::EvalState,
    pub(crate) const_regs: rustc_hash::FxHashMap<u8, crate::value::Value>,
    pub(crate) const_scan_done: bool,
    pub(crate) func_scope: usize,
    pub(crate) checks_uninitialized_this: bool,
    pub(crate) this_initialized: bool,
    pub(crate) prove_this_initialized: bool,
}

/// Compiler context for a deferred function: ancestor scopes, private names, and binding ids.
#[derive(Clone, Debug)]
pub struct LazyCompilerSnapshot {
    pub(crate) parents: Vec<LazyParentSnapshot>,
    pub(crate) private_scopes: Vec<Vec<(Atom, Atom)>>,
    pub(crate) const_atoms: rustc_hash::FxHashSet<Atom>,
    pub(crate) next_binding_id: u32,
}

pub(crate) fn skip_trivia(bytes: &[u8], mut pos: usize) -> usize {
    loop {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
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
        return Err(CError::new(
            ErrorKind::InternalError,
            "lazy span shift overflow",
        ));
    }
    Ok(Span::new(start as u32, end as u32))
}

pub(crate) fn shift_chunk_spans(
    chunks: &mut ChunkArena,
    first_id: usize,
    delta: i64,
) -> Result<(), CError> {
    for index in first_id..chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32 + 1)
            .ok_or_else(|| CError::new(ErrorKind::InternalError, "chunk id overflow"))?;
        let body = chunks
            .get_mut(ChunkId::new(raw))
            .and_then(|chunk| chunk.as_resident_mut())
            .ok_or_else(|| CError::new(ErrorKind::InternalError, "missing lazy chunk"))?;
        body.source_span = shift_span(body.source_span, delta)?;
        if body.text_span.start != body.text_span.end {
            body.text_span = shift_span(body.text_span, delta)?;
        }
        for span in &mut body.spans {
            *span = shift_span(*span, delta)?;
        }
    }
    Ok(())
}
