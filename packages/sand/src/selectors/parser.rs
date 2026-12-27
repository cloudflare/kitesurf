// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::limits::StyleLimits;
use crate::properties::{packed_find_ci, packed_names, packed_values};
use SelectorParseError::*;
use smallvec::SmallVec;
use std::borrow::Cow;

type R<T> = Result<T, SelectorParseError>;

struct ParsedCompound {
    ops: SmallVec<[SelectorOp; 4]>,
    specificity: Specificity,
    pseudo_element: Option<PseudoElement>,
}

impl ParsedCompound {
    fn new() -> Self {
        Self {
            ops: SmallVec::new(),
            specificity: Specificity::ZERO,
            pseudo_element: None,
        }
    }
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    limits: &'a StyleLimits,
    namespaces: &'a NamespaceMap,
    depth: u16,
    ops: usize,
    in_has: bool,
    allow_pseudo_element: bool,
}

#[derive(Clone, Copy)]
struct ListFlags {
    forgiving: bool,
    relative: bool,
    in_has: bool,
    allow_pseudo_element: bool,
}

impl ListFlags {
    fn top() -> Self {
        Self {
            forgiving: false,
            relative: false,
            in_has: false,
            allow_pseudo_element: true,
        }
    }

    fn nested(forgiving: bool, in_has: bool) -> Self {
        Self {
            forgiving,
            relative: false,
            in_has,
            allow_pseudo_element: false,
        }
    }

    fn relative() -> Self {
        Self {
            forgiving: false,
            relative: true,
            in_has: true,
            allow_pseudo_element: false,
        }
    }
}

pub fn parse_selector_list(input: &str, limits: &StyleLimits) -> R<SelectorList> {
    parse_selector_list_with_namespaces(input, limits, &NamespaceMap::default())
}

