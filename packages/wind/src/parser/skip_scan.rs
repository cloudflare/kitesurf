// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-AST skip scanner for lazy function bodies and immediate-call lookahead.

#![allow(dead_code)]

use smallvec::SmallVec;

use crate::atom::{Atom, AtomTable};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SkipFlags(pub u16);

impl SkipFlags {
    pub const DIRECT_EVAL: u16 = 1 << 0;
    pub const WITH: u16 = 1 << 1;
    pub const ARGUMENTS: u16 = 1 << 2;
    pub const SUPER: u16 = 1 << 3;
    pub const NEW_TARGET: u16 = 1 << 4;
    pub const UNSAFE_AMBIGUITY: u16 = 1 << 5;

    pub(crate) const fn has(self, flag: u16) -> bool {
        (self.0 & flag) != 0
    }
    pub(crate) fn set(&mut self, flag: u16) {
        self.0 |= flag;
    }
}

#[derive(Debug)]
pub(crate) struct SkipResult {
    pub close_brace: usize,
    pub flags: SkipFlags,
    pub outer_refs: SmallVec<[Atom; 8]>,
}

const TEMPLATE_RAW: usize = usize::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Prev {
    Other,
    Dot,
    Value,
    RBrace,
}

#[derive(Clone, Copy)]
enum Step {
    Continue,
    Close(usize),
}

struct Scanner<'s, 'a> {
    bytes: &'s [u8],
    names: SmallVec<[(&'a str, Atom); 8]>,
    pos: usize,
    depth: usize,
    frames: SmallVec<[usize; 8]>,
    parens: SmallVec<[bool; 16]>,
    expr_allowed: bool,
    prev: Prev,
    pending_control: bool,
    flags: SkipFlags,
    outer_refs: SmallVec<[Atom; 8]>,
}

pub(crate) fn skip_function_body(
    source: &str,
    open_brace: usize,
    outer_names: &[Atom],
    atoms: &mut AtomTable,
) -> Option<SkipResult> {
    let bytes = source.as_bytes();
    if bytes.get(open_brace).copied() != Some(b'{') {
        return None;
    }
    let mut names: SmallVec<[(&str, Atom); 8]> = SmallVec::new();
    for &atom in outer_names {
        if let Some(text) = atoms.resolve(atom) {
            names.push((text, atom));
        }
    }
    let mut scanner = Scanner {
        bytes,
        names,
        pos: open_brace + 1,
        depth: 1,
        frames: SmallVec::new(),
        parens: SmallVec::new(),
        expr_allowed: true,
        prev: Prev::Other,
        pending_control: false,
        flags: SkipFlags::default(),
        outer_refs: SmallVec::new(),
    };
    let close_brace = scanner.scan()?;
    Some(SkipResult {
        close_brace,
        flags: scanner.flags,
        outer_refs: scanner.outer_refs,
    })
}

pub(crate) fn is_immediately_invoked(source: &str, after_close_brace: usize) -> bool {
    let bytes = source.as_bytes();
    let mut pos = after_close_brace;
    loop {
        let Some(next) = skip_trivia_bytes(bytes, pos) else {
            return false;
        };
        pos = next;
        if bytes.get(pos).copied() != Some(b')') {
            break;
        }
        pos += 1;
    }
    bytes.get(pos).copied() == Some(b'(') || is_member_invoke(bytes, pos)
}

fn is_member_invoke(bytes: &[u8], pos: usize) -> bool {
    if bytes.get(pos).copied() != Some(b'.') {
        return false;
    }
    let rest = bytes.get(pos + 1..).unwrap_or(&[]);
    let len = if rest.starts_with(b"call") {
        4
    } else if rest.starts_with(b"apply") {
        5
    } else if rest.starts_with(b"bind") {
        4
    } else {
        return false;
    };
    bytes
        .get(pos + 1 + len)
        .copied()
        .is_some_and(|b| !is_ident_part(b))
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}
fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}
fn is_ident_part(b: u8) -> bool {
    is_ident_continue(b) || b == b'\\' || b >= 0x80
}

const EXPR_KEYWORDS: &[&[u8]] = &[
    b"return",
    b"throw",
    b"case",
    b"delete",
    b"void",
    b"typeof",
    b"in",
    b"instanceof",
    b"do",
    b"else",
    b"yield",
    b"await",
    b"of",
    b"extends",
];

fn keyword_allows_expr(ident: &[u8]) -> bool {
    EXPR_KEYWORDS.contains(&ident)
}

fn skip_line_comment(bytes: &[u8], mut pos: usize) -> usize {
    while let Some(&b) = bytes.get(pos) {
        if b == b'\n' || b == b'\r' {
            return pos + 1;
        }
        let sep = b == 0xE2
            && bytes.get(pos + 1).copied() == Some(0x80)
            && bytes
                .get(pos + 2)
                .copied()
                .is_some_and(|b| b == 0xA8 || b == 0xA9);
        if sep {
            return pos + 3;
        }
        pos += 1;
    }
    pos
}

fn skip_block_comment(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut pos = pos + 2;
    loop {
        match bytes.get(pos).copied() {
            Some(b'*') if bytes.get(pos + 1).copied() == Some(b'/') => return Some(pos + 2),
            Some(_) => pos += 1,
            None => return None,
        }
    }
}

fn skip_trivia_bytes(bytes: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        while bytes.get(pos).copied().is_some_and(is_ws) {
            pos += 1;
        }
        if bytes.get(pos).copied() == Some(b'/') {
            match bytes.get(pos + 1).copied() {
                Some(b'/') => {
                    pos = skip_line_comment(bytes, pos + 2);
                    continue;
                }
                Some(b'*') => {
                    pos = skip_block_comment(bytes, pos)?;
                    continue;
                }
                _ => {}
            }
        }
        if bytes.get(pos).copied().is_some_and(|b| b >= 0x80) {
            return None;
        }
        return Some(pos);
    }
}

