// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::limits::StyleLimits;
use rustc_hash::FxHashMap;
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
}

pub fn parse_selector_list(input: &str, limits: &StyleLimits) -> R<SelectorList> {
    parse_selector_list_with_namespaces(input, limits, &NamespaceMap::default())
}

pub(crate) fn parse_selector_list_with_namespaces(
    input: &str,
    limits: &StyleLimits,
    namespaces: &NamespaceMap,
) -> R<SelectorList> {
    if let Some(list) =
        try_parse_simple_selector(input, limits.max_selector_ops, namespaces.default)
    {
        return Ok(list);
    }
    let mut ops = 0;
    let selectors = parse_list(input, limits, 0, &mut ops, false, false, namespaces)?;
    Ok(SelectorList { selectors })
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

const SIMPLE_PSEUDO_CLASSES: &[&str] = &[
    "hover",
    "focus",
    "active",
    "visited",
    "first-child",
    "last-child",
    "disabled",
    "checked",
    "focus-visible",
];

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
        let name = scan_simple_ident(compound, &mut local)?.to_owned();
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
        let name = scan_simple_ident(compound, &mut local)?.to_owned();
        let (op, spec) = if byte == b'#' {
            (SelectorOp::Id(name), Specificity::new(1, 0, 0))
        } else {
            (SelectorOp::Class(name), Specificity::new(0, 1, 0))
        };
        out.specificity = out.specificity.add(spec);
        out.ops.push(op);
    }
    Some(())
}

fn parse_simple_pseudo(compound: &str, local: &mut usize, out: &mut ParsedCompound) -> Option<()> {
    let bytes = compound.as_bytes();
    *local += 1;
    let double = bytes.get(*local) == Some(&b':');
    *local += usize::from(double);
    let name = scan_simple_ident(compound, local)?;
    let element = if name.eq_ignore_ascii_case("before") {
        Some(PseudoElement::Before)
    } else if name.eq_ignore_ascii_case("after") {
        Some(PseudoElement::After)
    } else {
        None
    };
    if double || element.is_some() {
        out.pseudo_element = Some(element?);
        out.specificity = out.specificity.add(Specificity::new(0, 0, 1));
        return Some(());
    }
    if !SIMPLE_PSEUDO_CLASSES
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(name))
    {
        return None;
    }
    out.ops.push(simple_pseudo(name)?);
    out.specificity = out.specificity.add(Specificity::new(0, 1, 0));
    Some(())
}

#[inline(never)]
fn try_parse_simple_selector(
    input: &str,
    max_ops: usize,
    default_ns: Option<NamespaceId>,
) -> Option<SelectorList> {
    if input.is_empty() || input.len() > SIMPLE_MAX_BYTES {
        return None;
    }
    let mut commas = 0usize;
    for byte in input.bytes() {
        if !is_simple_byte(byte) {
            return None;
        }
        commas += usize::from(byte == b',');
    }
    if commas >= SIMPLE_MAX_SELECTORS {
        return None;
    }
    let mut selectors = Vec::with_capacity(commas + 1);
    for part in input.split(',') {
        let selector = try_parse_simple_complex(part.trim_ascii(), default_ns)?;
        if selector.ops.len() > max_ops {
            return None;
        }
        selectors.push(selector);
    }
    Some(SelectorList { selectors })
}