pub(crate) fn parse_selector_list_with_namespaces(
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
    if try_parse_simple_selector_into(input, limits.max_selector_ops, namespaces.default, out) {
        return Ok(());
    }
    let mut ops = 0;
    let result = parse_list_into(
        input,
        limits,
        0,
        &mut ops,
        ListFlags::top(),
        namespaces,
        out,
    );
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
    let valid_start = first.is_ascii_alphabetic() || matches!(first, b'_' | b'-');
    if !valid_start || (first == b'-' && bytes.get(*pos + 1) == Some(&b'-')) {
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
    out: &mut ParsedCompound,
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
        let name: Box<str> = scan_simple_ident(compound, &mut local)?.into();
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
fn parse_simple_pseudo(compound: &str, local: &mut usize, out: &mut ParsedCompound) -> Option<()> {
    let bytes = compound.as_bytes();
    *local += 1;
    let double = bytes.get(*local) == Some(&b':');
    *local += usize::from(double);
    let raw = scan_simple_ident(compound, local)?;
    let mut buffer = [0u8; PSEUDO_NAME_MAX];
    let name = lower_pseudo_name(raw, &mut buffer);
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
    if !matches!(
        name,
        "hover"
            | "focus"
            | "active"
            | "visited"
            | "first-child"
            | "last-child"
            | "disabled"
            | "checked"
            | "focus-visible"
    ) {
        return None;
    }
    out.ops.push(simple_pseudo(name)?);
    out.specificity = out.specificity.add(Specificity::new(0, 1, 0));
    Some(())
}

#[inline(never)]
fn try_parse_simple_selector_into(
    input: &str,
    max_ops: usize,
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
    let mut total_ops = 0usize;
    for (index, part) in input.split(',').enumerate() {
        let Some(selector) = try_parse_simple_complex(part.trim_ascii(), default_ns) else {
            out.clear();
            return false;
        };
        total_ops = total_ops.saturating_add(selector.ops.len());
        if total_ops > max_ops {
            out.clear();
            return false;
        }
        // Reserve only after the first part parses, so a rejected list allocates nothing.
        if index == 0 {
            out.reserve_exact(commas + 1);
        }
        out.push(selector);
    }
    true
}

#[inline(never)]
fn build_ops(
    compounds: &mut [ParsedCompound],
    combs: &[Combinator],
    leading: Option<Combinator>,
) -> (Vec<SelectorOp>, Specificity, Option<PseudoElement>) {
    let extra = usize::from(leading.is_some()) * 2;
    let total = combs.len() + compounds.iter().map(|c| c.ops.len()).sum::<usize>() + extra;
    let mut ops = Vec::with_capacity(total);
    let mut specificity = Specificity::ZERO;
    let pseudo_element = compounds.last().and_then(|c| c.pseudo_element);
    for (index, compound) in compounds.iter_mut().enumerate().rev() {
        ops.extend(std::mem::take(&mut compound.ops));
        specificity = specificity.add(compound.specificity);
        if let Some(comb) = index.checked_sub(1).and_then(|at| combs.get(at).copied()) {
            ops.push(SelectorOp::Combinator(comb));
        }
    }
    if let Some(comb) = leading {
        ops.push(SelectorOp::Combinator(comb));
        ops.push(SelectorOp::Anchor);
    }
    (ops, specificity, pseudo_element)
}

#[inline(never)]
fn finish_selector(
    compounds: &mut [ParsedCompound],
    combs: &[Combinator],
    leading: Option<Combinator>,
) -> CompiledSelector {
    let (ops, specificity, pseudo_element) = build_ops(compounds, combs, leading);
    let mut flags = SelectorFeatureFlags::default();
    collect_feature_flags(&ops, &mut flags);
    let (required_states, doc_bloom_mask) = selector_requirements(&ops);
    let ops = ops.into_boxed_slice();
    CompiledSelector {
        rightmost_op: rightmost_op_index(&ops),
        ancestor_hash_mask: ancestor_hash_mask(&ops),
        ops,
        specificity,
        pseudo_element,
        required_states,
        doc_bloom_mask,
        flags,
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
    let mut compounds: SmallVec<[ParsedCompound; 4]> = SmallVec::new();
    let mut combs: SmallVec<[Combinator; 8]> = SmallVec::new();
    let mut pos = skip_ascii_ws(bytes, 0);
    while pos < bytes.len() {
        if compounds.len() == SIMPLE_MAX_COMPOUNDS {
            return None;
        }
        compounds.push(ParsedCompound::new());
        let compound = compounds.last_mut()?;
        parse_simple_compound(input, &mut pos, compound, default_ns)?;
        let has_pseudo_element = compound.pseudo_element.is_some();
        let ws_start = pos;
        pos = skip_ascii_ws(bytes, pos);
        if pos == bytes.len() {
            break;
        }
        if has_pseudo_element {
            return None;
        }
        if bytes.get(pos) == Some(&b'>') {
            combs.push(Combinator::Child);
            pos = skip_ascii_ws(bytes, pos + 1);
            if pos == bytes.len() {
                return None;
            }
        } else if pos > ws_start {
            combs.push(Combinator::Descendant);
        } else {
            return None;
        }
    }
    if compounds.is_empty() {
        return None;
    }
    Some(finish_selector(
        compounds.as_mut_slice(),
        combs.as_slice(),
        None,
    ))
}

#[cold]
#[inline(never)]
fn parse_list(
    src: &str,
    limits: &StyleLimits,
    depth: u16,
    ops: &mut usize,
    flags: ListFlags,
    namespaces: &NamespaceMap,
) -> R<Vec<CompiledSelector>> {
    let mut out = Vec::new();
    parse_list_into(src, limits, depth, ops, flags, namespaces, &mut out)?;
    Ok(out)
}

#[cold]
#[inline(never)]
fn parse_list_into(
    src: &str,
    limits: &StyleLimits,
    depth: u16,
    ops: &mut usize,
    flags: ListFlags,
    namespaces: &NamespaceMap,
    out: &mut Vec<CompiledSelector>,
) -> R<()> {
    let commas = src.as_bytes().iter().filter(|byte| **byte == b',').count();
    let cap = commas
        .saturating_add(1)
        .min(limits.max_selector_ops)
        .min(64);
    out.reserve(cap);
    for part in CommaSplitter::new(src) {
        let trimmed = part.trim();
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
            ops: *ops,
            in_has: flags.in_has,
            allow_pseudo_element: flags.allow_pseudo_element,
        };
        match parser.parse_complex(flags.relative) {
            Ok(sel) => {
                *ops = parser.ops;
                out.push(sel);
            }
            Err(e @ (TooDeep | TooManyOps)) => return Err(e),
            Err(_) if flags.forgiving => {}
            Err(e) => return Err(e),
        }
    }
    if out.is_empty() && !flags.forgiving {
        return Err(Empty);
    }
    Ok(())
}

struct CommaSplitter<'a> {
    src: &'a str,
    start: usize,
    index: usize,
    paren: usize,
    bracket: usize,
    quote: Option<u8>,
    done: bool,
}

impl<'a> CommaSplitter<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            start: 0,
            index: 0,
            paren: 0,
            bracket: 0,
            quote: None,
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
        while let Some(&byte) = bytes.get(self.index) {
            match self.quote {
                Some(_) if byte == b'\\' => self.index += 1,
                Some(q) if byte == q => self.quote = None,
                Some(_) => {}
                None => match byte {
                    b'\\' => self.index += 1,
                    b'"' | b'\'' => self.quote = Some(byte),
                    b'(' => self.paren += 1,
                    b'[' => self.bracket += 1,
                    b')' => self.paren = self.paren.saturating_sub(1),
                    b']' => self.bracket = self.bracket.saturating_sub(1),
                    b',' if self.paren == 0 && self.bracket == 0 => {
                        let part = src.get(self.start..self.index).unwrap_or("");
                        self.start = self.index + 1;
                        self.index += 1;
                        return Some(part);
                    }
                    b'/' if bytes.get(self.index + 1) == Some(&b'*') => {
                        let rest = src.get(self.index + 2..).unwrap_or("");
                        self.index += 2 + rest.find("*/").map_or(rest.len(), |at| at + 2);
                        continue;
                    }
                    _ => {}
                },
            }
            self.index += 1;
        }
        self.done = true;
        Some(src.get(self.start..).unwrap_or(""))
    }
}