impl<'s, 'a> Scanner<'s, 'a> {
    fn scan(&mut self) -> Option<usize> {
        loop {
            if self.pos >= self.bytes.len() {
                return None;
            }
            let in_template = self.frames.last().copied() == Some(TEMPLATE_RAW);
            let step = if in_template {
                self.step_template()?
            } else {
                self.step_code()?
            };
            if let Step::Close(index) = step {
                return Some(index);
            }
        }
    }

    fn step_template(&mut self) -> Option<Step> {
        let b = *self.bytes.get(self.pos)?;
        match b {
            b'\\' => {
                self.pos += 1;
                let next = *self.bytes.get(self.pos)?;
                let crlf = next == b'\r' && self.bytes.get(self.pos + 1).copied() == Some(b'\n');
                self.pos += if crlf { 2 } else { 1 };
                Some(Step::Continue)
            }
            b'`' => {
                self.pos += 1;
                self.frames.pop();
                self.finish_value()
            }
            b'$' if self.bytes.get(self.pos + 1).copied() == Some(b'{') => {
                self.frames.push(self.depth);
                self.advance(2, true, Prev::Other)
            }
            _ => {
                self.pos += 1;
                Some(Step::Continue)
            }
        }
    }

    fn step_code(&mut self) -> Option<Step> {
        if self.skip_ws_or_comment()? {
            return Some(Step::Continue);
        }
        let b = *self.bytes.get(self.pos)?;
        if b >= 0x80 {
            return None;
        }
        let pending = core::mem::take(&mut self.pending_control);
        match b {
            b'\'' | b'"' => self.scan_string(b),
            b'`' => {
                self.frames.push(TEMPLATE_RAW);
                self.advance(1, true, Prev::Other)
            }
            b'(' => {
                self.parens.push(pending);
                self.advance(1, true, Prev::Other)
            }
            b')' => {
                let control = self.parens.pop()?;
                self.advance(1, control, Prev::Other)
            }
            b'[' => self.advance(1, true, Prev::Other),
            b']' => self.advance(1, false, Prev::Value),
            b'{' => {
                self.depth += 1;
                self.advance(1, true, Prev::Other)
            }
            b'}' => self.close_brace(),
            b'/' => self.step_slash(),
            b'.' => self.step_dot(),
            b'?' => self.step_question(),
            b'+' | b'-' => self.step_plus_minus(b),
            b'=' | b'*' | b'%' | b'<' | b'>' | b'!' | b'~' | b'&' | b'|' | b'^' | b',' | b';'
            | b':' => self.advance(1, true, Prev::Other),
            b'0'..=b'9' => self.scan_number(),
            b'\\' => None,
            b if is_ident_start(b) => self.scan_identifier(pending),
            _ => None,
        }
    }