#[inline(never)]
fn build_ops(
    compounds: &mut SmallVec<[ParsedCompound; 4]>,
    combs: &[Combinator],
    leading: Option<Combinator>,
) -> (Vec<SelectorOp>, Specificity, Option<PseudoElement>) {
    let extra = usize::from(leading.is_some()) * 2;
    let total = combs.len() + compounds.iter().map(|c| c.ops.len()).sum::<usize>() + extra;
    let mut ops = Vec::with_capacity(total);
    let mut specificity = Specificity::ZERO;
    let pseudo_element = compounds.last().and_then(|c| c.pseudo_element);
    for (index, compound) in compounds.iter_mut().enumerate().rev() {
        ops.extend(compound.ops.drain(..));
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
        parse_simple_compound(input, &mut pos, compounds.last_mut()?, default_ns)?;
        let ws_start = pos;
        pos = skip_ascii_ws(bytes, pos);
        if pos == bytes.len() {
            break;
        }
        if compounds.last().is_some_and(|c| c.pseudo_element.is_some()) {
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
    let (ops, specificity, pseudo_element) = build_ops(&mut compounds, combs.as_slice(), None);
    let mut flags = SelectorFeatureFlags::default();
    collect_feature_flags(&ops, &mut flags);
    let (required_states, doc_bloom_mask) = selector_requirements(&ops);
    let rightmost_op = rightmost_op_index(&ops);
    let ancestor_hash_mask = ancestor_hash_mask(&ops);
    let selector = CompiledSelector {
        ops,
        specificity,
        rightmost_op,
        pseudo_element,
        ancestor_hash_mask,
        required_states,
        doc_bloom_mask,
        flags,
    };
    Some(selector)
}

#[cold]
#[inline(never)]
fn parse_list(
    src: &str,
    limits: &StyleLimits,
    depth: u16,
    ops: &mut usize,
    forgiving: bool,
    relative: bool,
    namespaces: &NamespaceMap,
) -> R<Vec<CompiledSelector>> {
    let commas = src.as_bytes().iter().filter(|byte| **byte == b',').count();
    let mut out = Vec::with_capacity(commas + 1);
    for part in CommaSplitter::new(src) {
        let trimmed = part.trim();
        match (trimmed.is_empty(), forgiving) {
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
        };
        match parser.parse_complex(relative) {
            Ok(sel) => {
                *ops = parser.ops;
                out.push(sel);
            }
            Err(e @ (TooDeep | TooManyOps)) => return Err(e),
            Err(_) if forgiving => {}
            Err(e) => return Err(e),
        }
    }
    if out.is_empty() && !forgiving {
        return Err(Empty);
    }
    Ok(out)
}

struct CommaSplitter<'a> {
    src: &'a str,
    start: usize,
    index: usize,
    depth: i32,
    quote: Option<u8>,
    done: bool,
}

impl<'a> CommaSplitter<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            start: 0,
            index: 0,
            depth: 0,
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
                    b'"' | b'\'' => self.quote = Some(byte),
                    b'(' | b'[' => self.depth += 1,
                    b')' | b']' => self.depth -= 1,
                    b',' if self.depth == 0 => {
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

fn push(out: &mut ParsedCompound, op: SelectorOp, spec: Specificity) {
    out.ops.push(op);
    out.specificity = out.specificity.add(spec);
}

impl<'a> Parser<'a> {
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

    #[cold]
    #[inline(never)]
    fn take_paren(&mut self) -> R<&'a str> {
        if self.bump() != Some(b'(') {
            return Err(UnexpectedToken);
        }
        let (start, mut depth, mut quote) = (self.pos, 1u32, None::<u8>);
        while let Some(byte) = self.peek() {
            self.pos += 1;
            match quote {
                Some(_) if byte == b'\\' => self.pos += 1,
                Some(q) if byte == q => quote = None,
                Some(_) => {}
                None => match byte {
                    b'"' | b'\'' => quote = Some(byte),
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            return self.src.get(start..self.pos - 1).ok_or(UnexpectedEnd);
                        }
                    }
                    _ => {}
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
        let mut out = String::new();
        loop {
            let ch = self.peek_char().ok_or(UnexpectedEnd)?;
            self.pos += ch.len_utf8();
            match ch {
                c if c == quote => return Ok(out),
                '\\' => {
                    let next = self.peek_char().ok_or(UnexpectedEnd)?;
                    self.pos += next.len_utf8();
                    out.push(next);
                }
                '\n' => return Err(UnexpectedToken),
                _ => out.push(ch),
            }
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
            name,
            op: AttrOp::Exists,
            value: String::new(),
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
            attr.value = match self.peek() {
                Some(b'"') | Some(b'\'') => self.parse_string()?,
                _ => self.parse_ident()?,
            };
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
                push(out, SelectorOp::Universal, Specificity::ZERO);
                return Ok(());
            }
            _ => {
                let prefix = self.parse_ident_cow()?;
                if self.peek() != Some(b'|') {
                    let ns = self
                        .namespaces
                        .default
                        .map_or(NamespaceMatch::Unprefixed, NamespaceMatch::Id);
                    push(
                        out,
                        SelectorOp::Tag {
                            name: prefix.into_owned(),
                            ns,
                        },
                        Specificity::new(0, 0, 1),
                    );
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
                push(out, SelectorOp::Universal, Specificity::ZERO);
            } else {
                push(
                    out,
                    SelectorOp::Tag {
                        name: String::new(),
                        ns,
                    },
                    Specificity::new(0, 0, 1),
                );
            }
            return Ok(());
        }
        let name = self.parse_ident()?;
        push(out, SelectorOp::Tag { name, ns }, Specificity::new(0, 0, 1));
        Ok(())
    }

    fn parse_compound(&mut self, out: &mut ParsedCompound) -> R<()> {
        while let Some(byte) = self.peek() {
            match byte {
                b'#' | b'.' => {
                    self.pos += 1;
                    let name = self.parse_ident()?;
                    let (op, spec) = match byte {
                        b'#' => (SelectorOp::Id(name), Specificity::new(1, 0, 0)),
                        _ => (SelectorOp::Class(name), Specificity::new(0, 1, 0)),
                    };
                    push(out, op, spec);
                }
                b'[' => {
                    let attr = self.parse_attr()?;
                    push(out, SelectorOp::Attr(attr), Specificity::new(0, 1, 0));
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
        if double || matches!(name, "before" | "after" | "first-line" | "first-letter") {
            return self.parse_pseudo_element(name, out);
        }
        let (op, spec) = self.parse_pseudo_class(name)?;
        push(out, op, spec);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn parse_pseudo_element(&mut self, name: &str, out: &mut ParsedCompound) -> R<()> {
        if name == "part" {
            let part = self.take_paren()?.trim().to_owned();
            if part.is_empty() {
                return Err(UnexpectedToken);
            }
            push(out, SelectorOp::Part(part), Specificity::new(0, 0, 1));
            out.pseudo_element = Some(PseudoElement::Part);
            return Ok(());
        }
        let functional = FUNCTIONAL_PSEUDO_ELEMENTS
            .iter()
            .find(|(entry, _)| *entry == name)
            .map(|(_, element)| *element);
        let element = match functional {
            Some(element) => {
                if self.take_paren()?.trim().is_empty() {
                    return Err(UnexpectedToken);
                }
                element
            }
            None => {
                if self.peek() == Some(b'(') {
                    return Err(UnknownPseudoElement);
                }
                PSEUDO_ELEMENTS
                    .iter()
                    .find(|(entry, _)| *entry == name)
                    .map(|(_, element)| *element)
                    .ok_or(UnknownPseudoElement)?
            }
        };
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
        match name {
            "is" | "where" => {
                let list = self.parse_nested(true)?;
                let spec = if name == "where" {
                    Specificity::ZERO
                } else {
                    max_specificity(&list)
                };
                Ok((SelectorOp::Is(list), spec))
            }
            "not" => {
                let list = self.parse_nested(false)?;
                let spec = max_specificity(&list);
                Ok((SelectorOp::Not(list), spec))
            }
            "has" => {
                let list = self.parse_relative()?;
                let spec = max_specificity(&list);
                Ok((SelectorOp::Has(list), spec))
            }
            "nth-child" => self.parse_nth(NthKind::Child, true),
            "nth-last-child" => self.parse_nth(NthKind::LastChild, true),
            "nth-of-type" => self.parse_nth(NthKind::OfType, false),
            "nth-last-of-type" => self.parse_nth(NthKind::LastOfType, false),
            "lang" => {
                let lang = self
                    .take_paren()?
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_ascii_lowercase();
                if lang.is_empty() {
                    return Err(UnexpectedToken);
                }
                Ok((SelectorOp::Pseudo(PseudoClass::Lang(lang)), one))
            }
            "host" if self.peek() != Some(b'(') => {
                Ok((SelectorOp::Pseudo(PseudoClass::Host(None)), one))
            }
            "host" | "host-context" => {
                let list = self.parse_nested(false)?;
                let spec = one.add(max_specificity(&list));
                let pseudo = if name == "host" {
                    PseudoClass::Host(Some(list))
                } else {
                    PseudoClass::HostContext(list)
                };
                Ok((SelectorOp::Pseudo(pseudo), spec))
            }
            _ => Err(UnknownPseudoClass),
        }
    }

    #[cold]
    #[inline(never)]
    fn parse_nth(&mut self, kind: NthKind, allow_of: bool) -> R<(SelectorOp, Specificity)> {
        let content = self.take_paren()?;
        let (anb_part, of_part) = split_nth_of(content);
        let anb = parse_an_plus_b(anb_part.trim())?;
        let mut spec = Specificity::new(0, 1, 0);
        let of = match of_part {
            Some(rest) => {
                if !allow_of {
                    return Err(UnexpectedToken);
                }
                let limits = self.limits;
                let depth = self.depth.saturating_add(1);
                let list = parse_list(
                    rest.trim(),
                    limits,
                    depth,
                    &mut self.ops,
                    false,
                    false,
                    self.namespaces,
                )?;
                spec = spec.add(max_specificity(&list));
                Some(list)
            }
            None => None,
        };
        Ok((SelectorOp::Pseudo(PseudoClass::Nth { kind, anb, of }), spec))
    }

    #[cold]
    #[inline(never)]
    fn parse_nested(&mut self, forgiving: bool) -> R<Vec<CompiledSelector>> {
        let content = self.take_paren()?;
        let limits = self.limits;
        let depth = self.depth.saturating_add(1);
        let list = parse_list(
            content,
            limits,
            depth,
            &mut self.ops,
            forgiving,
            false,
            self.namespaces,
        )?;
        if list.is_empty() {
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
            false,
            true,
            self.namespaces,
        )
    }

    fn relative_comb(&mut self) -> Combinator {
        let comb = match self.peek() {
            Some(b'>') => Combinator::Child,
            Some(b'+') => Combinator::NextSibling,
            Some(b'~') => Combinator::SubsequentSibling,
            _ => Combinator::Descendant,
        };
        self.pos += usize::from(matches!(self.peek(), Some(b'>' | b'+' | b'~')));
        comb
    }

    #[inline(never)]
    fn parse_complex(&mut self, relative: bool) -> R<CompiledSelector> {
        if self.depth > self.limits.max_selector_depth {
            return Err(TooDeep);
        }
        self.skip_ws();
        let leading = if relative {
            Some(self.relative_comb())
        } else {
            None
        };
        self.skip_ws();
        let mut compounds: SmallVec<[ParsedCompound; 4]> = SmallVec::new();
        let mut combinators: SmallVec<[Combinator; 8]> = SmallVec::new();
        loop {
            compounds.push(ParsedCompound::new());
            let Some(compound) = compounds.last_mut() else {
                return Err(UnexpectedToken);
            };
            self.parse_compound(compound)?;
            if compound.ops.is_empty() && compound.pseudo_element.is_none() {
                return Err(UnexpectedToken);
            }
            let had_ws = self.skip_ws();
            let Some(byte) = self.peek() else {
                break;
            };
            let comb = match byte {
                b',' | b')' => break,
                b'>' => Combinator::Child,
                b'+' => Combinator::NextSibling,
                b'~' => Combinator::SubsequentSibling,
                _ if had_ws => Combinator::Descendant,
                _ => return Err(UnexpectedToken),
            };
            if compounds.last().is_some_and(|c| c.pseudo_element.is_some()) {
                return Err(UnexpectedToken);
            }
            self.pos += usize::from(matches!(byte, b'>' | b'+' | b'~'));
            combinators.push(comb);
            self.skip_ws();
        }
        if self.pos < self.src.len() {
            return Err(UnexpectedToken);
        }
        let (ops, specificity, pseudo_element) =
            build_ops(&mut compounds, combinators.as_slice(), leading);
        self.ops = self.ops.saturating_add(ops.len());
        if self.ops > self.limits.max_selector_ops {
            return Err(TooManyOps);
        }
        let mut flags = SelectorFeatureFlags::default();
        collect_feature_flags(&ops, &mut flags);
        let rightmost_op = rightmost_op_index(&ops);
        let mask = ancestor_hash_mask(&ops);
        let (required_states, doc_bloom_mask) = selector_requirements(&ops);
        Ok(CompiledSelector {
            ops,
            specificity,
            rightmost_op,
            pseudo_element,
            ancestor_hash_mask: mask,
            required_states,
            doc_bloom_mask,
            flags,
        })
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
const PSEUDO_ELEMENTS: &[(&str, PseudoElement)] = &[
    ("before", PseudoElement::Before), ("after", PseudoElement::After), ("marker", PseudoElement::Marker),
    ("first-line", PseudoElement::FirstLine), ("first-letter", PseudoElement::FirstLetter),
    ("placeholder", PseudoElement::Placeholder), ("selection", PseudoElement::Selection), ("backdrop", PseudoElement::Backdrop),
    ("file-selector-button", PseudoElement::FileSelectorButton), ("cue", PseudoElement::Cue), ("details-content", PseudoElement::DetailsContent),
    ("target-text", PseudoElement::TargetText), ("search-text", PseudoElement::SearchText), ("grammar-error", PseudoElement::GrammarError),
    ("spelling-error", PseudoElement::SpellingError), ("view-transition", PseudoElement::ViewTransition), ("checkmark", PseudoElement::Checkmark), ("picker-icon", PseudoElement::PickerIcon),
];

#[rustfmt::skip]
const FUNCTIONAL_PSEUDO_ELEMENTS: &[(&str, PseudoElement)] = &[
    ("slotted", PseudoElement::Slotted), ("highlight", PseudoElement::Highlight), ("view-transition-group", PseudoElement::ViewTransition),
    ("view-transition-image-pair", PseudoElement::ViewTransition), ("view-transition-old", PseudoElement::ViewTransition), ("view-transition-new", PseudoElement::ViewTransition),
];

#[rustfmt::skip]
const STATE_NAMES: &[&str] = &[
    "hover", "active", "focus", "focus-within", "focus-visible", "checked",
    "indeterminate", "disabled", "enabled", "required", "optional", "read-only",
    "read-write", "valid", "invalid", "user-valid", "user-invalid", "in-range",
    "out-of-range", "link", "visited", "target", "default", "defined",
    "fullscreen", "modal", "popover-open", "open", "placeholder-shown", "autofill",
];

#[rustfmt::skip]
const STRUCTURAL: &[(&str, PseudoClass)] = &[
    ("root", PseudoClass::Root), ("empty", PseudoClass::Empty), ("first-child", PseudoClass::FirstChild),
    ("last-child", PseudoClass::LastChild), ("only-child", PseudoClass::OnlyChild),
    ("first-of-type", PseudoClass::FirstOfType), ("last-of-type", PseudoClass::LastOfType),
    ("only-of-type", PseudoClass::OnlyOfType), ("scope", PseudoClass::Scope), ("any-link", PseudoClass::AnyLink),
];

fn simple_pseudo(name: &str) -> Option<SelectorOp> {
    if let Some(index) = STATE_NAMES
        .iter()
        .position(|entry| entry.eq_ignore_ascii_case(name))
    {
        return Some(SelectorOp::Pseudo(PseudoClass::State(ElementState(
            1 << index,
        ))));
    }
    let (_, pseudo) = STRUCTURAL
        .iter()
        .find(|(entry, _)| entry.eq_ignore_ascii_case(name))?;
    Some(SelectorOp::Pseudo((*pseudo).clone()))
}

fn max_specificity(list: &[CompiledSelector]) -> Specificity {
    list.iter()
        .map(|s| s.specificity)
        .max()
        .unwrap_or(Specificity::ZERO)
}

#[cold]
#[inline(never)]
fn split_nth_of(src: &str) -> (&str, Option<&str>) {
    let Some(index) = src
        .as_bytes()
        .windows(4)
        .position(|window| window.eq_ignore_ascii_case(b" of "))
    else {
        return (src, None);
    };
    let left = src.get(..index).unwrap_or(src);
    (left, src.get(index + 4..))
}

#[cold]
#[inline(never)]
fn parse_an_plus_b(input: &str) -> R<AnPlusB> {
    let compact: String = input
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match compact.as_str() {
        "odd" => Ok(AnPlusB { a: 2, b: 1 }),
        "even" => Ok(AnPlusB { a: 2, b: 0 }),
        _ => {
            let Some((left, right)) = compact.split_once('n') else {
                return Ok(AnPlusB {
                    a: 0,
                    b: compact.parse().map_err(|_| InvalidNth)?,
                });
            };
            let a = match left {
                "" | "+" => 1,
                "-" => -1,
                _ => left.parse().map_err(|_| InvalidNth)?,
            };
            let b = if right.is_empty() {
                0
            } else {
                right.parse().map_err(|_| InvalidNth)?
            };
            Ok(AnPlusB { a, b })
        }
    }
}

#[derive(Default)]
pub(crate) struct NamespaceMap {
    default: Option<NamespaceId>,
    prefixes: FxHashMap<String, NamespaceId>,
}

impl NamespaceMap {
    pub(crate) fn declare(&mut self, prelude: &str) {
        let (prefix, url) = split_namespace_decl(prelude);
        let ns = namespace_id_for_url(url);
        match prefix {
            Some(prefix) => {
                self.prefixes.insert(prefix.to_owned(), ns);
            }
            None => self.default = Some(ns),
        }
    }

    fn resolve_prefix(&self, prefix: &str) -> Option<NamespaceId> {
        self.prefixes.get(prefix).copied()
    }
}

fn split_namespace_decl(text: &str) -> (Option<&str>, &str) {
    let text = text.trim_ascii();
    let url_form = text
        .get(..4)
        .is_some_and(|head| head.eq_ignore_ascii_case("url("));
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
        .is_some_and(|head| head.eq_ignore_ascii_case("url("))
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
    if url.eq_ignore_ascii_case("http://www.w3.org/1999/xhtml") {
        NamespaceId::Html
    } else if url.eq_ignore_ascii_case("http://www.w3.org/2000/svg") {
        NamespaceId::Svg
    } else if url.eq_ignore_ascii_case("http://www.w3.org/1998/Math/MathML") {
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
    for op in ops {
        match op {
            SelectorOp::Attr(_) => flags.has_attrs = true,
            SelectorOp::Pseudo(PseudoClass::State(state)) => {
                flags.states = flags.states.union(*state);
            }
            SelectorOp::Pseudo(PseudoClass::AnyLink) => {
                let link = ElementState::LINK.union(ElementState::VISITED);
                flags.states = flags.states.union(link);
            }
            SelectorOp::Pseudo(PseudoClass::Nth { of, .. }) => {
                flags.uses_structural = true;
                if let Some(list) = of {
                    collect_list_feature_flags(list, flags);
                }
            }
            SelectorOp::Pseudo(pseudo) if is_structural_pseudo(pseudo) => {
                flags.uses_structural = true;
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
            | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                collect_list_feature_flags(list, flags);
            }
            SelectorOp::Is(list) | SelectorOp::Not(list) => {
                collect_list_feature_flags(list, flags);
            }
            SelectorOp::Has(list) => {
                flags.uses_has = true;
                collect_list_feature_flags(list, flags);
            }
            _ => {}
        }
    }
}

fn collect_list_feature_flags(list: &[CompiledSelector], flags: &mut SelectorFeatureFlags) {
    for selector in list {
        collect_feature_flags(&selector.ops, flags);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fast_selector_list(input: &str) -> Option<SelectorList> {
        try_parse_simple_selector(input, StyleLimits::default().max_selector_ops, None)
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
                false,
                false,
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
                false,
                false,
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
            false,
            false,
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
            false,
            false,
            &NamespaceMap::default(),
        )
        .unwrap()
        .remove(0)
    }

    #[test]
    fn has_propagates_requirements() {
        let missing = doc_bloom_hash("missing");
        let word = ((missing >> 6) & 1) as usize;
        let bit = 1u64 << (missing & 63);

        let has_class = parse_one("body:has(.missing)");
        assert_ne!(has_class.doc_bloom_mask[word] & bit, 0);

        let has_state = parse_one(".btn:has(:focus-visible)");
        assert_eq!(has_state.required_states, ElementState::FOCUS_VISIBLE);

        let negated = parse_one(".card:not(:has(.missing))");
        assert_eq!(negated.doc_bloom_mask[word] & bit, 0);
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
        assert_eq!(ancestor_hash_mask(&[SelectorOp::Is(Vec::new())]), [0, 0]);
        let branch = CompiledSelector {
            ops: vec![
                SelectorOp::Class("a".to_owned()),
                SelectorOp::Is(Vec::new()),
            ],
            ..parse_one(".a")
        };
        let ops = [
            SelectorOp::Combinator(Combinator::Child),
            SelectorOp::Is(vec![branch]),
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
            let parsed = parse_list(
                input,
                &limits,
                0,
                &mut ops,
                false,
                false,
                &NamespaceMap::default(),
            );
            assert_eq!(parsed.unwrap_err(), expected, "{input}");
        }
    }

    #[test]
    fn escaped_idents_and_attr_names_keep_their_values() {
        assert_eq!(
            parse_one(".a\\:b").ops,
            vec![SelectorOp::Class("a:b".to_owned())]
        );
        assert_eq!(
            parse_one("#\\31 23").ops,
            vec![SelectorOp::Id("123".to_owned())]
        );
        assert_eq!(
            parse_one("[DATA-X]").ops,
            vec![SelectorOp::Attr(AttrSelector {
                name: "data-x".to_owned(),
                op: AttrOp::Exists,
                value: String::new(),
                case_insensitive: false,
            })]
        );
    }
}