impl<'a> Parser<'a> {
    fn push_op(&mut self, out: &mut ParsedCompound, op: SelectorOp, spec: Specificity) -> R<()> {
        if self.ops >= self.limits.max_selector_ops {
            return Err(TooManyOps);
        }
        out.ops.push(op);
        out.specificity = out.specificity.add(spec);
        self.ops = self.ops.saturating_add(1);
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
        loop {
            while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
                self.pos += 1;
            }
            if self.peek() != Some(b'/') || self.peek_at(1) != Some(b'*') {
                break;
            }
            self.skip_comment();
        }
        self.pos != start
    }

    fn skip_comment(&mut self) {
        self.pos += 2;
        let rest = self.src.get(self.pos..).unwrap_or("");
        self.pos += rest.find("*/").map_or(rest.len(), |at| at + 2);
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
        let (start, mut depth, mut quote) = (self.pos, 1u32, None::<u8>);
        while let Some(byte) = self.peek() {
            match quote {
                Some(_) if byte == b'\\' => {
                    self.pos += 1;
                    self.skip_escaped_char();
                }
                Some(q) if byte == q => {
                    quote = None;
                    self.pos += 1;
                }
                Some(_) => self.pos += 1,
                None => match byte {
                    b'"' | b'\'' => {
                        quote = Some(byte);
                        self.pos += 1;
                    }
                    b'\\' => {
                        self.pos += 1;
                        self.skip_escaped_char();
                    }
                    b'/' if self.peek_at(1) == Some(b'*') => self.skip_comment(),
                    b'(' => {
                        depth += 1;
                        self.pos += 1;
                    }
                    b')' => {
                        depth -= 1;
                        self.pos += 1;
                        if depth == 0 {
                            return self.src.get(start..self.pos - 1).ok_or(UnexpectedEnd);
                        }
                    }
                    _ => self.pos += 1,
                },
            }
        }
        Err(UnexpectedEnd)
    }

    fn parse_ident_cow(&mut self) -> R<Cow<'a, str>> {
        let Some(first) = self.peek_char() else {
            return Err(UnexpectedEnd);
        };
        if !is_ident_start(first) {
            return Err(UnexpectedToken);
        }
        let start = self.pos;
        let escaped = self.scan_ident();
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

    fn parse_ident_lower(&mut self) -> R<String> {
        let ident = self.parse_ident_cow()?;
        if !ident.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return Ok(ident.into_owned());
        }
        match ident {
            Cow::Owned(mut owned) => {
                owned.make_ascii_lowercase();
                Ok(owned)
            }
            Cow::Borrowed(text) => Ok(text.to_ascii_lowercase()),
        }
    }

    fn scan_ident(&mut self) -> bool {
        let mut escaped = false;
        while let Some(ch) = self.peek_char() {
            if ch == '\\' {
                self.pos += 1;
                self.scan_escape();
                escaped = true;
            } else if is_ident_continue(ch) {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        escaped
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
                self.skip_escaped_char();
                continue;
            }
            if matches!(ch, '\n' | '\r' | '\u{c}') {
                return Err(UnexpectedToken);
            }
            self.pos += ch.len_utf8();
        }
    }

    #[cold]
    #[inline(never)]
    fn parse_attr(&mut self) -> R<AttrSelector> {
        self.pos += 1;
        self.skip_ws();
        let name = self.parse_ident_lower()?;
        self.skip_ws();
        let mut attr = AttrSelector {
            name: name.into_boxed_str(),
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
    fn parse_type(&mut self, out: &mut ParsedCompound) -> R<()> {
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
                        name: Box::from(""),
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
                            name: prefix.into_owned().into_boxed_str(),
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
                        name: Box::from(""),
                        ns,
                    },
                    Specificity::ZERO,
                )?;
            }
            return Ok(());
        }
        let name = self.parse_ident()?;
        self.push_op(
            out,
            SelectorOp::Tag {
                name: name.into_boxed_str(),
                ns,
            },
            Specificity::new(0, 0, 1),
        )?;
        Ok(())
    }

    fn parse_compound(&mut self, out: &mut ParsedCompound) -> R<()> {
        while let Some(byte) = self.peek() {
            if self.ops >= self.limits.max_selector_ops {
                return Err(TooManyOps);
            }
            match byte {
                b'#' | b'.' => {
                    self.pos += 1;
                    let name = self.parse_ident()?;
                    let (op, spec) = match byte {
                        b'#' => (SelectorOp::Id(name.into()), Specificity::new(1, 0, 0)),
                        _ => (SelectorOp::Class(name.into()), Specificity::new(0, 1, 0)),
                    };
                    self.push_op(out, op, spec)?;
                }
                b'[' => {
                    let attr = self.parse_attr()?;
                    self.push_op(
                        out,
                        SelectorOp::Attr(Box::new(attr)),
                        Specificity::new(0, 1, 0),
                    )?;
                }
                b':' => self.parse_pseudo(out)?,
                b'*' | b'|' => self.parse_type(out)?,
                _ if is_ident_start_byte(byte) => self.parse_type(out)?,
                _ => break,
            }
        }
        Ok(())
    }

    fn parse_pseudo(&mut self, out: &mut ParsedCompound) -> R<()> {
        self.pos += 1;
        let double = self.peek() == Some(b':');
        self.pos += usize::from(double);
        let ident = self.parse_ident_cow()?;
        let mut buffer = [0u8; PSEUDO_NAME_MAX];
        let name = lower_pseudo_name(&ident, &mut buffer);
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
    fn parse_pseudo_element(&mut self, name: &str, out: &mut ParsedCompound) -> R<()> {
        if crate::ascii::eq_ci(name, "part") {
            let part = self.take_paren()?.trim().to_owned();
            if part.is_empty() {
                return Err(UnexpectedToken);
            }
            self.push_op(
                out,
                SelectorOp::Part(part.into()),
                Specificity::new(0, 0, 1),
            )?;
            out.pseudo_element = Some(PseudoElement::Part);
            return Ok(());
        }
        let Some((element, functional)) = find_pseudo_element(name) else {
            return Err(UnknownPseudoElement);
        };
        if functional {
            if self.take_paren()?.trim().is_empty() {
                return Err(UnexpectedToken);
            }
        } else if self.peek() == Some(b'(') {
            return Err(UnknownPseudoElement);
        }
        out.pseudo_element = Some(element);
        out.specificity = out.specificity.add(Specificity::new(0, 0, 1));
        Ok(())
    }

    #[cold]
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
            FunctionalPseudo::Is | FunctionalPseudo::Where => {
                let list = self.parse_nested(true)?;
                let spec = if matches!(kind, FunctionalPseudo::Where) {
                    Specificity::ZERO
                } else {
                    max_specificity(&list)
                };
                Ok((SelectorOp::Is(list.into_boxed_slice()), spec))
            }
            FunctionalPseudo::Not => {
                let list = self.parse_nested(false)?;
                {
                    let spec = max_specificity(&list);
                    Ok((SelectorOp::Not(list.into_boxed_slice()), spec))
                }
            }
            FunctionalPseudo::Has => {
                if self.in_has {
                    return Err(UnexpectedToken);
                }
                let list = self.parse_relative()?;
                {
                    let spec = max_specificity(&list);
                    Ok((SelectorOp::Has(list.into_boxed_slice()), spec))
                }
            }
            FunctionalPseudo::Nth(kind, allow_of) => self.parse_nth(kind, allow_of),
            FunctionalPseudo::Lang => {
                let raw = self.take_paren()?;
                let lang = raw
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_ascii_lowercase();
                if lang.is_empty() {
                    return Err(UnexpectedToken);
                }
                Ok((
                    SelectorOp::Pseudo(PseudoClass::Lang(Box::new(LangTag::new(lang)))),
                    one,
                ))
            }
            FunctionalPseudo::Host if self.peek() != Some(b'(') => {
                Ok((SelectorOp::Pseudo(PseudoClass::Host(None)), one))
            }
            FunctionalPseudo::Host | FunctionalPseudo::HostContext => {
                let list = self.parse_nested(false)?;
                let spec = one.add(max_specificity(&list));
                let host = matches!(kind, FunctionalPseudo::Host);
                let list = Box::new(SelectorSlice::from_vec(list));
                let pseudo = if host {
                    PseudoClass::Host(Some(list))
                } else {
                    PseudoClass::HostContext(list)
                };
                Ok((SelectorOp::Pseudo(pseudo), spec))
            }
        }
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
                let flags = ListFlags::nested(false, self.in_has);
                let list = parse_list(
                    rest.trim(),
                    limits,
                    depth,
                    &mut self.ops,
                    flags,
                    self.namespaces,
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
        let flags = ListFlags::nested(forgiving, self.in_has);
        let list = parse_list(
            content,
            limits,
            depth,
            &mut self.ops,
            flags,
            self.namespaces,
        )?;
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
            &mut self.ops,
            ListFlags::relative(),
            self.namespaces,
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
        let leading = if relative {
            if self.ops.saturating_add(2) > self.limits.max_selector_ops {
                return Err(TooManyOps);
            }
            self.ops = self.ops.saturating_add(2);
            Some(self.relative_comb())
        } else {
            None
        };
        self.skip_ws();
        let mut compounds: SmallVec<[ParsedCompound; 4]> = SmallVec::new();
        let mut combinators: SmallVec<[Combinator; 8]> = SmallVec::new();
        loop {
            compounds.push(ParsedCompound::new());
            let compound = compounds.last_mut().ok_or(UnexpectedToken)?;
            self.parse_compound(compound)?;
            if compound.ops.is_empty() && compound.pseudo_element.is_none() {
                return Err(UnexpectedToken);
            }
            let has_pseudo_element = compound.pseudo_element.is_some();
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
            if self.ops >= self.limits.max_selector_ops {
                return Err(TooManyOps);
            }
            self.ops = self.ops.saturating_add(1);
            self.pos += usize::from(explicit.is_some());
            combinators.push(comb);
            self.skip_ws();
        }
        if self.pos < self.src.len() {
            return Err(UnexpectedToken);
        }
        Ok(finish_selector(
            compounds.as_mut_slice(),
            combinators.as_slice(),
            leading,
        ))
    }
}

