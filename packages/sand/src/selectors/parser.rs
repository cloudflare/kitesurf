// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{*, SelectorFeatureFlags as Flags};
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
    /// Pseudo-classes Chrome accepts after the pseudo-element seen so far.
    after: Option<AfterPseudo>,
    /// A `::slotted()` pseudo-element came before the outer one, which stays in the ops as `Is`.
    slotted: bool,
}

impl ParsedSelector {
    fn new() -> Self {
        Self {
            ops: Vec::new(),
            specificity: Specificity::ZERO,
            pseudo_element: None,
            pseudo_chain: false,
            after: None,
            slotted: false,
        }
    }
}

/// Which pseudo-classes Chrome accepts after a pseudo-element, by its name.
#[derive(Clone, Copy, PartialEq)]
enum AfterPseudo {
    /// Only `:is()` and `:where()`, whose arguments this context then empties.
    None,
    /// Plus the user action pseudo-classes.
    UserAction,
    /// Plus the scrollbar pseudo-classes.
    Scrollbar,
    /// Plus every pseudo-class that is not tree structural, logical or scrollbar.
    Part,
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
    /// Set while parsing the `:is()` or `:where()` argument after a pseudo-element.
    after_pseudo: Option<AfterPseudo>,
}

#[derive(Clone, Copy)]
struct ListFlags {
    forgiving: bool,
    strict_nested: bool,
    relative: bool,
    in_has: bool,
    allow_pseudo_element: bool,
    nesting_leading: bool,
    after_pseudo: Option<AfterPseudo>,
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
            after_pseudo: None,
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
            after_pseudo: None,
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
            after_pseudo: None,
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
        after: _,
        slotted,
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
        walk.flags.set(SelectorFeatureFlags::NEEDS_MEMO);
    }
    walk.flags
        .set_if(Flags::REFERS_TO_SCOPE, ops_refer_to_scope(&ops));
    let ops = ops.into_boxed_slice();
    CompiledSelector {
        rightmost_op: summary.rightmost_index,
        ops,
        specificity,
        pseudo_element,
        required_states: summary.states,
        doc_bloom_mask: summary.bloom,
        flags: walk.flags,
        slotted,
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
            after_pseudo: flags.after_pseudo,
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
        let end = find_outside_groups(bytes, start, b')').unwrap_or(self.src.len());
        self.pos = (end + 1).min(self.src.len());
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
                if let Some(next) = self.peek_char() {
                    if matches!(next, '\n' | '\r' | '\u{c}') {
                        return Err(UnexpectedToken);
                    }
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
            let Some(ch) = self.peek_char() else {
                let raw = self.src.get(start..self.pos).ok_or(UnexpectedEnd)?;
                return Ok(crate::syntax::unescape_css(raw).into_owned());
            };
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
            let Some(byte) = self.peek() else {
                return Ok(attr);
            };
            attr.op = match byte {
                b'=' => {
                    self.pos += 1;
                    AttrOp::Exact
                }
                prefix => {
                    let found = ATTR_OPS
                        .iter()
                        .find(|(p, _)| *p == prefix && self.peek_at(1) == Some(b'='));
                    self.pos += 2;
                    found.map(|(_, op)| *op).ok_or(UnexpectedToken)?
                }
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
        if self.bump().is_some_and(|byte| byte != b']') {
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
            if self.after_pseudo.is_some() && byte != b':' {
                break;
            }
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
        if let Some(group) = self.after_pseudo.or(out.after) {
            let logical = crate::ascii::eq_ci(name, "is") || crate::ascii::eq_ci(name, "where");
            if !logical && !after_pseudo_allows(group, name) {
                return Err(UnexpectedToken);
            }
            if logical {
                let saved = self.after_pseudo.replace(group);
                let result = self.parse_pseudo_class(name);
                self.after_pseudo = saved;
                let (op, spec) = result?;
                return self.push_op(out, op, spec);
            }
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
            note_pseudo_element(out, PseudoElement::Part, name)?;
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
            out.slotted = true;
            note_pseudo_element(out, PseudoElement::Slotted, name)?;
            let list = Arc::new(IsList::new(list.into_boxed_slice()));
            self.push_op(out, SelectorOp::Is(list), spec)?;
            return Ok(());
        }
        if crate::ascii::eq_ci(name, "cue") {
            if self.peek() == Some(b'(') && self.take_paren()?.trim_ascii().is_empty() {
                return Err(UnexpectedToken);
            }
            note_pseudo_element(out, PseudoElement::Cue, name)?;
            return Ok(());
        }
        let Some((element, functional)) = find_pseudo_element(name) else {
            if is_webkit_pseudo_element(name)
                && self.peek() != Some(b'(')
                && !is_known_pseudo_class_name(name)
            {
                note_pseudo_element(out, PseudoElement::Never, name)?;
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
        note_pseudo_element(out, element, name)?;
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
        match self.peek() {
            Some(b')') => self.pos += 1,
            None => {}
            _ => return Err(UnexpectedToken),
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
            after_pseudo: self.after_pseudo,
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

fn note_pseudo_element(out: &mut ParsedSelector, element: PseudoElement, name: &str) -> R<()> {
    if let Some(previous) = out.pseudo_element {
        if !pseudo_element_allowed_after(previous, element) {
            return Err(UnexpectedToken);
        }
        // `::part()` and `::slotted()` keep their own op; a following supported pseudo-element is
        // the pseudo-element Sand styles, so it is not a chain that matches nothing.
        let keeps_own = matches!(previous, PseudoElement::Part | PseudoElement::Slotted);
        if !keeps_own
            || !matches!(
                element,
                PseudoElement::Before | PseudoElement::After | PseudoElement::Marker
            )
        {
            out.pseudo_chain = true;
        }
    }
    out.pseudo_element = Some(element);
    out.after = Some(after_pseudo_group(name));
    out.specificity = out.specificity.add(Specificity::new(0, 0, 1));
    Ok(())
}

/// The pseudo-class set a pseudo-element allows after it, as Chrome parses it.
fn after_pseudo_group(name: &str) -> AfterPseudo {
    if crate::ascii::eq_ci(name, "part") || crate::ascii::eq_ci(name, "details-content") {
        return AfterPseudo::Part;
    }
    if crate::ascii::eq_ci(name, "cue") || crate::ascii::eq_ci(name, "file-selector-button") {
        return AfterPseudo::UserAction;
    }
    let Some(head) = name.get(..8) else {
        return AfterPseudo::None;
    };
    if !crate::ascii::eq_ci(head, "-webkit-") {
        return AfterPseudo::None;
    }
    let scrollbar = name
        .get(8..18)
        .is_some_and(|tail| crate::ascii::eq_ci(tail, "scrollbar-"));
    if crate::ascii::eq_ci(name, "-webkit-scrollbar") || scrollbar {
        AfterPseudo::Scrollbar
    } else {
        AfterPseudo::UserAction
    }
}

fn name_in(names: &[&str], name: &str) -> bool {
    names.iter().any(|known| crate::ascii::eq_ci(name, known))
}

const USER_ACTION_PSEUDOS: &[&str] = &["hover", "active", "focus", "focus-within", "focus-visible"];

const SCROLLBAR_PSEUDOS: &[&str] = &[
    "current",
    "decrement",
    "double-button",
    "end",
    "horizontal",
    "increment",
    "no-button",
    "single-button",
    "start",
    "vertical",
];

const SCROLLBAR_EXTRA_PSEUDOS: &[&str] = &[
    "hover",
    "active",
    "disabled",
    "enabled",
    "corner-present",
    "window-inactive",
];

const PART_DENIED_PSEUDOS: &[&str] = &[
    "root",
    "empty",
    "first-child",
    "last-child",
    "only-child",
    "first-of-type",
    "last-of-type",
    "only-of-type",
    "scope",
    "not",
    "has",
    "host",
    "host-context",
];

fn after_pseudo_allows(group: AfterPseudo, name: &str) -> bool {
    match group {
        AfterPseudo::None => false,
        AfterPseudo::UserAction => name_in(USER_ACTION_PSEUDOS, name),
        AfterPseudo::Scrollbar => {
            name_in(SCROLLBAR_PSEUDOS, name) || name_in(SCROLLBAR_EXTRA_PSEUDOS, name)
        }
        AfterPseudo::Part => {
            if name_in(PART_DENIED_PSEUDOS, name) || name_in(SCROLLBAR_PSEUDOS, name) {
                return false;
            }
            !name
                .get(..4)
                .is_some_and(|head| crate::ascii::eq_ci(head, "nth-"))
        }
    }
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

    pub(crate) fn has_default(&self) -> bool {
        self.default.is_some()
    }

    pub(crate) fn prefix_is_default(&self, prefix: &str) -> bool {
        self.default.is_some() && self.resolve_prefix(prefix) == self.default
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
        self.flags.set(self.nesting_flags);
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
            flags.set(walk.flags);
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
                walk.flags.set(SelectorFeatureFlags::HAS_ATTRS);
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
            }
            SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                walk.flags.set(SelectorFeatureFlags::USES_STRUCTURAL);
                if let Some(list) = &nth.of {
                    if walk.in_nth_of {
                        walk.flags.set(SelectorFeatureFlags::NEEDS_MEMO);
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
                walk.flags.set(SelectorFeatureFlags::USES_STRUCTURAL);
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
            | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                for selector in list.iter() {
                    analyze(&selector.ops, walk);
                }
            }
            SelectorOp::Is(list) => {
                walk.flags
                    .set_if(Flags::HAS_BRANCH_MASKS, !list.branch_masks.is_empty());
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
                walk.flags.set(SelectorFeatureFlags::USES_HAS);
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
mod tests;
