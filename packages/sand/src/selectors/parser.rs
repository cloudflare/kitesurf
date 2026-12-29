// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::limits::StyleLimits;
use super::matcher::ops_refer_to_scope;
use crate::properties::{packed_find_ci, packed_names, packed_values};
use SelectorParseError::*;
use std::borrow::Cow;
use std::sync::Arc;

use crate::syntax::fast_scan::{find_outside_groups, skip_opaque};

type R<T> = Result<T, SelectorParseError>;

struct ParsedSelector {
    /// Ops in source order; `finish_selector` puts them in match order.
    ops: Vec<SelectorOp>,
    specificity: Specificity,
    pseudo_element: Option<PseudoElement>,
    /// A second pseudo-element followed the first; the chain matches nothing.
    pseudo_chain: bool,
}

impl ParsedSelector {
    fn new() -> Self {
        Self {
            ops: Vec::new(),
            specificity: Specificity::ZERO,
            pseudo_element: None,
            pseudo_chain: false,
        }
    }
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    limits: &'a StyleLimits,
    namespaces: &'a NamespaceMap,
    depth: u16,
    in_has: bool,
    strict_nested: bool,
    allow_pseudo_element: bool,
    nesting: Option<&'a NestingParent>,
    nesting_leading: bool,
}

#[derive(Clone, Copy)]
struct ListFlags {
    forgiving: bool,
    strict_nested: bool,
    relative: bool,
    in_has: bool,
    allow_pseudo_element: bool,
    nesting_leading: bool,
}

impl ListFlags {
    fn top() -> Self {
        Self {
            forgiving: false,
            strict_nested: false,
            relative: false,
            in_has: false,
            allow_pseudo_element: true,
            nesting_leading: false,
        }
    }

    fn nested(forgiving: bool, in_has: bool) -> Self {
        Self {
            forgiving,
            strict_nested: false,
            relative: false,
            in_has,
            allow_pseudo_element: false,
            nesting_leading: false,
        }
    }

    fn relative() -> Self {
        Self {
            forgiving: false,
            strict_nested: false,
            relative: true,
            in_has: true,
            allow_pseudo_element: false,
            nesting_leading: false,
        }
    }
}

pub fn parse_selector_list(input: &str, limits: &StyleLimits) -> R<SelectorList> {
    parse_selector_list_with_namespaces(input, limits, &NamespaceMap::default())
}

pub(crate) fn parse_selector_list_strict(input: &str, limits: &StyleLimits) -> R<SelectorList> {
    let mut selectors = Vec::new();
    let flags = ListFlags {
        strict_nested: true,
        ..ListFlags::top()
    };
    parse_list_into(
        input,
        limits,
        0,
        flags,
        &NamespaceMap::default(),
        None,
        &mut selectors,
    )?;
    Ok(SelectorList { selectors })
}

pub fn parse_selector_list_with_namespaces(
    input: &str,
    limits: &StyleLimits,
    namespaces: &NamespaceMap,
) -> R<SelectorList> {
    let mut selectors = Vec::new();
    parse_selector_list_with_namespaces_into(input, limits, namespaces, &mut selectors)?;
    Ok(SelectorList { selectors })
}

pub(crate) fn parse_selector_list_with_namespaces_into(
    input: &str,
    limits: &StyleLimits,
    namespaces: &NamespaceMap,
    out: &mut Vec<CompiledSelector>,
) -> R<()> {
    out.clear();
    if try_parse_simple_selector_into(input, namespaces.default, out) {
        return Ok(());
    }
    let result = parse_list_into(input, limits, 0, ListFlags::top(), namespaces, None, out);
    if result.is_err() {
        out.clear();
    }
    result
}

/// Parses a nested style rule's selector list against its compiled parent list.
pub(crate) fn parse_selector_list_nesting_into(
    input: &str,
    limits: &StyleLimits,
    namespaces: &NamespaceMap,
    nesting: &NestingParent,
    out: &mut Vec<CompiledSelector>,
) -> R<()> {
    out.clear();
    let flags = ListFlags {
        nesting_leading: true,
        ..ListFlags::top()
    };
    let result = parse_list_into(input, limits, 0, flags, namespaces, Some(nesting), out);
    if result.is_err() {
        out.clear();
    }
    result
}

const SIMPLE_MAX_BYTES: usize = 256;
const SIMPLE_MAX_COMPOUNDS: usize = 8;
const SIMPLE_MAX_SELECTORS: usize = 8;

// Bits 0..127 mark the bytes the fast path accepts, so the scan needs no
// bounds-checked table load in workerd.
const fn simple_mask() -> u128 {
    let mut mask = 0u128;
    let mut index = 0u32;
    while index < 128 {
        let byte = index as u8;
        let punct = matches!(byte, b'-' | b'_' | b'.' | b'#' | b'>' | b',' | b':');
        if byte.is_ascii_alphanumeric() || punct || byte.is_ascii_whitespace() {
            mask |= 1u128 << index;
        }
        index += 1;
    }
    mask
}

const SIMPLE_MASK: u128 = simple_mask();

fn is_simple_byte(byte: u8) -> bool {
    byte < 128 && (SIMPLE_MASK >> byte) & 1 != 0
}

fn skip_ascii_ws(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).is_some_and(|b| b.is_ascii_whitespace()) {
        pos += 1;
    }
    pos
}

fn scan_simple_ident<'a>(src: &'a str, pos: &mut usize) -> Option<&'a str> {
    let bytes = src.as_bytes();
    let first = *bytes.get(*pos)?;
    let next = bytes.get(*pos + 1).copied();
    let valid_start = match first {
        b'a'..=b'z' | b'A'..=b'Z' | b'_' => true,
        b'-' => next.is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'-')),
        _ => false,
    };
    if !valid_start || (first == b'-' && next == Some(b'-')) {
        return None;
    }
    let start = *pos;
    while bytes
        .get(*pos)
        .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_'))
    {
        *pos += 1;
    }
    src.get(start..*pos)
}

#[inline(never)]
fn parse_simple_compound(
    src: &str,
    pos: &mut usize,
    out: &mut ParsedSelector,
    default_ns: Option<NamespaceId>,
) -> Option<()> {
    let bytes = src.as_bytes();
    let start = *pos;
    while bytes
        .get(*pos)
        .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'>')
    {
        *pos += 1;
    }
    if *pos == start {
        return None;
    }
    let compound = src.get(start..*pos)?;
    let mut local = 0usize;
    if !matches!(compound.as_bytes().first().copied(), Some(b'.' | b'#')) {
        let name = TagName::new(scan_simple_ident(compound, &mut local)?);
        out.specificity = out.specificity.add(Specificity::new(0, 0, 1));
        let ns = default_ns.map_or(NamespaceMatch::Unprefixed, NamespaceMatch::Id);
        out.ops.push(SelectorOp::Tag { name, ns });
    }
    while local < compound.len() {
        let byte = *compound.as_bytes().get(local)?;
        if byte == b':' {
            parse_simple_pseudo(compound, &mut local, out)?;
            return (local == compound.len()).then_some(());
        }
        if !matches!(byte, b'.' | b'#') {
            return None;
        }
        local += 1;
        let name = scan_simple_ident(compound, &mut local)?;
        let (op, spec) = if byte == b'#' {
            (SelectorOp::Id(name.into()), Specificity::new(1, 0, 0))
        } else {
            (SelectorOp::Class(name.into()), Specificity::new(0, 1, 0))
        };
        out.specificity = out.specificity.add(spec);
        out.ops.push(op);
    }
    Some(())
}

#[inline(never)]
fn parse_simple_pseudo(compound: &str, local: &mut usize, out: &mut ParsedSelector) -> Option<()> {
    let bytes = compound.as_bytes();
    *local += 1;
    let double = bytes.get(*local) == Some(&b':');
    *local += usize::from(double);
    let name = scan_simple_ident(compound, local)?;
    let element = packed_find_ci(
        SIMPLE_PSEUDO_ELEMENT_NAMES,
        &SIMPLE_PSEUDO_ELEMENT_OFFSETS,
        &SIMPLE_PSEUDO_ELEMENT_LENS,
        name,
    )
    .and_then(|index| SIMPLE_PSEUDO_ELEMENT_VALUES.get(index).copied());
    if double || element.is_some() {
        out.pseudo_element = Some(element?);
        out.specificity = out.specificity.add(Specificity::new(0, 0, 1));
        return Some(());
    }
    let pseudo = lookup_simple_pseudo(name)?;
    if !is_fast_pseudo(&pseudo) {
        return None;
    }
    out.ops.push(SelectorOp::Pseudo(pseudo));
    out.specificity = out.specificity.add(Specificity::new(0, 1, 0));
    Some(())
}

#[inline(never)]
fn try_parse_simple_selector_into(
    input: &str,
    default_ns: Option<NamespaceId>,
    out: &mut Vec<CompiledSelector>,
) -> bool {
    if input.is_empty() || input.len() > SIMPLE_MAX_BYTES {
        return false;
    }
    let mut commas = 0usize;
    for byte in input.bytes() {
        if !is_simple_byte(byte) {
            return false;
        }
        commas += usize::from(byte == b',');
    }
    if commas >= SIMPLE_MAX_SELECTORS {
        return false;
    }
    for (index, part) in input.split(',').enumerate() {
        let Some(selector) = try_parse_simple_complex(part.trim_ascii(), default_ns) else {
            out.clear();
            return false;
        };
        // Reserve only after the first part parses, so a rejected list allocates nothing.
        if index == 0 {
            out.reserve_exact(commas + 1);
        }
        out.push(selector);
    }
    true
}

/// Puts the subject compound first and keeps the source order inside each compound.
fn into_match_order(ops: &mut [SelectorOp]) {
    ops.reverse();
    for compound in ops.split_mut(|op| matches!(op, SelectorOp::Combinator(_))) {
        compound.reverse();
    }
}

#[inline(never)]
fn finish_selector(parsed: ParsedSelector, nesting: Option<&NestingParent>) -> CompiledSelector {
    let ParsedSelector {
        mut ops,
        specificity,
        pseudo_element,
        pseudo_chain,
    } = parsed;
    let pseudo_element = if pseudo_chain {
        Some(PseudoElement::Never)
    } else {
        pseudo_element
    };
    into_match_order(&mut ops);
    let mut walk = Walk::new(nesting);
    walk.want_ancestor = false;
    let summary = analyze(&ops, &mut walk);
    if walk.chains >= 2 {
        walk.flags.needs_memo = true;
    }
    walk.flags.refers_to_scope = ops_refer_to_scope(&ops);
    let ops = ops.into_boxed_slice();
    CompiledSelector {
        rightmost_op: summary.rightmost_index,
        ops,
        specificity,
        pseudo_element,
        required_states: summary.states,
        doc_bloom_mask: summary.bloom,
        flags: walk.flags,
    }
}

#[inline(never)]
fn try_parse_simple_complex(
    input: &str,
    default_ns: Option<NamespaceId>,
) -> Option<CompiledSelector> {
    if input.is_empty() {
        return None;
    }
    let bytes = input.as_bytes();
    let mut parsed = ParsedSelector::new();
    let mut compounds = 0usize;
    let mut pos = skip_ascii_ws(bytes, 0);
    while pos < bytes.len() {
        if compounds == SIMPLE_MAX_COMPOUNDS {
            return None;
        }
        compounds += 1;
        parse_simple_compound(input, &mut pos, &mut parsed, default_ns)?;
        let ws_start = pos;
        pos = skip_ascii_ws(bytes, pos);
        if pos == bytes.len() {
            break;
        }
        if parsed.pseudo_element.is_some() {
            return None;
        }
        let comb = if bytes.get(pos) == Some(&b'>') {
            pos = skip_ascii_ws(bytes, pos + 1);
            if pos == bytes.len() {
                return None;
            }
            Combinator::Child
        } else if pos > ws_start {
            Combinator::Descendant
        } else {
            return None;
        };
        parsed.ops.push(SelectorOp::Combinator(comb));
    }
    (compounds > 0).then(|| finish_selector(parsed, None))
}

#[cold]
#[inline(never)]
fn parse_list(
    src: &str,
    limits: &StyleLimits,
    depth: u16,
    flags: ListFlags,
    namespaces: &NamespaceMap,
    nesting: Option<&NestingParent>,
) -> R<Vec<CompiledSelector>> {
    let mut out = Vec::new();
    parse_list_into(src, limits, depth, flags, namespaces, nesting, &mut out)?;
    Ok(out)
}

#[cold]
#[inline(never)]
fn parse_list_into(
    src: &str,
    limits: &StyleLimits,
    depth: u16,
    flags: ListFlags,
    namespaces: &NamespaceMap,
    nesting: Option<&NestingParent>,
    out: &mut Vec<CompiledSelector>,
) -> R<()> {
    #[cfg(test)]
    crate::test_support::bump_work(src.len());
    let commas = src.as_bytes().iter().filter(|byte| **byte == b',').count();
    let cap = commas.saturating_add(1).min(64);
    out.reserve(cap);
    for part in CommaSplitter::new(src) {
        let trimmed = part.trim_ascii();
        match (trimmed.is_empty(), flags.forgiving) {
            (true, true) => continue,
            (true, false) => return Err(Empty),
            _ => {}
        }
        let mut parser = Parser {
            src: trimmed,
            pos: 0,
            limits,
            namespaces,
            depth,
            in_has: flags.in_has,
            strict_nested: flags.strict_nested,
            allow_pseudo_element: flags.allow_pseudo_element,
            nesting,
            nesting_leading: flags.nesting_leading,
        };
        let result = parser.parse_complex(flags.relative);
        match result {
            Ok(sel) => out.push(sel),
            Err(e @ TooDeep) => return Err(e),
            Err(_) if flags.forgiving => {}
            Err(e) => return Err(e),
        }
    }
    if out.is_empty() && !flags.forgiving {
        return Err(Empty);
    }
    Ok(())
}