    fn close_brace(&mut self) -> Option<Step> {
        self.pos += 1;
        if let Some(depth) = self.frames.last().copied()
            && depth != TEMPLATE_RAW
            && self.depth == depth
        {
            self.frames.pop();
            return self.advance(0, self.expr_allowed, Prev::Other);
        }
        self.depth = self.depth.checked_sub(1)?;
        if self.depth == 0 {
            return Some(Step::Close(self.pos - 1));
        }
        self.advance(0, false, Prev::RBrace)
    }

    fn step_slash(&mut self) -> Option<Step> {
        if self.expr_allowed {
            return self.scan_regex();
        }
        if matches!(self.prev, Prev::RBrace | Prev::Dot) {
            return None;
        }
        self.advance(1, true, Prev::Other)
    }

    fn step_dot(&mut self) -> Option<Step> {
        let bytes = self.bytes;
        let dots = bytes.get(self.pos + 1).copied() == Some(b'.')
            && bytes.get(self.pos + 2).copied() == Some(b'.');
        if dots {
            return self.advance(3, true, Prev::Other);
        }
        if bytes
            .get(self.pos + 1)
            .copied()
            .is_some_and(|b| b.is_ascii_digit())
        {
            self.pos += 1;
            return self.scan_number();
        }
        self.advance(1, false, Prev::Dot)
    }

    fn step_question(&mut self) -> Option<Step> {
        let bytes = self.bytes;
        let optional = bytes.get(self.pos + 1).copied() == Some(b'.')
            && !bytes
                .get(self.pos + 2)
                .copied()
                .is_some_and(|b| b.is_ascii_digit());
        if optional {
            return self.advance(2, false, Prev::Dot);
        }
        self.advance(1, true, Prev::Other)
    }

    fn step_plus_minus(&mut self, b: u8) -> Option<Step> {
        let bytes = self.bytes;
        let next = bytes.get(self.pos + 1).copied();
        if b == b'-' && next == Some(b'-') && bytes.get(self.pos + 2).copied() == Some(b'>') {
            return None;
        }
        if next == Some(b) {
            return self.advance(2, false, Prev::Value);
        }
        self.advance(1, true, Prev::Other)
    }

    fn skip_ws_or_comment(&mut self) -> Option<bool> {
        let bytes = self.bytes;
        let b = bytes.get(self.pos).copied()?;
        if is_ws(b) {
            self.pos += 1;
            return Some(true);
        }
        if b == b'/' && bytes.get(self.pos + 1).copied() == Some(b'/') {
            self.pos = skip_line_comment(bytes, self.pos + 2);
            return Some(true);
        }
        if b == b'/' && bytes.get(self.pos + 1).copied() == Some(b'*') {
            self.pos = skip_block_comment(bytes, self.pos)?;
            return Some(true);
        }
        let html = bytes
            .get(self.pos..)
            .is_some_and(|rest| rest.starts_with(b"<!--"));
        if b == b'<' && html {
            return None;
        }
        Some(false)
    }

    fn scan_string(&mut self, quote: u8) -> Option<Step> {
        let bytes = self.bytes;
        self.pos += 1;
        loop {
            let b = *bytes.get(self.pos)?;
            if b == quote {
                self.pos += 1;
                return self.finish_value();
            }
            if b == b'\n' || b == b'\r' {
                return None;
            }
            if b != b'\\' {
                self.pos += 1;
                continue;
            }
            self.pos += 1;
            let next = *bytes.get(self.pos)?;
            let crlf = next == b'\r' && bytes.get(self.pos + 1).copied() == Some(b'\n');
            self.pos += if crlf { 2 } else { 1 };
        }
    }

    fn scan_regex(&mut self) -> Option<Step> {
        let bytes = self.bytes;
        self.pos += 1;
        let mut in_class = false;
        loop {
            let b = *bytes.get(self.pos)?;
            if b == b'\n' || b == b'\r' {
                return None;
            }
            if b == b'\\' {
                self.pos += 1;
                let next = *bytes.get(self.pos)?;
                if next == b'\n' || next == b'\r' {
                    return None;
                }
                self.pos += 1;
            } else if b == b'[' {
                in_class = true;
                self.pos += 1;
            } else if b == b']' && in_class {
                in_class = false;
                self.pos += 1;
            } else if b == b'/' && !in_class {
                self.pos += 1;
                break;
            } else {
                self.pos += 1;
            }
        }
        while bytes
            .get(self.pos)
            .copied()
            .is_some_and(|b| b.is_ascii_alphabetic())
        {
            self.pos += 1;
        }
        self.finish_value()
    }