// The longest pseudo name in the tables below is "view-transition-image-pair".
const PSEUDO_NAME_MAX: usize = 26;

fn lower_pseudo_name<'b>(ident: &str, buffer: &'b mut [u8; PSEUDO_NAME_MAX]) -> &'b str {
    let bytes = ident.as_bytes();
    let Some(slot) = buffer.get_mut(..bytes.len()) else {
        return "";
    };
    for (out, &byte) in slot.iter_mut().zip(bytes) {
        *out = byte.to_ascii_lowercase();
    }
    std::str::from_utf8(slot).unwrap_or("")
}

const ATTR_OPS: &[(u8, AttrOp)] = &[
    (b'~', AttrOp::Includes),
    (b'|', AttrOp::DashMatch),
    (b'^', AttrOp::Prefix),
    (b'$', AttrOp::Suffix),
    (b'*', AttrOp::Substring),
];

#[rustfmt::skip]
const COMBINATORS: &[(u8, Combinator)] = &[
    (b'>', Combinator::Child), (b'+', Combinator::NextSibling), (b'~', Combinator::SubsequentSibling),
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
    "view-transition-new",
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
];

const PSEUDO_ELEMENT_FUNCTIONAL: [bool; PSEUDO_ELEMENT_LENS.len()] = [
    false, false, false, false, false, false, false, false, false, false, false, false, false,
    false, false, false, false, false, true, true, true, true, true, true,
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

packed_names!(
    STATE_NAME_NAMES, STATE_NAME_OFFSETS, STATE_NAME_LENS;
    "hover", "active", "focus", "focus-within", "focus-visible", "checked",
    "indeterminate", "disabled", "enabled", "required", "optional", "read-only",
    "read-write", "valid", "invalid", "user-valid", "user-invalid", "in-range",
    "out-of-range", "link", "visited", "target", "default", "defined",
    "fullscreen", "modal", "popover-open", "open", "placeholder-shown", "autofill",
);

packed_names!(
    STRUCTURAL_NAMES, STRUCTURAL_OFFSETS, STRUCTURAL_LENS;
    "root", "empty", "first-child", "last-child", "only-child", "first-of-type",
    "last-of-type", "only-of-type", "scope", "any-link",
);

const STRUCTURAL_KINDS: [u8; STRUCTURAL_LENS.len()] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];