pub(crate) struct CommaSplitter<'a> {
    src: &'a str,
    start: usize,
    done: bool,
}

impl<'a> CommaSplitter<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Self {
            src,
            start: 0,
            done: false,
        }
    }
}

impl<'a> Iterator for CommaSplitter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        if self.done {
            return None;
        }
        let src: &'a str = self.src;
        let bytes = src.as_bytes();
        if let Some(index) = find_outside_groups(bytes, self.start, b',') {
            let part = src.get(self.start..index).unwrap_or("");
            self.start = index + 1;
            return Some(part);
        }
        self.done = true;
        Some(src.get(self.start..).unwrap_or(""))
    }
}

impl<'a> Parser<'a> {
    fn push_op(&mut self, out: &mut ParsedSelector, op: SelectorOp, spec: Specificity) -> R<()> {
        out.ops.push(op);
        out.specificity = out.specificity.add(spec);
        Ok(())
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.src.as_bytes().get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn peek_char(&self) -> Option<char> {
        self.src.get(self.pos..)?.chars().next()
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        self.pos = skip_ws_comments(self.src, self.pos);
        self.pos != start
    }

    fn skip_escaped_char(&mut self) {
        let Some(next) = self.peek_char() else {
            return;
        };
        self.pos += next.len_utf8();
        if next == '\r' && self.peek() == Some(b'\n') {
            self.pos += 1;
        }
    }

    #[cold]
    #[inline(never)]
    fn take_paren(&mut self) -> R<&'a str> {
        if self.bump() != Some(b'(') {
            return Err(UnexpectedToken);
        }
        let bytes = self.src.as_bytes();
        let start = self.pos;
        let end = find_outside_groups(bytes, start, b')').ok_or(UnexpectedEnd)?;
        self.pos = end + 1;
        self.src.get(start..end).ok_or(UnexpectedEnd)
    }

    fn dash_starts_ident(&self) -> bool {
        let Some(next) = self.src.get(self.pos + 1..).and_then(|s| s.chars().next()) else {
            return false;
        };
        match next {
            '-' => true,
            '\\' => self
                .src
                .get(self.pos + 2..)
                .and_then(|s| s.chars().next())
                .is_some_and(|ch| !matches!(ch, '\n' | '\r' | '\u{c}')),
            _ => is_ident_start(next),
        }
    }