    fn scan_number(&mut self) -> Option<Step> {
        let bytes = self.bytes;
        while let Some(&b) = bytes.get(self.pos) {
            if matches!(b, b'e' | b'E')
                && matches!(bytes.get(self.pos + 1).copied(), Some(b'+' | b'-'))
            {
                self.pos += 2;
            } else if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let next = bytes.get(self.pos).copied();
        if next == Some(b'\\') || next.is_some_and(|b| b >= 0x80) {
            return None;
        }
        self.finish_value()
    }

    fn scan_identifier(&mut self, pending: bool) -> Option<Step> {
        let bytes = self.bytes;
        let start = self.pos;
        self.pos += 1;
        while let Some(&b) = bytes.get(self.pos) {
            if is_ident_continue(b) {
                self.pos += 1;
                continue;
            }
            if b == b'\\' || b >= 0x80 {
                return None;
            }
            break;
        }
        self.handle_identifier(&bytes[start..self.pos], pending)
    }

    fn handle_identifier(&mut self, ident: &[u8], pending: bool) -> Option<Step> {
        let matched = self
            .names
            .iter()
            .find(|pair| pair.0.as_bytes() == ident)
            .map(|pair| pair.1);
        if let Some(atom) = matched
            && !self.outer_refs.contains(&atom)
        {
            self.outer_refs.push(atom);
        }
        if matches!(self.prev, Prev::Dot) {
            return self.finish_value();
        }
        if ident == b"eval" || ident == b"with" {
            let next = skip_trivia_bytes(self.bytes, self.pos)?;
            if self.bytes.get(next).copied() == Some(b'(') {
                if ident == b"eval" {
                    self.flags.set(SkipFlags::DIRECT_EVAL);
                } else {
                    self.flags.set(SkipFlags::WITH);
                    self.pending_control = true;
                }
            }
            return self.finish_value();
        }
        if ident == b"arguments" {
            self.flags.set(SkipFlags::ARGUMENTS);
            return self.finish_value();
        }
        if ident == b"super" {
            self.flags.set(SkipFlags::SUPER);
            return self.finish_value();
        }
        if ident == b"new" {
            if self.consume_new_target()? {
                self.flags.set(SkipFlags::NEW_TARGET);
                return self.finish_value();
            }
            return self.advance(0, true, Prev::Other);
        }
        if ident == b"if" || ident == b"while" || ident == b"for" {
            self.pending_control = true;
            return self.finish_value();
        }
        if ident == b"await" && pending {
            self.pending_control = true;
        }
        if keyword_allows_expr(ident) {
            return self.advance(0, true, Prev::Other);
        }
        self.finish_value()
    }

    fn consume_new_target(&mut self) -> Option<bool> {
        let bytes = self.bytes;
        let dot = skip_trivia_bytes(bytes, self.pos)?;
        if bytes.get(dot).copied() != Some(b'.') {
            return Some(false);
        }
        let start = skip_trivia_bytes(bytes, dot + 1)?;
        let mut end = start;
        while bytes.get(end).copied().is_some_and(is_ident_continue) {
            end += 1;
        }
        if &bytes[start..end] != b"target" {
            return Some(false);
        }
        let next = bytes.get(end).copied();
        if next == Some(b'\\') || next.is_some_and(|b| b >= 0x80) {
            return None;
        }
        self.pos = end;
        Some(true)
    }

    fn advance(&mut self, step: usize, expr_allowed: bool, prev: Prev) -> Option<Step> {
        self.pos += step;
        self.expr_allowed = expr_allowed;
        self.prev = prev;
        Some(Step::Continue)
    }

    fn finish_value(&mut self) -> Option<Step> {
        self.expr_allowed = false;
        self.prev = Prev::Value;
        Some(Step::Continue)
    }
}

#[cfg(test)]
#[path = "skip_scan_tests.rs"]
mod tests;