fn structural_pseudo(index: usize) -> Option<PseudoClass> {
    Some(match *STRUCTURAL_KINDS.get(index)? {
        0 => PseudoClass::Root,
        1 => PseudoClass::Empty,
        2 => PseudoClass::FirstChild,
        3 => PseudoClass::LastChild,
        4 => PseudoClass::OnlyChild,
        5 => PseudoClass::FirstOfType,
        6 => PseudoClass::LastOfType,
        7 => PseudoClass::OnlyOfType,
        8 => PseudoClass::Scope,
        9 => PseudoClass::AnyLink,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum FunctionalPseudo {
    Is,
    Where,
    Not,
    Has,
    Lang,
    Host,
    HostContext,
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
    "host" => FunctionalPseudo::Host,
    "host-context" => FunctionalPseudo::HostContext,
    "nth-child" => FunctionalPseudo::Nth(NthKind::Child, true),
    "nth-last-child" => FunctionalPseudo::Nth(NthKind::LastChild, true),
    "nth-of-type" => FunctionalPseudo::Nth(NthKind::OfType, false),
    "nth-last-of-type" => FunctionalPseudo::Nth(NthKind::LastOfType, false),
);

fn simple_pseudo(name: &str) -> Option<SelectorOp> {
    if let Some(index) = packed_find_ci(
        STATE_NAME_NAMES,
        &STATE_NAME_OFFSETS,
        &STATE_NAME_LENS,
        name,
    ) {
        return Some(SelectorOp::Pseudo(PseudoClass::State(ElementState(
            1 << index,
        ))));
    }
    let index = packed_find_ci(
        STRUCTURAL_NAMES,
        &STRUCTURAL_OFFSETS,
        &STRUCTURAL_LENS,
        name,
    )?;
    Some(SelectorOp::Pseudo(structural_pseudo(index)?))
}

fn max_specificity(list: &[CompiledSelector]) -> Specificity {
    list.iter()
        .map(|s| s.specificity)
        .max()
        .unwrap_or(Specificity::ZERO)
}

fn skip_nth_ws(src: &str, mut pos: usize) -> usize {
    let bytes = src.as_bytes();
    loop {
        while bytes
            .get(pos)
            .is_some_and(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c))
        {
            pos += 1;
        }
        if bytes.get(pos) != Some(&b'/') || bytes.get(pos + 1) != Some(&b'*') {
            return pos;
        }
        let rest = src.get(pos + 2..).unwrap_or("");
        pos += 2 + rest.find("*/").map_or(rest.len(), |at| at + 2);
    }
}

fn parse_nth_int(src: &str, start: usize, end: usize, sign: i32) -> R<i32> {
    let digits = src.get(start..end).ok_or(InvalidNth)?;
    let value: i64 = digits.parse().map_err(|_| InvalidNth)?;
    i32::try_from(value * i64::from(sign)).map_err(|_| InvalidNth)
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
    let mut pos = skip_nth_ws(src, 0);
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
            let next = skip_nth_ws(src, end);
            let (b, anb_end) = if matches!(bytes.get(next), Some(b'+' | b'-')) {
                let b_sign = if bytes.get(next) == Some(&b'-') {
                    -1
                } else {
                    1
                };
                let b_start = skip_nth_ws(src, next + 1);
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
    let after = skip_nth_ws(src, anb_end);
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

#[derive(Default)]
pub(crate) struct NamespaceMap {
    default: Option<NamespaceId>,
    prefixes: Vec<(String, NamespaceId)>,
}

impl NamespaceMap {
    pub(crate) fn declare(&mut self, prelude: &str) {
        let (prefix, url) = split_namespace_decl(prelude);
        let ns = namespace_id_for_url(url);
        match prefix {
            Some(prefix) => self.declare_prefix(prefix, ns),
            None => self.default = Some(ns),
        }
    }

    fn declare_prefix(&mut self, prefix: &str, ns: NamespaceId) {
        for entry in &mut self.prefixes {
            if entry.0 == prefix {
                entry.1 = ns;
                return;
            }
        }
        self.prefixes.push((prefix.to_owned(), ns));
    }

    fn resolve_prefix(&self, prefix: &str) -> Option<NamespaceId> {
        self.prefixes
            .iter()
            .find(|entry| entry.0 == prefix)
            .map(|entry| entry.1)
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

fn rightmost_op_index(ops: &[SelectorOp]) -> u32 {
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

fn ancestor_hash_mask(ops: &[SelectorOp]) -> [u64; 2] {
    let mut mask = [0u64; 2];
    let mut in_ancestors = false;
    for op in ops {
        match op {
            SelectorOp::Combinator(Combinator::Child | Combinator::Descendant) => {
                in_ancestors = true;
            }
            SelectorOp::Combinator(_) => in_ancestors = false,
            SelectorOp::Is(list) => {
                let bits = is_ancestor_bits(list, in_ancestors);
                mask[0] |= bits[0];
                mask[1] |= bits[1];
            }
            _ if !in_ancestors => {}
            SelectorOp::Id(id) => set_mask_bit(&mut mask, hash_str(id)),
            SelectorOp::Class(class) => set_mask_bit(&mut mask, hash_str(class)),
            // Attr is omitted: push_ancestor_keys never inserts attribute names, so
            // hashing them here would make the filter reject valid matches.
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                set_mask_bit(&mut mask, hash_str(name));
            }
            _ => {}
        }
    }
    mask
}

/// Keys every match of an :is() list needs on an ancestor: only bits all branches share.
fn is_ancestor_bits(list: &[CompiledSelector], in_ancestors: bool) -> [u64; 2] {
    let Some(first) = list.first() else {
        return [0; 2];
    };
    let mut bits = branch_ancestor_bits(first, in_ancestors);
    for branch in list.iter().skip(1) {
        let need = branch_ancestor_bits(branch, in_ancestors);
        bits[0] &= need[0];
        bits[1] &= need[1];
    }
    bits
}

/// A branch in the subject or a sibling compound needs its ancestors; in an ancestor
/// compound its rightmost compound is an ancestor of the subject too.
fn branch_ancestor_bits(branch: &CompiledSelector, in_ancestors: bool) -> [u64; 2] {
    let mut bits = branch.ancestor_hash_mask;
    if in_ancestors {
        let self_bits = compound_self_mask(&branch.ops);
        bits[0] |= self_bits[0];
        bits[1] |= self_bits[1];
    }
    bits
}

/// Keys every element matching this compound carries itself; :not() and :has() add none.
fn compound_self_mask(ops: &[SelectorOp]) -> [u64; 2] {
    let mut mask = [0u64; 2];
    for op in ops {
        match op {
            SelectorOp::Combinator(_) => break,
            SelectorOp::Is(list) => {
                let bits = is_ancestor_bits(list, true);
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

fn list_requirements_intersection(list: &[CompiledSelector]) -> (ElementState, [u64; 2]) {
    let Some(first) = list.first() else {
        return (ElementState::EMPTY, [0; 2]);
    };
    let mut states = first.required_states;
    let mut bloom = first.doc_bloom_mask;
    for selector in list.iter().skip(1) {
        states = ElementState(states.0 & selector.required_states.0);
        bloom[0] &= selector.doc_bloom_mask[0];
        bloom[1] &= selector.doc_bloom_mask[1];
    }
    (states, bloom)
}

fn selector_requirements(ops: &[SelectorOp]) -> (ElementState, [u64; 2]) {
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
            SelectorOp::Is(list) | SelectorOp::Has(list) => {
                let (inner_states, inner_bloom) = list_requirements_intersection(list);
                states = states.union(inner_states);
                bloom[0] |= inner_bloom[0];
                bloom[1] |= inner_bloom[1];
            }
            _ => {}
        }
    }
    (states, bloom)
}

fn collect_feature_flags(ops: &[SelectorOp], flags: &mut SelectorFeatureFlags) {
    let mut chains = 0u32;
    collect_feature_flags_in(ops, flags, false, &mut chains);
    if chains >= 2 {
        flags.needs_memo = true;
    }
}

fn collect_feature_flags_in(
    ops: &[SelectorOp],
    flags: &mut SelectorFeatureFlags,
    in_nth_of: bool,
    chains: &mut u32,
) {
    for op in ops {
        match op {
            SelectorOp::Combinator(
                Combinator::Descendant | Combinator::NextSibling | Combinator::SubsequentSibling,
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
                        collect_feature_flags_in(&selector.ops, flags, true, chains);
                    }
                }
            }
            SelectorOp::Pseudo(pseudo) if is_structural_pseudo(pseudo) => {
                flags.uses_structural = true;
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
            | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                for selector in list.iter() {
                    collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                }
            }
            SelectorOp::Is(list) | SelectorOp::Not(list) => {
                for selector in list.iter() {
                    collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                }
            }
            SelectorOp::Has(list) => {
                flags.uses_has = true;
                for selector in list.iter() {
                    collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOP: ListFlags = ListFlags {
        forgiving: false,
        relative: false,
        in_has: false,
        allow_pseudo_element: true,
    };

    fn fast_selector_list(input: &str) -> Option<SelectorList> {
        let mut selectors = Vec::new();
        let parsed = try_parse_simple_selector_into(
            input,
            StyleLimits::default().max_selector_ops,
            None,
            &mut selectors,
        );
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
            let mut ops = 0;
            let general = parse_list(
                input,
                &StyleLimits::default(),
                0,
                &mut ops,
                TOP,
                &NamespaceMap::default(),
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
            let mut ops = 0;
            let general = parse_list(
                input,
                &StyleLimits::default(),
                0,
                &mut ops,
                TOP,
                &NamespaceMap::default(),
            )
            .unwrap();
            let fast = fast_selector_list(input).unwrap().selectors;
            assert_eq!(fast, general, "{input}");
        }
    }

    #[test]
    fn ancestor_hash_mask_ignores_attribute_names() {
        let mut ops = 0;
        let selector = parse_list(
            "html[data-theme=dark] .highlight .p",
            &StyleLimits::default(),
            0,
            &mut ops,
            TOP,
            &NamespaceMap::default(),
        )
        .unwrap()
        .remove(0);
        let mut expected = [0u64; 2];
        set_mask_bit(&mut expected, hash_str("html"));
        set_mask_bit(&mut expected, hash_str("highlight"));
        assert_eq!(selector.ancestor_hash_mask, expected);
    }

    fn parse_one(input: &str) -> CompiledSelector {
        let mut ops = 0;
        parse_list(
            input,
            &StyleLimits::default(),
            0,
            &mut ops,
            TOP,
            &NamespaceMap::default(),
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
            assert_eq!(parse_one(input).ancestor_hash_mask, expected, "{input}");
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
            assert_eq!(parse_one(input).ancestor_hash_mask, expected, "{input}");
        }
        assert_eq!(
            ancestor_hash_mask(&[SelectorOp::Is(
                Vec::<CompiledSelector>::new().into_boxed_slice()
            )]),
            [0, 0]
        );
        let branch = CompiledSelector {
            ops: vec![
                SelectorOp::Class("a".into()),
                SelectorOp::Is(Vec::<CompiledSelector>::new().into_boxed_slice()),
            ]
            .into_boxed_slice(),
            ..parse_one(".a")
        };
        let ops = [
            SelectorOp::Combinator(Combinator::Child),
            SelectorOp::Is(vec![branch].into_boxed_slice()),
        ];
        let mut expected = [0u64; 2];
        set_mask_bit(&mut expected, hash_str("a"));
        assert_eq!(ancestor_hash_mask(&ops), expected);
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
            let mut ops = 0;
            let parsed = parse_list(input, &limits, 0, &mut ops, TOP, &NamespaceMap::default());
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
    fn selector_op_limit_bounds_lists_and_compounds() {
        let limits = StyleLimits {
            max_selector_ops: 3,
            ..StyleLimits::default()
        };
        assert_eq!(
            parse_selector_list(".a.b.c.d", &limits).unwrap_err(),
            TooManyOps
        );
        assert!(parse_selector_list(".a.b.c", &limits).is_ok());
        let commas = ",".repeat(1000);
        assert_eq!(
            parse_selector_list(&commas, &StyleLimits::default()).unwrap_err(),
            Empty
        );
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
}