    fn parse_ident_cow(&mut self) -> R<Cow<'a, str>> {
        let Some(first) = self.peek_char() else {
            return Err(UnexpectedEnd);
        };
        if !is_ident_start(first) || (first == '-' && !self.dash_starts_ident()) {
            return Err(UnexpectedToken);
        }
        let start = self.pos;
        let escaped = self.scan_ident()?;
        let src: &'a str = self.src;
        let raw = src.get(start..self.pos).ok_or(UnexpectedEnd)?;
        if !escaped {
            // scan_ident takes only ident chars, which exclude NUL.
            return Ok(Cow::Borrowed(raw));
        }
        Ok(crate::syntax::unescape_css(raw))
    }

    fn parse_ident(&mut self) -> R<String> {
        Ok(self.parse_ident_cow()?.into_owned())
    }

    fn parse_attr_name(&mut self) -> R<AttrName> {
        Ok(attr_name(self.parse_ident_cow()?))
    }

    /// `[ns|attr]`, `[*|attr]` and `[|attr]`; an undeclared prefix is invalid.
    fn parse_attr_selector_name(&mut self) -> R<AttrName> {
        if self.peek() == Some(b'*') && self.peek_at(1) == Some(b'|') {
            self.pos += 2;
            return self.parse_attr_name();
        }
        if self.peek() == Some(b'|') {
            self.pos += 1;
            return self.parse_attr_name();
        }
        let ident = self.parse_ident_cow()?;
        if self.peek() != Some(b'|') || self.peek_at(1) == Some(b'=') {
            return Ok(attr_name(ident));
        }
        self.pos += 1;
        if self.namespaces.resolve_prefix(&ident).is_none() {
            return Err(UnexpectedToken);
        }
        self.parse_attr_name()
    }

    fn scan_ident(&mut self) -> R<bool> {
        let mut escaped = false;
        while let Some(ch) = self.peek_char() {
            if ch == '\\' {
                self.pos += 1;
                match self.peek_char() {
                    Some(next) if !matches!(next, '\n' | '\r' | '\u{c}') => {}
                    _ => return Err(UnexpectedToken),
                }
                self.scan_escape();
                escaped = true;
            } else if is_ident_continue(ch) {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        Ok(escaped)
    }

    #[cold]
    #[inline(never)]
    fn scan_escape(&mut self) {
        let Some(next) = self.peek_char() else {
            return;
        };
        if !next.is_ascii_hexdigit() {
            self.pos += next.len_utf8();
            if next == '\r' && self.peek() == Some(b'\n') {
                self.pos += 1;
            }
            return;
        }
        let mut digits = 0;
        while digits < 6 && self.peek().is_some_and(|byte| byte.is_ascii_hexdigit()) {
            self.pos += 1;
            digits += 1;
        }
        if self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
            self.pos += 1;
            if self.src.as_bytes().get(self.pos - 1) == Some(&b'\r') && self.peek() == Some(b'\n') {
                self.pos += 1;
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn parse_string(&mut self) -> R<String> {
        let quote = char::from(self.bump().ok_or(UnexpectedEnd)?);
        let start = self.pos;
        loop {
            let ch = self.peek_char().ok_or(UnexpectedEnd)?;
            if ch == quote {
                let raw = self.src.get(start..self.pos).ok_or(UnexpectedEnd)?;
                self.pos += ch.len_utf8();
                return Ok(crate::syntax::unescape_css(raw).into_owned());
            }
            if ch == '\\' {
                self.pos += 1;
                if self.peek().is_some_and(|byte| byte.is_ascii_hexdigit()) {
                    self.scan_escape();
                } else {
                    self.skip_escaped_char();
                }
                continue;
            }
            if matches!(ch, '\n' | '\r' | '\u{c}') {
                return Err(UnexpectedToken);
            }
            self.pos += ch.len_utf8();
        }
    }

    #[inline(never)]
    fn parse_attr(&mut self) -> R<AttrSelector> {
        self.pos += 1;
        self.skip_ws();
        let name = self.parse_attr_selector_name()?;
        self.skip_ws();
        let mut attr = AttrSelector {
            name,
            op: AttrOp::Exists,
            value: None,
            case_insensitive: false,
        };
        if self.peek() != Some(b']') {
            attr.op = match self.peek() {
                Some(b'=') => {
                    self.pos += 1;
                    AttrOp::Exact
                }
                Some(prefix) => {
                    let found = ATTR_OPS
                        .iter()
                        .find(|(p, _)| *p == prefix && self.peek_at(1) == Some(b'='));
                    self.pos += 2;
                    found.map(|(_, op)| *op).ok_or(UnexpectedToken)?
                }
                None => return Err(UnexpectedEnd),
            };
            self.skip_ws();
            let value = match self.peek() {
                Some(b'"') | Some(b'\'') => self.parse_string()?,
                _ => self.parse_ident()?,
            };
            attr.value = Some(value.into_boxed_str());
            self.skip_ws();
            let flag = self.peek().map(|byte| byte.to_ascii_lowercase());
            self.pos += usize::from(matches!(flag, Some(b'i' | b's')));
            attr.case_insensitive = flag == Some(b'i');
            self.skip_ws();
        }
        if self.bump() != Some(b']') {
            return Err(UnexpectedToken);
        }
        Ok(attr)
    }

    #[inline(never)]
    fn parse_type(&mut self, out: &mut ParsedSelector) -> R<()> {
        let first = self.peek().ok_or(UnexpectedEnd)?;
        let ns = match first {
            b'|' => {
                self.pos += 1;
                NamespaceMatch::None
            }
            b'*' if self.peek_at(1) == Some(b'|') => {
                self.pos += 2;
                NamespaceMatch::Any
            }
            b'*' => {
                self.pos += 1;
                let op = match self.namespaces.default {
                    Some(ns) => SelectorOp::Tag {
                        name: TagName::EMPTY,
                        ns: NamespaceMatch::Id(ns),
                    },
                    None => SelectorOp::Universal,
                };
                self.push_op(out, op, Specificity::ZERO)?;
                return Ok(());
            }
            _ => {
                let prefix = self.parse_ident_cow()?;
                if self.peek() != Some(b'|') {
                    let ns = self
                        .namespaces
                        .default
                        .map_or(NamespaceMatch::Unprefixed, NamespaceMatch::Id);
                    self.push_op(
                        out,
                        SelectorOp::Tag {
                            name: TagName::from(prefix),
                            ns,
                        },
                        Specificity::new(0, 0, 1),
                    )?;
                    return Ok(());
                }
                self.pos += 1;
                let Some(ns) = self.namespaces.resolve_prefix(&prefix) else {
                    return Err(UnexpectedToken);
                };
                NamespaceMatch::Id(ns)
            }
        };
        if self.peek() == Some(b'*') {
            self.pos += 1;
            if ns == NamespaceMatch::Any {
                self.push_op(out, SelectorOp::Universal, Specificity::ZERO)?;
            } else {
                self.push_op(
                    out,
                    SelectorOp::Tag {
                        name: TagName::EMPTY,
                        ns,
                    },
                    Specificity::ZERO,
                )?;
            }
            return Ok(());
        }
        let name = TagName::from(self.parse_ident_cow()?);
        self.push_op(out, SelectorOp::Tag { name, ns }, Specificity::new(0, 0, 1))?;
        Ok(())
    }

    fn parse_compound(&mut self, out: &mut ParsedSelector) -> R<()> {
        let mut start = true;
        while let Some(byte) = self.peek() {
            let pseudo = out.pseudo_element.is_some();
            match byte {
                b'#' | b'.' if !pseudo => {
                    self.pos += 1;
                    let name = self.parse_ident()?;
                    let (op, spec) = match byte {
                        b'#' => (SelectorOp::Id(name.into()), Specificity::new(1, 0, 0)),
                        _ => (SelectorOp::Class(name.into()), Specificity::new(0, 1, 0)),
                    };
                    self.push_op(out, op, spec)?;
                }
                b'[' if !pseudo => {
                    let attr = self.parse_attr()?;
                    self.push_op(
                        out,
                        SelectorOp::Attr(Box::new(attr)),
                        Specificity::new(0, 1, 0),
                    )?;
                }
                b':' => self.parse_pseudo(out)?,
                b'*' | b'|' if start => self.parse_type(out)?,
                b'&' if !pseudo => {
                    self.pos += 1;
                    if self.peek().is_some_and(is_ident_start_byte) {
                        return Err(UnexpectedToken);
                    }
                    match self.nesting {
                        Some(parent) => {
                            let op = SelectorOp::Is(Arc::clone(&parent.list));
                            self.push_op(out, op, parent.specificity)?;
                        }
                        None => {
                            self.push_op(
                                out,
                                SelectorOp::Pseudo(PseudoClass::Scope),
                                Specificity::ZERO,
                            )?;
                        }
                    }
                }
                _ if start && is_ident_start_byte(byte) => self.parse_type(out)?,
                _ => break,
            }
            start = false;
        }
        Ok(())
    }

    fn parse_pseudo(&mut self, out: &mut ParsedSelector) -> R<()> {
        self.pos += 1;
        self.pos = skip_comments(self.src, self.pos);
        let double = self.peek() == Some(b':');
        self.pos += usize::from(double);
        if double {
            self.pos = skip_comments(self.src, self.pos);
        }
        let ident = self.parse_ident_cow()?;
        let name: &str = &ident;
        if double
            || packed_find_ci(
                LEGACY_PSEUDO_ELEMENT_NAMES,
                &LEGACY_PSEUDO_ELEMENT_OFFSETS,
                &LEGACY_PSEUDO_ELEMENT_LENS,
                name,
            )
            .is_some()
        {
            if !self.allow_pseudo_element {
                return Err(UnexpectedToken);
            }
            return self.parse_pseudo_element(name, out);
        }
        let (op, spec) = self.parse_pseudo_class(name)?;
        self.push_op(out, op, spec)?;
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn parse_pseudo_element(&mut self, name: &str, out: &mut ParsedSelector) -> R<()> {
        if crate::ascii::eq_ci(name, "part") {
            let part = self.take_paren()?.trim_ascii().to_owned();
            if part.is_empty() {
                return Err(UnexpectedToken);
            }
            note_pseudo_element(out, PseudoElement::Part)?;
            self.push_op(out, SelectorOp::Part(part.into()), Specificity::ZERO)?;
            return Ok(());
        }
        if crate::ascii::eq_ci(name, "slotted") {
            let list = self.parse_nested(false)?;
            let Some(selector) = list.first() else {
                return Err(UnexpectedToken);
            };
            if list.len() != 1
                || selector.pseudo_element.is_some()
                || selector
                    .ops
                    .iter()
                    .any(|op| matches!(op, SelectorOp::Combinator(_)))
            {
                return Err(UnexpectedToken);
            }
            let spec = selector.specificity;
            note_pseudo_element(out, PseudoElement::Slotted)?;
            let list = Arc::new(IsList::new(list.into_boxed_slice()));
            self.push_op(out, SelectorOp::Is(list), spec)?;
            return Ok(());
        }
        if crate::ascii::eq_ci(name, "cue") {
            if self.peek() == Some(b'(') && self.take_paren()?.trim_ascii().is_empty() {
                return Err(UnexpectedToken);
            }
            note_pseudo_element(out, PseudoElement::Cue)?;
            return Ok(());
        }
        let Some((element, functional)) = find_pseudo_element(name) else {
            if is_webkit_pseudo_element(name)
                && self.peek() != Some(b'(')
                && !is_known_pseudo_class_name(name)
            {
                note_pseudo_element(out, PseudoElement::Never)?;
                return Ok(());
            }
            return Err(UnknownPseudoElement);
        };
        if functional {
            if self.take_paren()?.trim_ascii().is_empty() {
                return Err(UnexpectedToken);
            }
        } else if self.peek() == Some(b'(') {
            return Err(UnknownPseudoElement);
        }
        note_pseudo_element(out, element)?;
        Ok(())
    }

    #[inline(never)]
    fn parse_pseudo_class(&mut self, name: &str) -> R<(SelectorOp, Specificity)> {
        let one = Specificity::new(0, 1, 0);
        if let Some(op) = simple_pseudo(name) {
            return Ok((op, one));
        }
        let kind = packed_find_ci(
            FUNCTIONAL_PSEUDO_NAMES,
            &FUNCTIONAL_PSEUDO_OFFSETS,
            &FUNCTIONAL_PSEUDO_LENS,
            name,
        )
        .and_then(|index| FUNCTIONAL_PSEUDO_VALUES.get(index).copied());
        let Some(kind) = kind else {
            return Err(UnknownPseudoClass);
        };
        match kind {
            FunctionalPseudo::Nth(kind, allow_of) => self.parse_nth(kind, allow_of),
            FunctionalPseudo::Is | FunctionalPseudo::Where | FunctionalPseudo::Not => {
                self.parse_pseudo_logical(kind)
            }
            FunctionalPseudo::Has => self.parse_pseudo_has(),
            FunctionalPseudo::Lang => self.parse_pseudo_lang(),
            FunctionalPseudo::Dir => self.parse_pseudo_dir(),
            FunctionalPseudo::Host | FunctionalPseudo::HostContext => {
                self.parse_pseudo_host(kind, one)
            }
            FunctionalPseudo::Any => self.parse_pseudo_any(),
            FunctionalPseudo::Never => self.parse_pseudo_never(),
        }
    }

    /// `:-webkit-any()` matches like `:is()` but is strict and has class specificity.
    #[cold]
    #[inline(never)]
    fn parse_pseudo_any(&mut self) -> R<(SelectorOp, Specificity)> {
        let list = self.parse_nested(false)?;
        let op = SelectorOp::Is(Arc::new(IsList::new(list.into_boxed_slice())));
        Ok((op, Specificity::new(0, 1, 0)))
    }

    #[cold]
    #[inline(never)]
    fn parse_pseudo_never(&mut self) -> R<(SelectorOp, Specificity)> {
        if self.take_paren()?.trim_ascii().is_empty() {
            return Err(UnexpectedToken);
        }
        Ok((SelectorOp::Pseudo(NEVER_MATCHES), Specificity::new(0, 1, 0)))
    }

    #[cold]
    #[inline(never)]
    fn parse_pseudo_logical(&mut self, kind: FunctionalPseudo) -> R<(SelectorOp, Specificity)> {
        let forgiving = !matches!(kind, FunctionalPseudo::Not) && !self.strict_nested;
        let list = self.parse_nested(forgiving)?;
        let spec = if matches!(kind, FunctionalPseudo::Where) {
            Specificity::ZERO
        } else {
            max_specificity(&list)
        };
        let op = if matches!(kind, FunctionalPseudo::Not) {
            SelectorOp::Not(list.into_boxed_slice())
        } else {
            SelectorOp::Is(Arc::new(IsList::new(list.into_boxed_slice())))
        };
        Ok((op, spec))
    }

    #[cold]
    #[inline(never)]
    fn parse_pseudo_has(&mut self) -> R<(SelectorOp, Specificity)> {
        if self.in_has {
            return Err(UnexpectedToken);
        }
        let list = self.parse_relative()?;
        let spec = max_specificity(&list);
        Ok((SelectorOp::Has(list.into_boxed_slice()), spec))
    }

    #[cold]
    #[inline(never)]
    fn parse_pseudo_lang(&mut self) -> R<(SelectorOp, Specificity)> {
        let raw = self.take_paren()?;
        let lang = raw
            .trim_ascii()
            .trim_matches('"')
            .trim_matches('\'')
            .to_ascii_lowercase();
        if lang.is_empty() {
            return Err(UnexpectedToken);
        }
        let one = Specificity::new(0, 1, 0);
        Ok((
            SelectorOp::Pseudo(PseudoClass::Lang(Box::new(LangTag::new(lang)))),
            one,
        ))
    }

    /// An unknown direction is valid and matches nothing.
    #[cold]
    #[inline(never)]
    fn parse_pseudo_dir(&mut self) -> R<(SelectorOp, Specificity)> {
        if self.bump() != Some(b'(') {
            return Err(UnexpectedToken);
        }
        self.skip_ws();
        let ident = self.parse_ident_cow()?;
        self.skip_ws();
        if self.bump() != Some(b')') {
            return Err(UnexpectedToken);
        }
        let dir = if crate::ascii::eq_ci(&ident, "rtl") {
            Some(true)
        } else {
            crate::ascii::eq_ci(&ident, "ltr").then_some(false)
        };
        let one = Specificity::new(0, 1, 0);
        Ok((SelectorOp::Pseudo(PseudoClass::Dir(dir)), one))
    }

    #[cold]
    #[inline(never)]
    fn parse_pseudo_host(
        &mut self,
        kind: FunctionalPseudo,
        one: Specificity,
    ) -> R<(SelectorOp, Specificity)> {
        if matches!(kind, FunctionalPseudo::Host) && self.peek() != Some(b'(') {
            return Ok((SelectorOp::Pseudo(PseudoClass::Host(None)), one));
        }
        let list = self.parse_nested(false)?;
        let spec = one.add(max_specificity(&list));
        let list = Box::new(SelectorSlice::from_vec(list));
        let pseudo = if matches!(kind, FunctionalPseudo::Host) {
            PseudoClass::Host(Some(list))
        } else {
            PseudoClass::HostContext(list)
        };
        Ok((SelectorOp::Pseudo(pseudo), spec))
    }

    #[cold]
    #[inline(never)]
    fn parse_nth(&mut self, kind: NthKind, allow_of: bool) -> R<(SelectorOp, Specificity)> {
        let content = self.take_paren()?;
        let (anb, of_part) = parse_nth_content(content)?;
        let mut spec = Specificity::new(0, 1, 0);
        let of = match of_part {
            Some(rest) => {
                if !allow_of {
                    return Err(UnexpectedToken);
                }
                let limits = self.limits;
                let depth = self.depth.saturating_add(1);
                let flags = ListFlags {
                    strict_nested: self.strict_nested,
                    ..ListFlags::nested(false, self.in_has)
                };
                let list = parse_list(
                    rest.trim_ascii(),
                    limits,
                    depth,
                    flags,
                    self.namespaces,
                    self.nesting,
                )?;
                spec = spec.add(max_specificity(&list));
                Some(Box::new(SelectorSlice::from_vec(list)))
            }
            None => None,
        };
        Ok((
            SelectorOp::Pseudo(PseudoClass::Nth(Box::new(NthSelector { kind, anb, of }))),
            spec,
        ))
    }

    #[cold]
    #[inline(never)]
    fn parse_nested(&mut self, forgiving: bool) -> R<Vec<CompiledSelector>> {
        let content = self.take_paren()?;
        let limits = self.limits;
        let depth = self.depth.saturating_add(1);
        let flags = ListFlags {
            strict_nested: self.strict_nested,
            ..ListFlags::nested(forgiving, self.in_has)
        };
        let list = parse_list(content, limits, depth, flags, self.namespaces, self.nesting)?;
        if list.is_empty() && !forgiving {
            return Err(UnexpectedToken);
        }
        Ok(list)
    }

    #[cold]
    #[inline(never)]
    fn parse_relative(&mut self) -> R<Vec<CompiledSelector>> {
        let content = self.take_paren()?;
        let limits = self.limits;
        let depth = self.depth.saturating_add(1);
        parse_list(
            content,
            limits,
            depth,
            ListFlags {
                strict_nested: self.strict_nested,
                ..ListFlags::relative()
            },
            self.namespaces,
            self.nesting,
        )
    }

    fn relative_comb(&mut self) -> Combinator {
        let comb = self.peek().and_then(combinator_for);
        self.pos += usize::from(comb.is_some());
        comb.unwrap_or(Combinator::Descendant)
    }

    #[inline(never)]
    fn parse_complex(&mut self, relative: bool) -> R<CompiledSelector> {
        if self.depth > self.limits.max_selector_depth {
            return Err(TooDeep);
        }
        self.skip_ws();
        let mut parsed = ParsedSelector::new();
        if relative {
            let leading = self.relative_comb();
            parsed.ops.push(SelectorOp::Anchor);
            parsed.ops.push(SelectorOp::Combinator(leading));
        }
        self.skip_ws();
        if let Some(parent) = self.nesting.filter(|_| self.nesting_leading) {
            let rest = self.src.get(self.pos..).unwrap_or("");
            if let Some(comb) = self.peek().and_then(combinator_for) {
                self.pos += 1;
                parsed.ops.push(SelectorOp::Is(Arc::clone(&parent.list)));
                parsed.ops.push(SelectorOp::Combinator(comb));
                parsed.specificity = parsed.specificity.add(parent.specificity);
                self.skip_ws();
            } else if !has_bare_amp(rest) {
                parsed.ops.push(SelectorOp::Is(Arc::clone(&parent.list)));
                parsed.specificity = parsed.specificity.add(parent.specificity);
                parsed
                    .ops
                    .push(SelectorOp::Combinator(Combinator::Descendant));
            }
        }
        loop {
            let start = parsed.ops.len();
            self.parse_compound(&mut parsed)?;
            let has_pseudo_element = parsed.pseudo_element.is_some();
            if parsed.ops.len() == start && !has_pseudo_element {
                return Err(UnexpectedToken);
            }
            let had_ws = self.skip_ws();
            let Some(byte) = self.peek() else {
                break;
            };
            let explicit = combinator_for(byte);
            let comb = match byte {
                b',' | b')' => break,
                _ => match explicit {
                    Some(comb) => comb,
                    None if had_ws => Combinator::Descendant,
                    None => return Err(UnexpectedToken),
                },
            };
            if has_pseudo_element {
                return Err(UnexpectedToken);
            }
            self.pos += usize::from(explicit.is_some());
            parsed.ops.push(SelectorOp::Combinator(comb));
            self.skip_ws();
        }
        if self.pos < self.src.len() {
            return Err(UnexpectedToken);
        }
        Ok(finish_selector(parsed, self.nesting))
    }
}

fn note_pseudo_element(out: &mut ParsedSelector, element: PseudoElement) -> R<()> {
    if let Some(previous) = out.pseudo_element {
        if !pseudo_element_allowed_after(previous, element) {
            return Err(UnexpectedToken);
        }
        // `::part()` keeps its own op; a following supported pseudo-element is the
        // pseudo-element Sand styles, so it is not a chain that matches nothing.
        if previous != PseudoElement::Part
            || !matches!(
                element,
                PseudoElement::Before | PseudoElement::After | PseudoElement::Marker
            )
        {
            out.pseudo_chain = true;
        }
    }
    out.pseudo_element = Some(element);
    out.specificity = out.specificity.add(Specificity::new(0, 0, 1));
    Ok(())
}

/// Follows `IsSimpleSelectorValidAfterPseudoElement` for chained pseudo-elements.
fn pseudo_element_allowed_after(previous: PseudoElement, next: PseudoElement) -> bool {
    match previous {
        PseudoElement::Part | PseudoElement::DetailsContent | PseudoElement::Never => {
            !matches!(next, PseudoElement::Part | PseudoElement::Slotted)
        }
        PseudoElement::Slotted => matches!(
            next,
            PseudoElement::Before
                | PseudoElement::After
                | PseudoElement::Marker
                | PseudoElement::Placeholder
                | PseudoElement::FileSelectorButton
                | PseudoElement::Backdrop
                | PseudoElement::ViewTransition
                | PseudoElement::Checkmark
                | PseudoElement::PickerIcon
                | PseudoElement::DetailsContent
                | PseudoElement::Never
        ),
        PseudoElement::Before | PseudoElement::After => next == PseudoElement::Marker,
        _ => false,
    }
}

fn attr_name(ident: Cow<'_, str>) -> AttrName {
    if ident.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return AttrName::from(ident.to_ascii_lowercase());
    }
    AttrName::from(ident)
}

fn is_webkit_pseudo_element(name: &str) -> bool {
    name.get(..8)
        .is_some_and(|head| crate::ascii::eq_ci(head, "-webkit-"))
}

fn is_known_pseudo_class_name(name: &str) -> bool {
    packed_find_ci(
        SIMPLE_PSEUDO_NAMES,
        &SIMPLE_PSEUDO_OFFSETS,
        &SIMPLE_PSEUDO_LENS,
        name,
    )
    .is_some()
        || packed_find_ci(
            FUNCTIONAL_PSEUDO_NAMES,
            &FUNCTIONAL_PSEUDO_OFFSETS,
            &FUNCTIONAL_PSEUDO_LENS,
            name,
        )
        .is_some()
}

fn has_bare_amp(src: &str) -> bool {
    let bytes = src.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if let Some(next) = skip_opaque(bytes, index, bytes.len()) {
            index = next;
            continue;
        }
        if bytes[index] == b'&' {
            return true;
        }
        index += 1;
    }
    false
}

const ATTR_OPS: &[(u8, AttrOp)] = &[
    (b'~', AttrOp::Includes),
    (b'|', AttrOp::DashMatch),
    (b'^', AttrOp::Prefix),
    (b'$', AttrOp::Suffix),
    (b'*', AttrOp::Substring),
];

/// Pseudo-classes Chrome accepts but Sand cannot evaluate match nothing; an unknown
/// `:dir()` direction is such an op.
const NEVER_MATCHES: PseudoClass = PseudoClass::Dir(None);

const COMBINATORS: &[(u8, Combinator)] = &[
    (b'>', Combinator::Child),
    (b'+', Combinator::NextSibling),
    (b'~', Combinator::SubsequentSibling),
];

fn combinator_for(byte: u8) -> Option<Combinator> {
    COMBINATORS
        .iter()
        .find(|(key, _)| *key == byte)
        .map(|&(_, comb)| comb)
}

packed_names!(
    PSEUDO_ELEMENT_NAMES, PSEUDO_ELEMENT_OFFSETS, PSEUDO_ELEMENT_LENS;
    "before", "after", "marker", "first-line", "first-letter", "placeholder",
    "selection", "backdrop", "file-selector-button", "cue", "details-content",
    "target-text", "search-text", "grammar-error", "spelling-error",
    "view-transition", "checkmark", "picker-icon", "slotted", "highlight",
    "view-transition-group", "view-transition-image-pair", "view-transition-old",
    "view-transition-new", "expand-icon", "interest-button", "-webkit-resizer",
    "-webkit-scrollbar", "-webkit-scrollbar-button", "-webkit-scrollbar-corner",
    "-webkit-scrollbar-thumb", "-webkit-scrollbar-track", "-webkit-scrollbar-track-piece",
    "scroll-marker", "scroll-marker-group", "scroll-button", "column", "picker",
    "select-listbox", "permission-icon", "view-transition-group-children",
);

const PSEUDO_ELEMENT_VALUES: [PseudoElement; PSEUDO_ELEMENT_LENS.len()] = [
    PseudoElement::Before,
    PseudoElement::After,
    PseudoElement::Marker,
    PseudoElement::FirstLine,
    PseudoElement::FirstLetter,
    PseudoElement::Placeholder,
    PseudoElement::Selection,
    PseudoElement::Backdrop,
    PseudoElement::FileSelectorButton,
    PseudoElement::Cue,
    PseudoElement::DetailsContent,
    PseudoElement::TargetText,
    PseudoElement::SearchText,
    PseudoElement::GrammarError,
    PseudoElement::SpellingError,
    PseudoElement::ViewTransition,
    PseudoElement::Checkmark,
    PseudoElement::PickerIcon,
    PseudoElement::Slotted,
    PseudoElement::Highlight,
    PseudoElement::ViewTransition,
    PseudoElement::ViewTransition,
    PseudoElement::ViewTransition,
    PseudoElement::ViewTransition,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::Never,
    PseudoElement::ViewTransition,
];

const PSEUDO_ELEMENT_FUNCTIONAL: [bool; PSEUDO_ELEMENT_LENS.len()] = [
    false, false, false, false, false, false, false, false, false, false, false, false, false,
    false, false, false, false, false, true, true, true, true, true, true, false, false, false,
    false, false, false, false, false, false, false, false, true, false, true, false, false, true,
];

packed_names!(
    LEGACY_PSEUDO_ELEMENT_NAMES, LEGACY_PSEUDO_ELEMENT_OFFSETS, LEGACY_PSEUDO_ELEMENT_LENS;
    "before", "after", "first-line", "first-letter",
);

packed_values!(
    SIMPLE_PSEUDO_ELEMENT_NAMES,
    SIMPLE_PSEUDO_ELEMENT_OFFSETS,
    SIMPLE_PSEUDO_ELEMENT_LENS,
    SIMPLE_PSEUDO_ELEMENT_VALUES: PseudoElement;
    "before" => PseudoElement::Before,
    "after" => PseudoElement::After,
);

fn find_pseudo_element(name: &str) -> Option<(PseudoElement, bool)> {
    let index = packed_find_ci(
        PSEUDO_ELEMENT_NAMES,
        &PSEUDO_ELEMENT_OFFSETS,
        &PSEUDO_ELEMENT_LENS,
        name,
    )?;
    Some((
        *PSEUDO_ELEMENT_VALUES.get(index)?,
        *PSEUDO_ELEMENT_FUNCTIONAL.get(index)?,
    ))
}

packed_values!(
    SIMPLE_PSEUDO_NAMES,
    SIMPLE_PSEUDO_OFFSETS,
    SIMPLE_PSEUDO_LENS,
    SIMPLE_PSEUDO_VALUES: PseudoClass;
    "hover" => PseudoClass::State(ElementState::HOVER),
    "active" => PseudoClass::State(ElementState::ACTIVE),
    "focus" => PseudoClass::State(ElementState::FOCUS),
    "focus-within" => PseudoClass::State(ElementState::FOCUS_WITHIN),
    "focus-visible" => PseudoClass::State(ElementState::FOCUS_VISIBLE),
    "checked" => PseudoClass::State(ElementState::CHECKED),
    "indeterminate" => PseudoClass::State(ElementState::INDETERMINATE),
    "disabled" => PseudoClass::State(ElementState::DISABLED),
    "enabled" => PseudoClass::State(ElementState::ENABLED),
    "required" => PseudoClass::State(ElementState::REQUIRED),
    "optional" => PseudoClass::State(ElementState::OPTIONAL),
    "read-only" => PseudoClass::State(ElementState::READ_ONLY),
    "read-write" => PseudoClass::State(ElementState::READ_WRITE),
    "valid" => PseudoClass::State(ElementState::VALID),
    "invalid" => PseudoClass::State(ElementState::INVALID),
    "user-valid" => PseudoClass::State(ElementState::USER_VALID),
    "user-invalid" => PseudoClass::State(ElementState::USER_INVALID),
    "in-range" => PseudoClass::State(ElementState::IN_RANGE),
    "out-of-range" => PseudoClass::State(ElementState::OUT_OF_RANGE),
    "link" => PseudoClass::AnyLink,
    "visited" => PseudoClass::State(ElementState::VISITED),
    "target" => PseudoClass::State(ElementState::TARGET),
    "default" => PseudoClass::State(ElementState::DEFAULT),
    "defined" => PseudoClass::State(ElementState::DEFINED),
    "fullscreen" => PseudoClass::State(ElementState::FULLSCREEN),
    "modal" => PseudoClass::State(ElementState::MODAL),
    "popover-open" => PseudoClass::State(ElementState::POPOVER_OPEN),
    "open" => PseudoClass::State(ElementState::OPEN),
    "placeholder-shown" => PseudoClass::State(ElementState::PLACEHOLDER_SHOWN),
    "autofill" => PseudoClass::State(ElementState::AUTOFILL),
    "root" => PseudoClass::Root,
    "empty" => PseudoClass::Empty,
    "first-child" => PseudoClass::FirstChild,
    "last-child" => PseudoClass::LastChild,
    "only-child" => PseudoClass::OnlyChild,
    "first-of-type" => PseudoClass::FirstOfType,
    "last-of-type" => PseudoClass::LastOfType,
    "only-of-type" => PseudoClass::OnlyOfType,
    "scope" => PseudoClass::Scope,
    "any-link" => PseudoClass::AnyLink,
    "-webkit-any-link" => PseudoClass::AnyLink,
    "-webkit-autofill" => PseudoClass::State(ElementState::AUTOFILL),
    "-webkit-full-screen" => PseudoClass::State(ElementState::FULLSCREEN),
    "-webkit-full-screen-ancestor" => NEVER_MATCHES,
    "-webkit-drag" => NEVER_MATCHES,
    "-webkit-full-page-media" => NEVER_MATCHES,
    "active-view-transition" => NEVER_MATCHES,
    "buffering" => NEVER_MATCHES,
    "corner-present" => NEVER_MATCHES,
    "current" => NEVER_MATCHES,
    "decrement" => NEVER_MATCHES,
    "double-button" => NEVER_MATCHES,
    "end" => NEVER_MATCHES,
    "future" => NEVER_MATCHES,
    "granted" => NEVER_MATCHES,
    "horizontal" => NEVER_MATCHES,
    "increment" => NEVER_MATCHES,
    "interest-source" => NEVER_MATCHES,
    "interest-target" => NEVER_MATCHES,
    "muted" => NEVER_MATCHES,
    "navigation-source" => NEVER_MATCHES,
    "no-button" => NEVER_MATCHES,
    "past" => NEVER_MATCHES,
    "paused" => NEVER_MATCHES,
    "picture-in-picture" => NEVER_MATCHES,
    "playing" => NEVER_MATCHES,
    "seeking" => NEVER_MATCHES,
    "single-button" => NEVER_MATCHES,
    "stalled" => NEVER_MATCHES,
    "start" => NEVER_MATCHES,
    "target-after" => NEVER_MATCHES,
    "target-before" => NEVER_MATCHES,
    "target-current" => NEVER_MATCHES,
    "tool-form-active" => NEVER_MATCHES,
    "tool-submit-active" => NEVER_MATCHES,
    "unbounded" => NEVER_MATCHES,
    "vertical" => NEVER_MATCHES,
    "volume-locked" => NEVER_MATCHES,
    "window-inactive" => NEVER_MATCHES,
    "xr-overlay" => NEVER_MATCHES,
);

/// The nine simple pseudo-classes the fast path admits.
fn is_fast_pseudo(pseudo: &PseudoClass) -> bool {
    let fast_states = ElementState::HOVER.0
        | ElementState::FOCUS.0
        | ElementState::ACTIVE.0
        | ElementState::VISITED.0
        | ElementState::DISABLED.0
        | ElementState::CHECKED.0
        | ElementState::FOCUS_VISIBLE.0;
    match pseudo {
        PseudoClass::State(state) => state.0 & fast_states != 0,
        PseudoClass::FirstChild | PseudoClass::LastChild => true,
        _ => false,
    }
}

#[derive(Clone, Copy)]
enum FunctionalPseudo {
    Is,
    Where,
    Not,
    Has,
    Lang,
    Dir,
    Host,
    HostContext,
    Any,
    Never,
    Nth(NthKind, bool),
}

packed_values!(
    FUNCTIONAL_PSEUDO_NAMES,
    FUNCTIONAL_PSEUDO_OFFSETS,
    FUNCTIONAL_PSEUDO_LENS,
    FUNCTIONAL_PSEUDO_VALUES: FunctionalPseudo;
    "is" => FunctionalPseudo::Is,
    "where" => FunctionalPseudo::Where,
    "not" => FunctionalPseudo::Not,
    "has" => FunctionalPseudo::Has,
    "lang" => FunctionalPseudo::Lang,
    "dir" => FunctionalPseudo::Dir,
    "host" => FunctionalPseudo::Host,
    "host-context" => FunctionalPseudo::HostContext,
    "-webkit-any" => FunctionalPseudo::Any,
    "state" => FunctionalPseudo::Never,
    "active-view-transition-type" => FunctionalPseudo::Never,
    "nth-child" => FunctionalPseudo::Nth(NthKind::Child, true),
    "nth-last-child" => FunctionalPseudo::Nth(NthKind::LastChild, true),
    "nth-of-type" => FunctionalPseudo::Nth(NthKind::OfType, false),
    "nth-last-of-type" => FunctionalPseudo::Nth(NthKind::LastOfType, false),
);

fn lookup_simple_pseudo(name: &str) -> Option<PseudoClass> {
    let index = packed_find_ci(
        SIMPLE_PSEUDO_NAMES,
        &SIMPLE_PSEUDO_OFFSETS,
        &SIMPLE_PSEUDO_LENS,
        name,
    )?;
    SIMPLE_PSEUDO_VALUES.get(index).cloned()
}

fn simple_pseudo(name: &str) -> Option<SelectorOp> {
    Some(SelectorOp::Pseudo(lookup_simple_pseudo(name)?))
}

/// State pseudo-class bits only; structural pseudo-classes return None.
pub(super) fn simple_pseudo_state(name: &str) -> Option<ElementState> {
    match lookup_simple_pseudo(name)? {
        PseudoClass::State(state) => Some(state),
        _ => None,
    }
}

pub(super) fn is_supported_pseudo_element(name: &str) -> bool {
    if crate::ascii::eq_ci(name, "part") {
        return true;
    }
    matches!(
        find_pseudo_element(name),
        Some((
            PseudoElement::Before
                | PseudoElement::After
                | PseudoElement::Marker
                | PseudoElement::FirstLine
                | PseudoElement::FirstLetter
                | PseudoElement::Slotted,
            _
        ))
    )
}

fn max_specificity(list: &[CompiledSelector]) -> Specificity {
    list.iter()
        .map(|s| s.specificity)
        .max()
        .unwrap_or(Specificity::ZERO)
}

pub(super) fn skip_comments(src: &str, mut pos: usize) -> usize {
    let bytes = src.as_bytes();
    while bytes.get(pos) == Some(&b'/') && bytes.get(pos + 1) == Some(&b'*') {
        let rest = src.get(pos + 2..).unwrap_or("");
        pos += 2 + rest.find("*/").map_or(rest.len(), |at| at + 2);
    }
    pos
}

fn skip_ws_comments(src: &str, mut pos: usize) -> usize {
    let bytes = src.as_bytes();
    loop {
        while bytes.get(pos).is_some_and(|b| b.is_ascii_whitespace()) {
            pos += 1;
        }
        let next = skip_comments(src, pos);
        if next == pos {
            return pos;
        }
        pos = next;
    }
}

fn parse_nth_int(src: &str, start: usize, end: usize, sign: i32) -> R<i32> {
    let digits = src.get(start..end).ok_or(InvalidNth)?;
    let mut value: i64 = 0;
    for byte in digits.bytes() {
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(byte.wrapping_sub(b'0')));
    }
    let signed = value.saturating_mul(i64::from(sign));
    Ok(signed.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
}

fn nth_ident_boundary(bytes: &[u8], pos: usize) -> bool {
    !bytes.get(pos).is_some_and(|&b| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'\\') || b >= 0x80
    })
}

#[cold]
#[inline(never)]
fn parse_nth_content(src: &str) -> R<(AnPlusB, Option<&str>)> {
    let bytes = src.as_bytes();
    let mut pos = skip_ws_comments(src, 0);
    let start = pos;
    let sign = match bytes.get(pos) {
        Some(b'+') => {
            pos += 1;
            1
        }
        Some(b'-') => {
            pos += 1;
            -1
        }
        _ => 1,
    };
    let odd = pos == start
        && src
            .get(pos..pos + 3)
            .is_some_and(|w| crate::ascii::eq_ci(w, "odd"));
    let even = pos == start
        && src
            .get(pos..pos + 4)
            .is_some_and(|w| crate::ascii::eq_ci(w, "even"));
    let (a, b, anb_end) = if odd && nth_ident_boundary(bytes, pos + 3) {
        (2, 1, pos + 3)
    } else if even && nth_ident_boundary(bytes, pos + 4) {
        (2, 0, pos + 4)
    } else {
        let digits = pos;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        let has_digits = pos > digits;
        let has_n = matches!(bytes.get(pos), Some(b'n' | b'N'));
        if !has_digits && !has_n {
            return Err(InvalidNth);
        }
        let int_part = if has_digits {
            parse_nth_int(src, digits, pos, sign)?
        } else {
            sign
        };
        if !has_n {
            (0, int_part, pos)
        } else {
            let end = pos + 1;
            let next = skip_ws_comments(src, end);
            let (b, anb_end) = if matches!(bytes.get(next), Some(b'+' | b'-')) {
                let b_sign = if bytes.get(next) == Some(&b'-') {
                    -1
                } else {
                    1
                };
                let b_start = skip_ws_comments(src, next + 1);
                let mut b_end = b_start;
                while bytes.get(b_end).is_some_and(u8::is_ascii_digit) {
                    b_end += 1;
                }
                if b_end == b_start {
                    return Err(InvalidNth);
                }
                (parse_nth_int(src, b_start, b_end, b_sign)?, b_end)
            } else {
                (0, end)
            };
            (int_part, b, anb_end)
        }
    };
    let after = skip_ws_comments(src, anb_end);
    if after >= bytes.len() {
        return Ok((AnPlusB { a, b }, None));
    }
    let is_of = after > anb_end
        && src
            .get(after..after + 2)
            .is_some_and(|w| crate::ascii::eq_ci(w, "of"))
        && nth_ident_boundary(bytes, after + 2);
    if !is_of {
        return Err(InvalidNth);
    }
    let rest = src.get(after + 2..).ok_or(InvalidNth)?;
    Ok((AnPlusB { a, b }, Some(rest)))
}

/// The namespaces that a sheet or a caller declared for the prefixes in its selectors.
#[derive(Default)]
pub struct NamespaceMap {
    default: Option<NamespaceId>,
    prefixes: std::collections::HashMap<String, NamespaceId>,
}

impl NamespaceMap {
    pub fn from_declarations(default: Option<&str>, prefixes: &[(String, String)]) -> Self {
        let named = prefixes
            .iter()
            .map(|(prefix, url)| (prefix.clone(), namespace_id_for_url(url)));
        Self {
            default: default.map(namespace_id_for_url),
            prefixes: named.collect(),
        }
    }

    pub(crate) fn declare(&mut self, prelude: &str) {
        let (prefix, url) = split_namespace_decl(prelude);
        let ns = namespace_id_for_url(url);
        match prefix {
            Some(prefix) => self.declare_prefix(prefix, ns),
            None => self.default = Some(ns),
        }
    }

    fn declare_prefix(&mut self, prefix: &str, ns: NamespaceId) {
        self.prefixes.insert(prefix.to_owned(), ns);
    }

    fn resolve_prefix(&self, prefix: &str) -> Option<NamespaceId> {
        self.prefixes.get(prefix).copied()
    }
}

fn split_namespace_decl(text: &str) -> (Option<&str>, &str) {
    let text = text.trim_ascii();
    let url_form = text
        .get(..4)
        .is_some_and(|head| crate::ascii::eq_ci(head, "url("));
    if url_form || text.starts_with('"') || text.starts_with('\'') {
        return (None, namespace_url(text));
    }
    match text.find(|c: char| c.is_ascii_whitespace()) {
        Some(pos) => (
            text.get(..pos),
            namespace_url(text.get(pos..).unwrap_or("").trim_ascii()),
        ),
        None => (None, namespace_url(text)),
    }
}

fn namespace_url(text: &str) -> &str {
    let text = text.trim_ascii();
    let inner = if text
        .get(..4)
        .is_some_and(|head| crate::ascii::eq_ci(head, "url("))
    {
        let rest = text.get(4..).unwrap_or("");
        rest.strip_suffix(')').unwrap_or(rest).trim_ascii()
    } else {
        text
    };
    inner
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            inner
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
        .unwrap_or(inner)
}

fn namespace_id_for_url(url: &str) -> NamespaceId {
    if crate::ascii::eq_ci(url, "http://www.w3.org/1999/xhtml") {
        NamespaceId::Html
    } else if crate::ascii::eq_ci(url, "http://www.w3.org/2000/svg") {
        NamespaceId::Svg
    } else if crate::ascii::eq_ci(url, "http://www.w3.org/1998/Math/MathML") {
        NamespaceId::MathMl
    } else {
        NamespaceId::Other
    }
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch == '-' || ch == '\\' || !ch.is_ascii() || ch.is_ascii_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    is_ident_start(ch) || ch.is_ascii_digit()
}

fn is_ident_start_byte(byte: u8) -> bool {
    is_ident_start(char::from(byte))
}

/// Mutable state threaded through the single build-time walk over a selector.
struct Walk {
    flags: SelectorFeatureFlags,
    chains: u32,
    in_nth_of: bool,
    nesting_ptr: usize,
    nesting: BranchSummary,
    nesting_flags: SelectorFeatureFlags,
    nesting_chains: u32,
    /// False when the caller derives the ancestor mask from the ops itself.
    want_ancestor: bool,
}

impl Walk {
    fn new(nesting: Option<&NestingParent>) -> Self {
        Self {
            flags: SelectorFeatureFlags::default(),
            chains: 0,
            in_nth_of: false,
            nesting_ptr: nesting.map_or(0, |parent| Arc::as_ptr(&parent.list) as usize),
            nesting: nesting.map_or(BranchSummary::default(), |parent| parent.summary),
            nesting_flags: nesting.map_or(SelectorFeatureFlags::default(), |parent| parent.flags),
            nesting_chains: nesting.map_or(0, |parent| parent.chains),
            want_ancestor: true,
        }
    }

    fn merge_nesting(&mut self) {
        let flags = self.nesting_flags;
        self.flags.states = self.flags.states.union(flags.states);
        self.flags.has_attrs |= flags.has_attrs;
        self.flags.uses_structural |= flags.uses_structural;
        self.flags.uses_has |= flags.uses_has;
        self.flags.needs_memo |= flags.needs_memo;
        self.flags.has_branch_masks |= flags.has_branch_masks;
        self.chains = self.chains.saturating_add(self.nesting_chains).min(2);
    }

    fn is_nesting_list(&self, list: &Arc<IsList>) -> bool {
        self.nesting_ptr != 0 && Arc::as_ptr(list) as usize == self.nesting_ptr
    }
}

/// Shared compiled parent of a nested style rule, with the summary needed to
/// analyze children without walking the parent again.
#[derive(Clone)]
pub(crate) struct NestingParent {
    /// The parent rule's own selectors, for declarations that follow a nested rule.
    pub(crate) rule_list: Arc<IsList>,
    /// What `&` matches: `rule_list` without its pseudo-element branches.
    list: Arc<IsList>,
    summary: BranchSummary,
    flags: SelectorFeatureFlags,
    chains: u32,
    specificity: Specificity,
}

impl NestingParent {
    pub(crate) fn from_selectors(
        selectors: Vec<CompiledSelector>,
        outer: Option<&NestingParent>,
    ) -> Self {
        let rule_list = Arc::new(IsList::new(selectors.into_boxed_slice()));
        let list = if rule_list.iter().any(|s| s.pseudo_element.is_some()) {
            let elements = rule_list.iter().filter(|s| s.pseudo_element.is_none());
            Arc::new(IsList::new(elements.cloned().collect()))
        } else {
            Arc::clone(&rule_list)
        };
        let specificity = max_specificity(&list);
        let mut flags = SelectorFeatureFlags::default();
        let mut chains = 0u32;
        let mut summary = BranchSummary::default();
        let mut first = true;
        for selector in list.iter() {
            let mut walk = Walk::new(outer);
            let sum = analyze(&selector.ops, &mut walk);
            let with_self = [
                sum.ancestor[0] | sum.self_mask[0],
                sum.ancestor[1] | sum.self_mask[1],
            ];
            if first {
                summary = BranchSummary {
                    ancestor: sum.ancestor,
                    with_self,
                    states: sum.states,
                    bloom: sum.bloom,
                };
                first = false;
            } else {
                summary.ancestor[0] &= sum.ancestor[0];
                summary.ancestor[1] &= sum.ancestor[1];
                summary.with_self[0] &= with_self[0];
                summary.with_self[1] &= with_self[1];
                summary.states = ElementState(summary.states.0 & sum.states.0);
                summary.bloom[0] &= sum.bloom[0];
                summary.bloom[1] &= sum.bloom[1];
            }
            let inner = walk.flags;
            flags.states = flags.states.union(inner.states);
            flags.has_attrs |= inner.has_attrs;
            flags.uses_structural |= inner.uses_structural;
            flags.uses_has |= inner.uses_has;
            flags.needs_memo |= inner.needs_memo;
            flags.has_branch_masks |= inner.has_branch_masks;
            chains = chains.saturating_add(walk.chains).min(2);
        }
        Self {
            rule_list,
            list,
            summary,
            flags,
            chains,
            specificity,
        }
    }
}

/// Everything derived from one op list: rightmost op, ancestor/self masks,
/// required states and bloom mask. Nested lists return their own summary.
#[derive(Clone, Copy, Default)]
struct Summary {
    ancestor: [u64; 2],
    self_mask: [u64; 2],
    states: ElementState,
    bloom: [u64; 2],
    rightmost_rank: u8,
    rightmost_index: u32,
}

#[derive(Clone, Copy, Default)]
struct BranchSummary {
    ancestor: [u64; 2],
    with_self: [u64; 2],
    states: ElementState,
    bloom: [u64; 2],
}

fn rightmost_rank(op: &SelectorOp) -> u8 {
    match op {
        SelectorOp::Id(_) => 4,
        SelectorOp::Class(_) => 3,
        SelectorOp::Attr(_) => 2,
        SelectorOp::Tag { name, .. } if !name.is_empty() => 1,
        _ => 0,
    }
}

fn add_subject_key(
    sum: &mut Summary,
    name: &str,
    in_ancestors: bool,
    subject: bool,
    want_ancestor: bool,
) {
    if !want_ancestor || (!in_ancestors && !subject) {
        return;
    }
    let hash = hash_str(name);
    if in_ancestors {
        set_mask_bit(&mut sum.ancestor, hash);
    }
    if subject {
        set_mask_bit(&mut sum.self_mask, hash);
    }
}

fn update_rightmost(sum: &mut Summary, op: &SelectorOp, index: usize, subject: bool) {
    if !subject {
        return;
    }
    let rank = rightmost_rank(op);
    if rank > sum.rightmost_rank {
        sum.rightmost_rank = rank;
        sum.rightmost_index = u32::try_from(index).unwrap_or(u32::MAX);
    }
}

fn analyze(ops: &[SelectorOp], walk: &mut Walk) -> Summary {
    let mut sum = Summary {
        rightmost_index: u32::MAX,
        ..Summary::default()
    };
    let mut in_ancestors = false;
    let mut subject = true;
    for (index, op) in ops.iter().enumerate() {
        match op {
            SelectorOp::Combinator(comb) => {
                in_ancestors = matches!(comb, Combinator::Child | Combinator::Descendant);
                subject = false;
                if matches!(
                    comb,
                    Combinator::Descendant
                        | Combinator::NextSibling
                        | Combinator::SubsequentSibling
                ) {
                    walk.chains = walk.chains.saturating_add(1);
                }
            }
            SelectorOp::Id(name) => {
                add_subject_key(&mut sum, name, in_ancestors, subject, walk.want_ancestor);
                set_mask_bit(&mut sum.bloom, doc_bloom_hash(name));
                update_rightmost(&mut sum, op, index, subject);
            }
            SelectorOp::Class(name) => {
                add_subject_key(&mut sum, name, in_ancestors, subject, walk.want_ancestor);
                set_mask_bit(&mut sum.bloom, doc_bloom_hash(name));
                update_rightmost(&mut sum, op, index, subject);
            }
            SelectorOp::Attr(attr) => {
                walk.flags.has_attrs = true;
                set_mask_bit(&mut sum.bloom, doc_bloom_hash(&attr.name));
                update_rightmost(&mut sum, op, index, subject);
            }
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                add_subject_key(&mut sum, name, in_ancestors, subject, walk.want_ancestor);
                set_mask_bit(&mut sum.bloom, doc_bloom_hash(name));
                update_rightmost(&mut sum, op, index, subject);
            }
            SelectorOp::Pseudo(PseudoClass::State(state)) => {
                sum.states = sum.states.union(*state);
                walk.flags.states = walk.flags.states.union(*state);
            }
            SelectorOp::Pseudo(PseudoClass::AnyLink) => {
                let link = ElementState::LINK.union(ElementState::VISITED);
                walk.flags.states = walk.flags.states.union(link);
            }
            SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                walk.flags.uses_structural = true;
                if let Some(list) = &nth.of {
                    if walk.in_nth_of {
                        walk.flags.needs_memo = true;
                    }
                    let outer = walk.in_nth_of;
                    walk.in_nth_of = true;
                    for selector in list.iter() {
                        analyze(&selector.ops, walk);
                    }
                    walk.in_nth_of = outer;
                }
            }
            SelectorOp::Pseudo(pseudo) if is_structural_pseudo(pseudo) => {
                walk.flags.uses_structural = true;
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
            | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                for selector in list.iter() {
                    analyze(&selector.ops, walk);
                }
            }
            SelectorOp::Is(list) => {
                walk.flags.has_branch_masks |= !list.branch_masks.is_empty();
                let inner = if walk.is_nesting_list(list) {
                    walk.merge_nesting();
                    walk.nesting
                } else {
                    intersect_branches(list, walk)
                };
                if walk.want_ancestor {
                    add_is_bits(&mut sum, inner, in_ancestors, subject);
                }
                sum.states = sum.states.union(inner.states);
                sum.bloom[0] |= inner.bloom[0];
                sum.bloom[1] |= inner.bloom[1];
            }
            SelectorOp::Has(list) => {
                walk.flags.uses_has = true;
                let inner = intersect_branches(list, walk);
                sum.states = sum.states.union(inner.states);
                sum.bloom[0] |= inner.bloom[0];
                sum.bloom[1] |= inner.bloom[1];
            }
            SelectorOp::Not(list) => {
                for selector in list.iter() {
                    analyze(&selector.ops, walk);
                }
            }
            _ => {}
        }
    }
    sum
}

fn intersect_branches(list: &[CompiledSelector], walk: &mut Walk) -> BranchSummary {
    intersect_summaries(list, |ops| analyze(ops, walk))
}

/// Ancestor hash mask of `ops`, without the feature flags and bloom `analyze` collects.
pub(crate) fn ancestor_mask(ops: &[SelectorOp]) -> [u64; 2] {
    ancestor_summary(ops).ancestor
}

fn ancestor_summary(ops: &[SelectorOp]) -> Summary {
    let mut sum = Summary::default();
    let mut in_ancestors = false;
    let mut subject = true;
    for op in ops {
        match op {
            SelectorOp::Combinator(comb) => {
                in_ancestors = matches!(comb, Combinator::Child | Combinator::Descendant);
                subject = false;
            }
            SelectorOp::Id(name) => add_subject_key(&mut sum, name, in_ancestors, subject, true),
            SelectorOp::Class(name) => add_subject_key(&mut sum, name, in_ancestors, subject, true),
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                add_subject_key(&mut sum, name, in_ancestors, subject, true);
            }
            SelectorOp::Is(list) => {
                let inner = BranchSummary {
                    ancestor: list.ancestor_mask,
                    with_self: list.with_self_mask,
                    ..BranchSummary::default()
                };
                add_is_bits(&mut sum, inner, in_ancestors, subject);
            }
            _ => {}
        }
    }
    sum
}

/// Ancestor and subject masks every branch of a nested list requires.
pub(crate) fn intersect_ancestor_masks(branches: &[CompiledSelector]) -> ([u64; 2], [u64; 2]) {
    let summary = intersect_summaries(branches, ancestor_summary);
    (summary.ancestor, summary.with_self)
}

fn add_is_bits(sum: &mut Summary, inner: BranchSummary, in_ancestors: bool, subject: bool) {
    let (ancestor, with_self) = (inner.ancestor, inner.with_self);
    let bits = if in_ancestors { with_self } else { ancestor };
    sum.ancestor[0] |= bits[0];
    sum.ancestor[1] |= bits[1];
    if subject {
        sum.self_mask[0] |= with_self[0];
        sum.self_mask[1] |= with_self[1];
    }
}

fn intersect_summaries(
    list: &[CompiledSelector],
    mut summarize: impl FnMut(&[SelectorOp]) -> Summary,
) -> BranchSummary {
    let mut out = BranchSummary::default();
    let mut first = true;
    for selector in list.iter() {
        let inner = summarize(&selector.ops);
        let with_self = [
            inner.ancestor[0] | inner.self_mask[0],
            inner.ancestor[1] | inner.self_mask[1],
        ];
        if first {
            out.ancestor = inner.ancestor;
            out.with_self = with_self;
            out.states = inner.states;
            out.bloom = inner.bloom;
            first = false;
        } else {
            out.ancestor[0] &= inner.ancestor[0];
            out.ancestor[1] &= inner.ancestor[1];
            out.with_self[0] &= with_self[0];
            out.with_self[1] &= with_self[1];
            out.states = ElementState(out.states.0 & inner.states.0);
            out.bloom[0] &= inner.bloom[0];
            out.bloom[1] &= inner.bloom[1];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOP: ListFlags = ListFlags {
        forgiving: false,
        strict_nested: false,
        relative: false,
        in_has: false,
        allow_pseudo_element: true,
        nesting_leading: false,
    };

    fn fast_selector_list(input: &str) -> Option<SelectorList> {
        let mut selectors = Vec::new();
        let parsed = try_parse_simple_selector_into(input, None, &mut selectors);
        parsed.then_some(SelectorList { selectors })
    }

    #[test]
    fn simple_selector_fast_path_matches_general_parser() {
        for input in [
            ".foo",
            "#bar",
            "div",
            "div.a.b",
            "ul > li.active",
            "header nav a.link",
        ] {
            let general = parse_list(
                input,
                &StyleLimits::default(),
                0,
                TOP,
                &NamespaceMap::default(),
                None,
            )
            .unwrap()
            .remove(0);
            let fast = fast_selector_list(input).unwrap().selectors;
            assert_eq!(fast, vec![general], "{input}");
        }
    }

    #[test]
    fn simple_selector_fast_path_rejects_complex_input() {
        for input in [
            ":hover",
            "[attr]",
            ".a\\:b",
            "div + p",
            "/*c*/.a",
            ".a,",
            ",.a",
            "h1,h2,h3,h4,h5,h6,div,span,p",
        ] {
            assert!(fast_selector_list(input).is_none(), "{input}");
        }
    }

    #[test]
    fn simple_selector_fast_path_matches_general_parser_for_lists() {
        for input in ["h1, h2, h3", ".a > .b, #c .d"] {
            let general = parse_list(
                input,
                &StyleLimits::default(),
                0,
                TOP,
                &NamespaceMap::default(),
                None,
            )
            .unwrap();
            let fast = fast_selector_list(input).unwrap().selectors;
            assert_eq!(fast, general, "{input}");
        }
    }

    #[test]
    fn ancestor_hash_mask_ignores_attribute_names() {
        let selector = parse_list(
            "html[data-theme=dark] .highlight .p",
            &StyleLimits::default(),
            0,
            TOP,
            &NamespaceMap::default(),
            None,
        )
        .unwrap()
        .remove(0);
        let mut expected = [0u64; 2];
        set_mask_bit(&mut expected, hash_str("html"));
        set_mask_bit(&mut expected, hash_str("highlight"));
        assert_eq!(ancestor_mask(&selector.ops), expected);
    }

    fn parse_one(input: &str) -> CompiledSelector {
        parse_list(
            input,
            &StyleLimits::default(),
            0,
            TOP,
            &NamespaceMap::default(),
            None,
        )
        .unwrap()
        .remove(0)
    }

    #[test]
    fn has_propagates_requirements() {
        let missing = doc_bloom_hash("missing");
        let low = 1u64 << (missing & 63);
        let high = 1u64 << ((missing >> 6) & 63);

        let has_class = parse_one("body:has(.missing)");
        assert_ne!(has_class.doc_bloom_mask[0] & low, 0);
        assert_ne!(has_class.doc_bloom_mask[1] & high, 0);

        let has_state = parse_one(".btn:has(:focus-visible)");
        assert_eq!(has_state.required_states, ElementState::FOCUS_VISIBLE);

        let negated = parse_one(".card:not(:has(.missing))");
        assert_eq!(negated.doc_bloom_mask[0] & low, 0);
        assert_eq!(negated.doc_bloom_mask[1] & high, 0);
    }

    #[test]
    fn ancestor_hash_mask_tracks_ancestors_across_sibling_combinators() {
        let cases: &[(&str, &[&str])] = &[
            (
                ".ant-radio-wrapper span.ant-radio + *",
                &["ant-radio-wrapper"],
            ),
            (".foo + .bar .baz", &["bar"]),
            (".parent > .a + .b > .c", &["parent", "b"]),
        ];
        for &(input, names) in cases {
            let mut expected = [0u64; 2];
            for &name in names {
                set_mask_bit(&mut expected, hash_str(name));
            }
            let selector = parse_one(input);
            assert_eq!(ancestor_mask(&selector.ops), expected, "{input}");
        }
    }

    #[test]
    fn ancestor_hash_mask_intersects_is_branches() {
        let cases: &[(&str, &[&str])] = &[
            (":where(.space-y-4 > :not(:last-child))", &["space-y-4"]),
            (":where(.a > .b)", &["a"]),
            (":is(.a .x, .a .y)", &["a"]),
            (":is(.a .x, .c .x)", &[]),
            (":is(:is(.a .x), .a .y)", &["a"]),
            (":is(:is(.a .x), .b .y)", &[]),
            (".x:not(.a .b)", &[]),
            (":not(:is(.a .b))", &[]),
            (":is(.a .x, :not(.a .y))", &[]),
            (":has(.a .b)", &[]),
            (".p + :is(.a .b)", &["a"]),
            (".p ~ :is(.a .b)", &["a"]),
            (":is(.a .b) + .c", &["a"]),
            (":is(.p + .q)", &[]),
            (":is(.a ~ .b) .y", &["b"]),
            (":is(.a, .b) .y", &[]),
            (":is(.a, .a.b) .y", &["a"]),
            (":is(.a .b) .y", &["a", "b"]),
            (":is(.a + .b) .y", &["b"]),
            (":is(:is(.a .q), .b .q) .y", &["q"]),
            (":is(div, div.x) span", &["div"]),
            (".z :is(.a .b) .y", &["z", "a", "b"]),
            (":where(.A > .B)", &["a"]),
            (":where(DIV > .B)", &["div"]),
        ];
        for &(input, names) in cases {
            let mut expected = [0u64; 2];
            for &name in names {
                set_mask_bit(&mut expected, hash_str(name));
            }
            let selector = parse_one(input);
            assert_eq!(ancestor_mask(&selector.ops), expected, "{input}");
        }
        let empty = Arc::new(IsList::new(Vec::new().into_boxed_slice()));
        let mut walk = Walk::new(None);
        assert_eq!(
            analyze(&[SelectorOp::Is(Arc::clone(&empty))], &mut walk).ancestor,
            [0, 0]
        );
        let branch = CompiledSelector {
            ops: vec![
                SelectorOp::Class("a".into()),
                SelectorOp::Is(Arc::clone(&empty)),
            ]
            .into_boxed_slice(),
            ..parse_one(".a")
        };
        let ops = [
            SelectorOp::Combinator(Combinator::Child),
            SelectorOp::Is(Arc::new(IsList::new(Box::new([branch])))),
        ];
        let mut expected = [0u64; 2];
        set_mask_bit(&mut expected, hash_str("a"));
        assert_eq!(analyze(&ops, &mut walk).ancestor, expected);
    }

    #[test]
    fn simple_selector_fast_path_handles_trailing_pseudos() {
        for input in [
            "div:hover",
            ".btn:focus-visible",
            ".a::before",
            ".a:after",
            "li:first-child",
            "input:disabled",
            ".x:visited",
            ".x:active",
            ".x:focus",
            ".x:checked",
            ".x:last-child",
        ] {
            let general = parse_one(input);
            let fast = fast_selector_list(input).unwrap().selectors;
            assert_eq!(fast, vec![general], "{input}");
        }
        for input in [
            ":hover",
            ".a:not(.b)",
            ".a:focus-within",
            ".a:disabled:checked",
        ] {
            assert!(fast_selector_list(input).is_none(), "{input}");
        }
    }

    #[test]
    fn simple_selector_fast_path_rejects_pseudo_element_before_combinator() {
        for input in [
            ".a::after b",
            ".a::after > b",
            ".a::before > b",
            ".a::after>b",
        ] {
            assert!(fast_selector_list(input).is_none(), "{input}");
        }
        for input in [".a > .b::after", ".a::after", "div::before"] {
            assert!(fast_selector_list(input).is_some(), "{input}");
        }
    }

    #[test]
    fn pseudo_names_match_case_insensitively_and_unescaped() {
        let pairs = [
            (":HOVER", ":hover"),
            (":First-Child", ":first-child"),
            ("::BEFORE", "::before"),
            (":ho\\76 er", ":hover"),
            ("::FILE-SELECTOR-BUTTON", "::file-selector-button"),
            (
                "::VIEW-TRANSITION-IMAGE-PAIR(div)",
                "::view-transition-image-pair(div)",
            ),
        ];
        for (upper, lower) in pairs {
            assert_eq!(parse_one(upper), parse_one(lower), "{upper}");
        }
    }

    #[test]
    fn pseudo_names_over_the_buffer_stay_unknown() {
        let limits = StyleLimits::default();
        let cases = [
            ("::view-transition-image-pairx(div)", UnknownPseudoElement),
            (":view-transition-image-pairx", UnknownPseudoClass),
        ];
        for (input, expected) in cases {
            let parsed = parse_list(input, &limits, 0, TOP, &NamespaceMap::default(), None);
            assert_eq!(parsed.unwrap_err(), expected, "{input}");
        }
    }

    #[test]
    fn forgiving_lists_keep_empty_is_and_reject_nested_has() {
        let list = parse_selector_list(".a, :is(:unknown)", &StyleLimits::default()).unwrap();
        assert_eq!(list.selectors.len(), 2);
        let empty = parse_one(":is(:unknown)");
        let SelectorOp::Is(branches) = &empty.ops[0] else {
            panic!("expected :is()");
        };
        assert!(branches.is_empty());
        assert_eq!(
            parse_selector_list(":has(:has(.x))", &StyleLimits::default()).unwrap_err(),
            UnexpectedToken
        );
    }

    #[test]
    fn pseudo_elements_are_rejected_inside_functional_pseudos() {
        let inside = parse_one("div:is(::before)");
        let SelectorOp::Is(branches) = &inside.ops[1] else {
            panic!("expected :is()");
        };
        assert!(branches.is_empty());
        for bad in [
            "div:not(::before)",
            "div:has(::before)",
            ":nth-child(1 of ::before)",
        ] {
            assert!(
                parse_selector_list(bad, &StyleLimits::default()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn backslash_newline_is_not_an_ident_escape() {
        let limits = StyleLimits::default();
        assert!(parse_selector_list(".a\\\nb", &limits).is_err());
        assert!(parse_selector_list(".a\\.b", &limits).is_ok());
    }

    #[test]
    fn compounds_keep_type_first_and_pseudo_element_last() {
        let limits = StyleLimits::default();
        for bad in [".a*, .b", "[a]div", "div::before.b", "div::before::after"] {
            assert!(parse_selector_list(bad, &limits).is_err(), "{bad}");
        }
        for good in ["div.a", ".a.b", "div::before", "div::before:hover"] {
            assert!(parse_selector_list(good, &limits).is_ok(), "{good}");
        }
    }

    #[test]
    fn forgiving_lists_keep_bracketed_parens() {
        let limits = StyleLimits::default();
        let list = parse_selector_list(":is([a=)], .ok)", &limits).unwrap();
        assert_eq!(list.selectors.len(), 1);
        // The inner `(` opens a block, so `]` does not close the attribute.
        assert!(parse_selector_list(":is([a=(], .ok)", &limits).is_err());
        assert!(parse_selector_list(":is([a)", &limits).is_err());
    }

    #[test]
    fn escapes_in_parens_commas_and_attr_strings_decode() {
        let paren = parse_one(":is(.a\\(b)");
        let SelectorOp::Is(list) = &paren.ops[0] else {
            panic!("expected :is()");
        };
        assert_eq!(list[0].ops.to_vec(), vec![SelectorOp::Class("a(b".into())]);
        let close = parse_one(":is(.a\\)b)");
        let SelectorOp::Is(list) = &close.ops[0] else {
            panic!("expected :is()");
        };
        assert_eq!(list[0].ops.to_vec(), vec![SelectorOp::Class("a)b".into())]);
        let stray = parse_one(":is(a], .b)");
        let SelectorOp::Is(list) = &stray.ops[0] else {
            panic!("expected :is()");
        };
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].ops.to_vec(), vec![SelectorOp::Class("b".into())]);
        let attr = parse_one("[x=\"\\61 bc\"]");
        let SelectorOp::Attr(attr) = &attr.ops[0] else {
            panic!("expected attr");
        };
        assert_eq!(attr.value.as_deref(), Some("abc"));
        let other = parse_one("[x=\"\\62\"]");
        let SelectorOp::Attr(other) = &other.ops[0] else {
            panic!("expected attr");
        };
        assert_ne!(other.value.as_deref(), Some("abc"));
    }

    #[test]
    fn nth_of_accepts_compact_and_rejects_bad_spacing() {
        assert_eq!(
            parse_one(":nth-child(2 of.x)"),
            parse_one(":nth-child(2 of .x)")
        );
        assert_eq!(
            parse_one(":nth-child(2 /* of */)"),
            parse_one(":nth-child(2)")
        );
        for bad in [
            ":nth-child(2 n + 1)",
            ":nth-child(1 2)",
            ":nth-child(2n 1)",
            ":nth-child(o d d)",
        ] {
            assert_eq!(
                parse_selector_list(bad, &StyleLimits::default()).unwrap_err(),
                InvalidNth,
                "{bad}"
            );
        }
    }

    #[test]
    fn namespace_universal_has_zero_specificity() {
        let mut namespaces = NamespaceMap::default();
        namespaces.declare("ns url(http://www.w3.org/2000/svg)");
        let specificity = |input: &str| {
            let list =
                parse_selector_list_with_namespaces(input, &StyleLimits::default(), &namespaces);
            list.map(|list| list.selectors[0].specificity)
        };
        assert_eq!(specificity("ns|*"), Ok(Specificity::ZERO));
        assert_eq!(specificity("|*"), Ok(Specificity::ZERO));
        assert_eq!(specificity("ns|div"), Ok(Specificity::new(0, 0, 1)));
        assert_eq!(specificity("other|div"), Err(UnexpectedToken));
    }

    #[test]
    fn long_selector_lists_are_kept() {
        let limits = StyleLimits::default();
        let compounds = format!(".a{}", ".b".repeat(4_097));
        assert!(parse_selector_list(&compounds, &limits).is_ok());
        let commas = ",".repeat(1000);
        assert_eq!(parse_selector_list(&commas, &limits).unwrap_err(), Empty);
    }

    #[test]
    fn forgiving_lists_keep_every_valid_branch() {
        let limits = StyleLimits::default();
        let huge = format!(".{}", "a".repeat(20_000));
        assert!(parse_selector_list(&huge, &limits).is_ok());
        let bad = format!("{}!", ".a".repeat(14));
        let mut forgiving = String::from(":is(");
        for _ in 0..50 {
            forgiving.push_str(&bad);
            forgiving.push(',');
        }
        forgiving.push_str(".ok)");
        assert!(parse_selector_list(&forgiving, &limits).is_ok());
    }

    #[test]
    fn escaped_idents_and_attr_names_keep_their_values() {
        assert_eq!(
            parse_one(".a\\:b").ops.to_vec(),
            vec![SelectorOp::Class("a:b".into())]
        );
        assert_eq!(
            parse_one("#\\31 23").ops.to_vec(),
            vec![SelectorOp::Id("123".into())]
        );
        assert_eq!(
            parse_one("[DATA-X]").ops.to_vec(),
            vec![SelectorOp::Attr(Box::new(AttrSelector {
                name: "data-x".into(),
                op: AttrOp::Exists,
                value: None,
                case_insensitive: false,
            }))]
        );
    }

    #[test]
    fn nested_is_combinator_chains_enable_memoization() {
        assert!(parse_one(":is(:is(.a .b) .c) .d").flags.needs_memo);
        assert!(!parse_one(":is(.a .b)").flags.needs_memo);
    }

    // Legacy walks, kept until the comparison test below has passed.
    fn legacy_rightmost_op_index(ops: &[SelectorOp]) -> u32 {
        let mut best = (0u8, u32::MAX);
        for (index, op) in ops.iter().enumerate() {
            let rank = match op {
                SelectorOp::Combinator(_) => break,
                SelectorOp::Id(_) => 4,
                SelectorOp::Class(_) => 3,
                SelectorOp::Attr(_) => 2,
                SelectorOp::Tag { name, .. } if !name.is_empty() => 1,
                _ => continue,
            };
            if rank > best.0 {
                best = (rank, u32::try_from(index).unwrap_or(u32::MAX));
            }
        }
        best.1
    }

    fn legacy_ancestor_hash_mask(ops: &[SelectorOp]) -> [u64; 2] {
        let mut mask = [0u64; 2];
        let mut in_ancestors = false;
        for op in ops {
            match op {
                SelectorOp::Combinator(Combinator::Child | Combinator::Descendant) => {
                    in_ancestors = true;
                }
                SelectorOp::Combinator(_) => in_ancestors = false,
                SelectorOp::Is(list) => {
                    let bits = legacy_is_ancestor_bits(list, in_ancestors);
                    mask[0] |= bits[0];
                    mask[1] |= bits[1];
                }
                _ if !in_ancestors => {}
                SelectorOp::Id(id) => set_mask_bit(&mut mask, hash_str(id)),
                SelectorOp::Class(class) => set_mask_bit(&mut mask, hash_str(class)),
                SelectorOp::Tag { name, .. } if !name.is_empty() => {
                    set_mask_bit(&mut mask, hash_str(name));
                }
                _ => {}
            }
        }
        mask
    }

    fn legacy_is_ancestor_bits(list: &[CompiledSelector], in_ancestors: bool) -> [u64; 2] {
        let Some(first) = list.first() else {
            return [0; 2];
        };
        let mut bits = legacy_branch_ancestor_bits(first, in_ancestors);
        for branch in list.iter().skip(1) {
            let need = legacy_branch_ancestor_bits(branch, in_ancestors);
            bits[0] &= need[0];
            bits[1] &= need[1];
        }
        bits
    }

    fn legacy_branch_ancestor_bits(branch: &CompiledSelector, in_ancestors: bool) -> [u64; 2] {
        let mut bits = legacy_ancestor_hash_mask(&branch.ops);
        if in_ancestors {
            let self_bits = legacy_compound_self_mask(&branch.ops);
            bits[0] |= self_bits[0];
            bits[1] |= self_bits[1];
        }
        bits
    }

    fn legacy_compound_self_mask(ops: &[SelectorOp]) -> [u64; 2] {
        let mut mask = [0u64; 2];
        for op in ops {
            match op {
                SelectorOp::Combinator(_) => break,
                SelectorOp::Is(list) => {
                    let bits = legacy_is_ancestor_bits(list, true);
                    mask[0] |= bits[0];
                    mask[1] |= bits[1];
                }
                SelectorOp::Id(id) => set_mask_bit(&mut mask, hash_str(id)),
                SelectorOp::Class(class) => set_mask_bit(&mut mask, hash_str(class)),
                SelectorOp::Tag { name, .. } if !name.is_empty() => {
                    set_mask_bit(&mut mask, hash_str(name));
                }
                _ => {}
            }
        }
        mask
    }

    fn legacy_list_requirements_intersection(
        list: &[CompiledSelector],
    ) -> (ElementState, [u64; 2]) {
        let Some(first) = list.first() else {
            return (ElementState::EMPTY, [0; 2]);
        };
        let (mut states, mut bloom) = legacy_selector_requirements(&first.ops);
        for selector in list.iter().skip(1) {
            let (inner_states, inner_bloom) = legacy_selector_requirements(&selector.ops);
            states = ElementState(states.0 & inner_states.0);
            bloom[0] &= inner_bloom[0];
            bloom[1] &= inner_bloom[1];
        }
        (states, bloom)
    }

    fn legacy_selector_requirements(ops: &[SelectorOp]) -> (ElementState, [u64; 2]) {
        let mut states = ElementState::EMPTY;
        let mut bloom = [0u64; 2];
        for op in ops {
            match op {
                SelectorOp::Pseudo(PseudoClass::State(bits)) => states = states.union(*bits),
                SelectorOp::Id(id) => set_mask_bit(&mut bloom, doc_bloom_hash(id)),
                SelectorOp::Class(class) => set_mask_bit(&mut bloom, doc_bloom_hash(class)),
                SelectorOp::Attr(attr) => set_mask_bit(&mut bloom, doc_bloom_hash(&attr.name)),
                SelectorOp::Tag { name, .. } if !name.is_empty() => {
                    set_mask_bit(&mut bloom, doc_bloom_hash(name));
                }
                SelectorOp::Is(list) => {
                    let (inner_states, inner_bloom) = legacy_list_requirements_intersection(list);
                    states = states.union(inner_states);
                    bloom[0] |= inner_bloom[0];
                    bloom[1] |= inner_bloom[1];
                }
                SelectorOp::Has(list) => {
                    let (inner_states, inner_bloom) = legacy_list_requirements_intersection(list);
                    states = states.union(inner_states);
                    bloom[0] |= inner_bloom[0];
                    bloom[1] |= inner_bloom[1];
                }
                _ => {}
            }
        }
        (states, bloom)
    }

    fn legacy_collect_feature_flags(ops: &[SelectorOp], flags: &mut SelectorFeatureFlags) {
        let mut chains = 0u32;
        legacy_collect_feature_flags_in(ops, flags, false, &mut chains);
        if chains >= 2 {
            flags.needs_memo = true;
        }
    }

    fn legacy_collect_feature_flags_in(
        ops: &[SelectorOp],
        flags: &mut SelectorFeatureFlags,
        in_nth_of: bool,
        chains: &mut u32,
    ) {
        for op in ops {
            match op {
                SelectorOp::Combinator(
                    Combinator::Descendant
                    | Combinator::NextSibling
                    | Combinator::SubsequentSibling,
                ) => *chains = chains.saturating_add(1),
                SelectorOp::Attr(_) => flags.has_attrs = true,
                SelectorOp::Pseudo(PseudoClass::State(state)) => {
                    flags.states = flags.states.union(*state);
                }
                SelectorOp::Pseudo(PseudoClass::AnyLink) => {
                    let link = ElementState::LINK.union(ElementState::VISITED);
                    flags.states = flags.states.union(link);
                }
                SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                    flags.uses_structural = true;
                    if let Some(list) = &nth.of {
                        if in_nth_of {
                            flags.needs_memo = true;
                        }
                        for selector in list.iter() {
                            legacy_collect_feature_flags_in(&selector.ops, flags, true, chains);
                        }
                    }
                }
                SelectorOp::Pseudo(pseudo) if is_structural_pseudo(pseudo) => {
                    flags.uses_structural = true;
                }
                SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
                | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                    for selector in list.iter() {
                        legacy_collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                    }
                }
                SelectorOp::Is(list) => {
                    for selector in list.iter() {
                        flags.has_branch_masks |=
                            legacy_ancestor_hash_mask(&selector.ops) != [0, 0];
                        legacy_collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                    }
                }
                SelectorOp::Not(list) => {
                    for selector in list.iter() {
                        legacy_collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                    }
                }
                SelectorOp::Has(list) => {
                    flags.uses_has = true;
                    for selector in list.iter() {
                        legacy_collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                    }
                }
                _ => {}
            }
        }
    }

    fn check_against_legacy(selector: &CompiledSelector, input: &str) {
        assert_eq!(
            selector.rightmost_op,
            legacy_rightmost_op_index(&selector.ops),
            "rightmost {input}"
        );
        assert_eq!(
            ancestor_mask(&selector.ops),
            legacy_ancestor_hash_mask(&selector.ops),
            "ancestor {input}"
        );
        let (states, bloom) = legacy_selector_requirements(&selector.ops);
        assert_eq!(selector.required_states, states, "states {input}");
        assert_eq!(selector.doc_bloom_mask, bloom, "bloom {input}");
        let mut flags = SelectorFeatureFlags::default();
        legacy_collect_feature_flags(&selector.ops, &mut flags);
        flags.refers_to_scope = ops_refer_to_scope(&selector.ops);
        assert_eq!(selector.flags, flags, "flags {input}");
        for op in selector.ops.iter() {
            if let Some(list) = nested_selector_list(op) {
                for branch in list.iter() {
                    check_against_legacy(branch, input);
                }
            }
        }
    }

    const TEST_SELECTORS: &[&str] = &[
        "#main .box div",
        ":where(#main) .box",
        ":is(#main, .box) p",
        ":not(#main)",
        "div::before",
        "#main",
        ".box",
        "[data-x]",
        "li:first-child",
        "li:last-child",
        "li:nth-child(odd)",
        "li:nth-child(even)",
        "li:nth-child(2n+1)",
        "li:nth-child(-n+3)",
        "li:nth-child(2 of .x)",
        "li:nth-child(1 of .x)",
        "li:nth-of-type(1)",
        "li:nth-last-child(1)",
        "p:only-child",
        "div p",
        "body > div",
        "p + p",
        "p ~ span",
        "p + span",
        "p.first + span",
        "[data-x=abc i]",
        "[data-x=abc s]",
        "[data-x=abc]",
        "[data-x^=Ab]",
        "[data-x$=bC]",
        "[data-x*=b]",
        "[data-list~=b]",
        "[data-list~=z]",
        "[data-lang|=en]",
        "[data-lang|=en-US]",
        "[data-lang|=en-U]",
        ":is(.first, .nope)",
        ":where(#main)",
        ":not(.first)",
        ":has(> .first)",
        ":has(+ p)",
        ":has(~ span)",
        ":is(.first, :bogus)",
        ":root",
        ":scope > p",
        ":where(.parent > .first)",
        ":is(.parent .first, .box .second)",
        ":is(.parent .first, #missing .first)",
        ":is(.missing .first, .missing .second)",
        ":is(:is(.box)) .first",
        ":is(.parent > .first) + .second",
        "div:is(.box .first, .box .second)",
        ":not(:is(.missing .first))",
        ".box:is(.parent .first, #missing .second)",
        "#main.box[data-x] p:hover:first-child",
        "div:has(.x)",
        "#a.c[data-x]:is(.d, #e[data-y]):not(:has(.f)):nth-child(1 of .g)",
        ".a::after *",
        ".a::before > b",
        ".a::after + b",
        ".a::after b",
        ".a > .b::after",
        ".a::after",
        "::slotted(x)::before",
        "::before:hover",
        ":is(.a::after *, .b)",
        "*, ::after, ::before, ::backdrop, ::file-selector-button",
        "::details-content",
        "::grammar-error",
        "::view-transition",
        "::view-transition-group(root)",
        "::checkmark",
        "::slotted(span)",
        "::highlight(match)",
        "::PART(foo)",
        ":has(> .first)",
        ":has(+ .y)",
        ":has(.deep)",
        ".\\31 a",
        "#a\\:b",
        "[data\\:x]",
        "[data\\:x=yes]",
        "div /* c */ > .first",
        "div /* , */ > .first",
        "/* lead */ div",
        "div /* trailing",
        "[data-x /* c */ = abc i]",
        "div /* c */ .first",
        ".self",
        ".anc .child",
        "#prev + .next",
        ".a + .b .c",
        "[data-x] .y:hover",
        ":lang(en)",
        ":lang(fr)",
        ".a:not(:lang(en-US)) .b",
        ".a ~ .b",
        ".a ~ .b ~ .c",
        ":nth-last-child(3n)",
        ":nth-of-type(2n)",
        ":nth-last-of-type(2n+1)",
        ":nth-child(-n+2) .b",
        ":nth-last-child(2) ~ .a",
        ".a:has(:nth-child(2) ~ .b)",
        ":is(.a .b, .d *) .c",
        ":not(.a *)",
        ".b:not(.a .d *)",
        ".a ~ .b *",
        ".d :has(.c) .b",
        ":scope .b",
        ":scope .a .c",
        ".a *, .a .b, .a .b .c, .a > .b .c",
        ".a.b.c",
        "a b c",
        "a:b",
        "[data-v*=ab]",
        "[data-v*=aab]",
        "[data-v*=abab-xy]",
        "::after ~ .a",
        "::bogus",
        "::bogus(x)",
        ":where(.a > .b)",
        ":is(.a .x, .c .x)",
        "a.b.c",
        "div:bogus",
        ".a::after *, .b",
        "html",
        "body",
        "p",
        "span",
        "li",
        "ul",
    ];

    fn generated_nested_selectors() -> Vec<String> {
        let mut out = Vec::new();
        let bases = [
            ".a",
            "#b",
            "div",
            "[x=y]",
            ":hover",
            ":first-child",
            ".p .c",
            ".p > .c",
            ".p + .c",
            ".p ~ .c",
            ".a .b .c",
        ];
        for base in bases {
            let wrapped = [
                format!(":is({base})"),
                format!(":not({base})"),
                format!(":where({base})"),
                format!(":has({base})"),
                format!(":has(> {base})"),
                format!(":nth-child(2 of {base})"),
                format!(":nth-last-child(odd of {base})"),
                ":nth-of-type(2n+1)".to_string(),
            ];
            for inner in wrapped {
                out.push(inner.clone());
                out.push(format!("div {inner} > .x"));
                for outer in [
                    format!(":is({inner}, .z)"),
                    format!(":not({inner})"),
                    format!(":where({inner})"),
                    format!(":has(> {inner})"),
                    format!(":nth-child(1 of {inner})"),
                ] {
                    out.push(outer);
                }
            }
        }
        for (left, right) in [(".a", ".b"), ("#b", ".p .c"), (".p > .c", ".p + .c")] {
            out.push(format!(":is({left}, {right})"));
            out.push(format!(":not({left}, {right})"));
            out.push(format!(":where({left}, {right})"));
            out.push(format!(":has({left}, {right})"));
            out.push(format!(":nth-child(2 of {left}, {right})"));
        }
        out
    }

    #[test]
    fn analyze_matches_legacy_walks() {
        let mut parsed = 0usize;
        let inputs = TEST_SELECTORS
            .iter()
            .map(|s| s.to_string())
            .chain(generated_nested_selectors());
        for input in inputs {
            let Ok(list) = parse_selector_list(&input, &StyleLimits::default()) else {
                continue;
            };
            parsed += 1;
            for selector in &list.selectors {
                check_against_legacy(selector, &input);
            }
        }
        assert!(parsed > 400, "parsed only {parsed}");
    }

    #[test]
    fn namespace_map_keeps_many_prefixes() {
        let mut namespaces = NamespaceMap::default();
        for i in 0..20_000 {
            namespaces.declare(&format!("p{i} x"));
        }
        assert_eq!(namespaces.prefixes.len(), 20_000);
        assert!(namespaces.resolve_prefix("p0").is_some());
        assert!(namespaces.resolve_prefix("p19999").is_some());
    }

    #[test]
    fn namespace_map_updates_existing_prefix() {
        let mut namespaces = NamespaceMap::default();
        for i in 0..300 {
            namespaces.declare(&format!("p{i} x"));
        }
        namespaces.declare("p0 http://www.w3.org/2000/svg");
        assert_eq!(namespaces.prefixes.len(), 300);
        assert_eq!(namespaces.resolve_prefix("p0"), Some(NamespaceId::Svg));
    }

    #[test]
    fn nbsp_is_an_ident_byte_not_whitespace() {
        let limits = StyleLimits::default();
        let list = parse_selector_list(".a\u{a0}", &limits).unwrap();
        assert_eq!(
            list.selectors[0].ops.to_vec(),
            vec![SelectorOp::Class("a\u{a0}".into())]
        );
        let spaced = parse_selector_list(" \t.a\n", &limits).unwrap();
        assert_eq!(
            spaced.selectors[0].ops.to_vec(),
            vec![SelectorOp::Class("a".into())]
        );
        let lang = parse_selector_list(":lang(\u{a0}en)", &limits).unwrap();
        assert_eq!(
            lang.selectors[0].ops.to_vec(),
            vec![SelectorOp::Pseudo(PseudoClass::Lang(Box::new(
                LangTag::new("\u{a0}en".to_string())
            )))]
        );
    }

    #[test]
    fn comments_are_allowed_between_pseudo_tokens() {
        let limits = StyleLimits::default();
        for ok in [":/**/last-child", "::/**/before", ":/**/:before"] {
            assert!(parse_selector_list(ok, &limits).is_ok(), "{ok}");
        }
        for bad in ["./**/a", ": /**/last-child"] {
            assert!(parse_selector_list(bad, &limits).is_err(), "{bad}");
        }
    }

    #[test]
    fn selector_idents_require_a_valid_start() {
        let limits = StyleLimits::default();
        for bad in [".0", ".-1", "#-1", "-1", "-"] {
            assert!(parse_selector_list(bad, &limits).is_err(), "{bad}");
            assert!(fast_selector_list(bad).is_none(), "{bad}");
        }
        for good in [".a", "#a", ".-a", "-a", "--a", ".--a"] {
            assert!(parse_selector_list(good, &limits).is_ok(), "{good}");
        }
        assert!(fast_selector_list(".-a").is_some() && fast_selector_list("-a").is_some());
    }

    #[test]
    fn attr_string_accepts_hex_escape_newline_terminator() {
        let limits = StyleLimits::default();
        for ok in [
            "[data-x=\"\\41\n\"]",
            "[data-x=\"\\41\r\n\"]",
            "[data-x=\"\\41\"]",
        ] {
            assert!(parse_selector_list(ok, &limits).is_ok(), "{ok:?}");
        }
        assert!(parse_selector_list("[data-x=\"\n\"]", &limits).is_err());
    }
}
