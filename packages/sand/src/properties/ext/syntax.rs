// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Static syntax combinators over CSS component values.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use crate::cascade::apply::parse::parse_ext_color;
use crate::computed::bg_filters::parse_background_images;
use crate::computed::types::LengthPct;
use crate::computed::WritingMode;
use crate::computed::StylePool;
use crate::limits::StyleLimits;
use crate::properties::parse_css_wide;
use crate::syntax::tokenizer::{tokenize_into, unescape_css};
use crate::syntax::{Span, Token, TokenKind};
use crate::values::calc::{
    eval_angle, eval_number, eval_time, parse_length_or_pct_tree, CalcLength, CalcNode, EvalContext,
};

use super::value::{ExtValue, Sep};

/// Row table macro: one row per line, shared by every family.
macro_rules! rows {
    ($($id:ident => $initial:literal, $syntax:expr;)*) => {
        &[$($crate::properties::ext::ExtRow {
            id: $crate::properties::PropertyId::$id,
            initial: $initial,
            syntax: &$syntax,
        },)*]
    };
}
pub(super) use rows;

/// Evaluation context shared by every syntax node.
pub struct ExtCtx<'a> {
    pub eval: &'a EvalContext,
    pub dark_mode: bool,
    pub limits: &'a StyleLimits,
    pub writing_mode: WritingMode,
}

/// Static grammar for one `Ext` property value.
#[derive(Clone, Copy)]
pub enum Syntax {
    Keywords(&'static [&'static str]),
    Alias(&'static [(&'static str, &'static str)]),
    AxisAliases {
        horizontal: &'static [(&'static str, &'static str)],
        vertical: &'static [(&'static str, &'static str)],
    },
    Integer {
        min: i32,
        max: i32,
    },
    Number {
        min: f32,
        max: f32,
    },
    Percent {
        min: f32,
    },
    Length {
        min: f32,
    },
    LengthPct {
        min: f32,
    },
    Angle,
    Time {
        min: f32,
    },
    Color,
    Image,
    Url,
    Str,
    Ident {
        not: &'static [&'static str],
    },
    Seq(Sep, &'static [Syntax]),
    AnyOrder(&'static [Syntax]),
    OneOf(&'static [Syntax]),
    Opt(&'static Syntax),
    Repeat {
        item: &'static Syntax,
        sep: Sep,
        min: usize,
        max: usize,
    },
    Pair(&'static Syntax),
    PairDedup(&'static Syntax),
    Func(&'static str, &'static Syntax),
    Map(&'static Syntax, fn(ExtValue) -> Option<ExtValue>),
    FlagSet(&'static FlagSpec),
    Custom(fn(&mut Input<'_>, &mut StylePool, &ExtCtx<'_>) -> Option<ExtValue>),
}

/// Kind of one component value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComponentKind {
    Ident,
    Function,
    String,
    Url,
    Number,
    Percentage,
    Dimension,
    Hash,
    Delim(char),
    Block,
    Other,
}

/// One component value with its source text and inner block text.
#[derive(Clone, Copy, Debug)]
pub struct Component<'a> {
    kind: ComponentKind,
    text: &'a str,
    inner: &'a str,
    name: &'a str,
    unit: &'a str,
    number: f32,
    is_int: bool,
    next: usize,
    inner_start: usize,
    inner_end: usize,
    inner_offset: u32,
}

impl<'a> Component<'a> {
    pub fn kind(self) -> ComponentKind {
        self.kind
    }
    pub fn text(self) -> &'a str {
        self.text
    }
    pub fn inner(self) -> &'a str {
        self.inner
    }
    pub fn name(self) -> &'a str {
        self.name
    }
    pub fn unit(self) -> &'a str {
        self.unit
    }
    pub fn number(self) -> f32 {
        self.number
    }
    pub fn is_int(self) -> bool {
        self.is_int
    }
}

/// Tokenize `text` into a fresh buffer; refuses truncated input.
fn tokenize_buf(text: &str, limits: &StyleLimits) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    if tokenize_into(text, limits, &mut tokens) {
        return None;
    }
    Some(tokens)
}

fn shift_token(token: &mut Token, base: u32) {
    token.span.start = token.span.start.saturating_sub(base);
    token.span.end = token.span.end.saturating_sub(base);
    if let TokenKind::Dimension {
        unit_start,
        unit_end,
        ..
    } = &mut token.kind
    {
        *unit_start = unit_start.saturating_sub(base);
        *unit_end = unit_end.saturating_sub(base);
    }
}

/// Cursor over the component values of one value text.
pub struct Input<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    limits: &'a StyleLimits,
    depth: u16,
    steps: Rc<Cell<usize>>,
    close_cache: Cell<(usize, usize)>,
}

impl<'a> Input<'a> {
    /// Tokenize `text` into a fresh cursor; refuses truncated input.
    pub fn new(text: &'a str, limits: &'a StyleLimits) -> Option<Self> {
        let tokens = tokenize_buf(text, limits)?;
        Some(Self::from_tokens(text, tokens, limits))
    }

    fn from_tokens(text: &'a str, tokens: Vec<Token>, limits: &'a StyleLimits) -> Self {
        Self {
            src: text,
            tokens,
            pos: 0,
            limits,
            depth: 0,
            steps: Rc::new(Cell::new(0)),
            close_cache: Cell::new((usize::MAX, usize::MAX)),
        }
    }

    pub fn save(&self) -> usize {
        self.pos
    }
    pub fn restore(&mut self, mark: usize) {
        self.pos = mark;
    }
    pub fn peek(&self) -> Option<Component<'a>> {
        self.component_at(self.skip_ws_index(self.pos))
    }
    pub fn is_empty(&self) -> bool {
        self.peek().is_none()
    }

    /// Source text from the next component to the end of the input.
    pub fn remaining_text(&self) -> Option<&'a str> {
        let token = self.tokens.get(self.skip_ws_index(self.pos))?;
        if matches!(token.kind, TokenKind::Eof) {
            return None;
        }
        self.src.get(token.span.start as usize..)
    }

    /// Consume every remaining component value.
    pub fn consume_all(&mut self) {
        while self.next_component().is_some() {}
    }

    pub fn next_component(&mut self) -> Option<Component<'a>> {
        let component = self.component_at(self.skip_ws_index(self.pos))?;
        self.pos = component.next;
        Some(component)
    }

    /// Build a cursor over a function or bracket block's inner text.
    pub fn enter(&self, component: Component<'a>) -> Option<Input<'a>> {
        let depth = self.depth.checked_add(1)?;
        if depth > self.limits.max_nesting_depth {
            return None;
        }
        let inner = component.inner();
        let base = component.inner_offset;
        let source = self
            .tokens
            .get(component.inner_start..component.inner_end)?;
        let mut tokens = Vec::with_capacity(source.len() + 1);
        for token in source {
            let mut token = *token;
            shift_token(&mut token, base);
            tokens.push(token);
        }
        if !matches!(tokens.last().map(|token| token.kind), Some(TokenKind::Eof)) {
            let len = inner.len().min(u32::MAX as usize) as u32;
            tokens.push(Token {
                kind: TokenKind::Eof,
                span: Span::new(len, len),
            });
        }
        Some(Input {
            src: inner,
            tokens,
            pos: 0,
            limits: self.limits,
            depth,
            steps: Rc::clone(&self.steps),
            close_cache: Cell::new((usize::MAX, usize::MAX)),
        })
    }

    fn charge(&mut self) -> bool {
        let steps = self.steps.get().saturating_add(1);
        self.steps.set(steps);
        let budget = self.limits.max_tokens.saturating_mul(4).max(1024);
        steps <= budget
    }

    fn skip_ws_index(&self, mut index: usize) -> usize {
        while matches!(
            self.tokens.get(index).map(|token| token.kind),
            Some(TokenKind::Whitespace)
        ) {
            index += 1;
        }
        index
    }

    fn find_close(&self, index: usize) -> Option<usize> {
        let cached = self.close_cache.get();
        if cached.0 == index {
            return (cached.1 != usize::MAX).then_some(cached.1);
        }
        let close = self.scan_close(index);
        self.close_cache.set((index, close.unwrap_or(usize::MAX)));
        close
    }

    fn scan_close(&self, index: usize) -> Option<usize> {
        let first = self.tokens.get(index)?;
        let mut stack = Vec::with_capacity(4);
        stack.push(match first.kind {
            TokenKind::Function | TokenKind::LParen => b')',
            TokenKind::LBracket => b']',
            TokenKind::LBrace => b'}',
            _ => return Some(index),
        });
        let mut cursor = index + 1;
        while let Some(token) = self.tokens.get(cursor) {
            match token.kind {
                TokenKind::Eof => return None,
                TokenKind::Function | TokenKind::LParen => stack.push(b')'),
                TokenKind::LBracket => stack.push(b']'),
                TokenKind::LBrace => stack.push(b'}'),
                TokenKind::RParen if stack.last() == Some(&b')') => {
                    stack.pop();
                }
                TokenKind::RBracket if stack.last() == Some(&b']') => {
                    stack.pop();
                }
                TokenKind::RBrace if stack.last() == Some(&b'}') => {
                    stack.pop();
                }
                _ => {}
            }
            if stack.is_empty() {
                return Some(cursor);
            }
            if stack.len() > usize::from(self.limits.max_nesting_depth) {
                return None;
            }
            cursor += 1;
        }
        None
    }

    fn component_at(&self, index: usize) -> Option<Component<'a>> {
        let token = self.tokens.get(index)?;
        let span = token.span;
        let start = span.start as usize;
        let mut component = Component {
            kind: ComponentKind::Other,
            text: span.slice(self.src),
            inner: "",
            name: "",
            unit: "",
            number: 0.0,
            is_int: false,
            next: index + 1,
            inner_start: 0,
            inner_end: 0,
            inner_offset: 0,
        };
        match token.kind {
            TokenKind::Whitespace | TokenKind::Eof => return None,
            TokenKind::Ident => component.kind = ComponentKind::Ident,
            TokenKind::String => component.kind = ComponentKind::String,
            TokenKind::Url => component.kind = ComponentKind::Url,
            TokenKind::Number { value, is_int } => {
                component.kind = ComponentKind::Number;
                component.number = value;
                component.is_int = is_int;
            }
            TokenKind::Percentage(value) => {
                component.kind = ComponentKind::Percentage;
                component.number = value;
            }
            TokenKind::Dimension {
                value,
                unit_start,
                unit_end,
            } => {
                component.kind = ComponentKind::Dimension;
                component.number = value;
                component.unit = self
                    .src
                    .get(unit_start as usize..unit_end as usize)
                    .unwrap_or("");
            }
            TokenKind::Hash { .. } => component.kind = ComponentKind::Hash,
            TokenKind::Delim(ch) => component.kind = ComponentKind::Delim(ch),
            TokenKind::Comma => component.kind = ComponentKind::Delim(','),
            TokenKind::Function | TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                let is_function = matches!(token.kind, TokenKind::Function);
                component.kind = if is_function {
                    ComponentKind::Function
                } else {
                    ComponentKind::Block
                };
                if is_function {
                    let raw = span.slice(self.src);
                    component.name = raw.strip_suffix('(').unwrap_or(raw);
                }
                component.inner_start = index + 1;
                component.inner_offset = span.end;
                match self.find_close(index) {
                    Some(close) => {
                        let close_span = self.tokens.get(close)?.span;
                        component.text = self.src.get(start..close_span.end as usize).unwrap_or("");
                        component.inner = self
                            .src
                            .get(span.end as usize..close_span.start as usize)
                            .unwrap_or("");
                        component.next = close + 1;
                        component.inner_end = close;
                    }
                    None => {
                        component.text = self.src.get(start..).unwrap_or("");
                        component.inner = self.src.get(span.end as usize..).unwrap_or("");
                        component.next = self.tokens.len();
                        component.inner_end = self.tokens.len();
                    }
                }
            }
            _ => {}
        }
        Some(component)
    }
}

fn consume_sep(input: &mut Input<'_>, sep: Sep) -> bool {
    let wanted = match sep {
        Sep::Space => return true,
        Sep::Comma => ',',
        Sep::Slash => '/',
    };
    if input.peek().map(Component::kind) != Some(ComponentKind::Delim(wanted)) {
        return false;
    }
    input.next_component().is_some()
}

fn bounded(value: f64, min: f64, max: f64, is_math: bool) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    if is_math {
        if min > max {
            return None;
        }
        Some(crate::ascii::clamp_f64(value, min, max))
    } else if value < min || value > max {
        None
    } else {
        Some(value)
    }
}

pub(crate) fn is_reserved_ident(text: &str) -> bool {
    parse_css_wide(text).is_some() || crate::ascii::eq_ci(text, "default")
}

fn parse_url_text(raw: &str) -> Option<Box<str>> {
    if !crate::ascii::eq_ci(raw.get(..4)?, "url(") {
        return None;
    }
    let inner = raw.get(4..)?.strip_suffix(')')?.trim_ascii();
    let value = match inner.as_bytes().first().copied() {
        Some(quote @ (b'"' | b'\'')) => {
            let body = inner.get(1..)?.strip_suffix(quote as char)?;
            unescape_css(body).into_owned()
        }
        _ => unescape_css(inner).into_owned(),
    };
    Some(value.into_boxed_str())
}

fn parse_string_text(raw: &str) -> Option<Box<str>> {
    let bytes = raw.as_bytes();
    let quote = *bytes.first()?;
    if !matches!(quote, b'"' | b'\'') || bytes.last() != Some(&quote) {
        return None;
    }
    let body = raw.get(1..raw.len().checked_sub(1)?)?;
    Some(unescape_css(body).into_owned().into_boxed_str())
}

fn bounded_f32(value: f64, min: f64, max: f64, is_math: bool) -> Option<f32> {
    let value = bounded(value, min, max, is_math)? as f32;
    value.is_finite().then_some(value)
}

fn next_of<'a>(input: &mut Input<'a>, kinds: &[ComponentKind]) -> Option<Component<'a>> {
    let component = input.next_component()?;
    kinds.contains(&component.kind()).then_some(component)
}

pub(super) fn next_ident<'a>(input: &mut Input<'a>) -> Option<Cow<'a, str>> {
    let component = next_of(input, &[ComponentKind::Ident])?;
    Some(unescape_css(component.text()))
}

/// Axis alias table for the current writing mode.
fn axis_table(
    horizontal: &'static [(&'static str, &'static str)],
    vertical: &'static [(&'static str, &'static str)],
    ctx: &ExtCtx<'_>,
) -> &'static [(&'static str, &'static str)] {
    if matches!(ctx.writing_mode, WritingMode::HorizontalTb) {
        horizontal
    } else {
        vertical
    }
}

fn alias_lookup(table: &[(&'static str, &'static str)], ident: &str) -> Option<&'static str> {
    let (_, computed) = table
        .iter()
        .find(|(input, _)| crate::ascii::eq_ci(input, ident))?;
    Some(*computed)
}

/// How `parse_flag_set` serializes its matched flags.
#[derive(Clone, Copy)]
pub(super) enum FlagOutput {
    /// Space-separated keywords, collapsing one flag to a keyword.
    SpaceList,
    /// Space-separated keyword list, even for one flag.
    List,
    /// Order-preserving formatter for a custom keyword serializer.
    Ordered(fn(&[u8]) -> &'static str),
    /// Bitmask formatter for a custom keyword serializer.
    Bits(fn(u32) -> ExtValue),
}

/// One keyword flag set: names in emission order, first-token singles,
/// exclusive groups, required and kept bits, and its output shape.
pub struct FlagSpec {
    names: &'static [&'static str],
    singles: &'static [&'static str],
    groups: &'static [u32],
    required: u32,
    keep: u32,
    output: FlagOutput,
}

impl FlagSpec {
    pub(super) const fn new(names: &'static [&'static str], output: FlagOutput) -> Self {
        Self {
            names,
            singles: &[],
            groups: &[],
            required: u32::MAX,
            keep: u32::MAX,
            output,
        }
    }
    pub(super) const fn singles(mut self, singles: &'static [&'static str]) -> Self {
        self.singles = singles;
        self
    }
    pub(super) const fn groups(mut self, groups: &'static [u32]) -> Self {
        self.groups = groups;
        self
    }
    pub(super) const fn required(mut self, required: u32) -> Self {
        self.required = required;
        self
    }
    pub(super) const fn keep(mut self, keep: u32) -> Self {
        self.keep = keep;
        self
    }
}

/// Parse a keyword flag set, rejecting duplicates and broken exclusion groups.
#[inline(never)]
fn parse_flag_set(spec: &FlagSpec, input: &mut Input<'_>) -> Option<ExtValue> {
    let ordered = matches!(spec.output, FlagOutput::Ordered(_));
    let mut bits = 0u32;
    let mut order = [0u8; 32];
    let mut order_len = 0usize;
    let mut first = true;
    while let Some(component) = input.peek() {
        if component.kind() != ComponentKind::Ident {
            break;
        }
        let ident = unescape_css(component.text());
        if first {
            if let Some(name) = spec
                .singles
                .iter()
                .copied()
                .find(|&name| crate::ascii::eq_ci(name, &ident))
            {
                input.next_component()?;
                return Some(ExtValue::Keyword(name));
            }
            first = false;
        }
        let Some(index) = spec
            .names
            .iter()
            .position(|&name| crate::ascii::eq_ci(name, &ident))
        else {
            break;
        };
        let bit = 1u32 << index;
        if bits & bit != 0 {
            return None;
        }
        bits |= bit;
        if ordered {
            *order.get_mut(order_len)? = index as u8;
            order_len += 1;
        }
        input.next_component()?;
    }
    if bits & spec.required == 0
        || spec
            .groups
            .iter()
            .any(|&group| (bits & group).count_ones() > 1)
    {
        return None;
    }
    match spec.output {
        FlagOutput::Ordered(finish) => Some(ExtValue::Keyword(finish(order.get(..order_len)?))),
        FlagOutput::Bits(finish) => Some(finish(bits)),
        FlagOutput::SpaceList => Some(super::space_list(flag_items(spec, bits))),
        FlagOutput::List => Some(ExtValue::List {
            sep: Sep::Space,
            items: flag_items(spec, bits).into_boxed_slice(),
        }),
    }
}

/// Matched flags in declaration order.
fn flag_items(spec: &FlagSpec, bits: u32) -> Vec<ExtValue> {
    spec.names
        .iter()
        .enumerate()
        .filter(|&(i, _)| bits & spec.keep & (1 << i) != 0)
        .map(|(_, &name)| ExtValue::Keyword(name))
        .collect()
}

/// Bounded computed <number> from a clamped raw value.
fn number_value(raw: f64, min: f32, max: f32, is_math: bool) -> Option<ExtValue> {
    let value = bounded_f32(raw, f64::from(min), f64::from(max), is_math)?;
    Some(ExtValue::Number(value))
}

/// Computed px <length> from one component's text.
fn length_value(text: &str, min: f32, is_math: bool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let CalcLength::Px(px) = parse_length_or_pct_tree(text, ctx.eval, ctx.limits)? else {
        return None;
    };
    let px = bounded_f32(f64::from(px), f64::from(min), f64::INFINITY, is_math)?;
    Some(ExtValue::Px(px))
}

/// Computed <length-percentage>; `Err` carries a node that needs the pool.
fn length_pct_value(
    text: &str,
    min: f32,
    is_math: bool,
    ctx: &ExtCtx<'_>,
) -> Option<Result<LengthPct, CalcNode>> {
    let value = match parse_length_or_pct_tree(text, ctx.eval, ctx.limits)? {
        CalcLength::Px(px) => LengthPct::Px(bounded_f32(
            f64::from(px),
            f64::from(min),
            f64::INFINITY,
            is_math,
        )?),
        CalcLength::Pct(pct) => LengthPct::Pct(bounded_f32(
            f64::from(pct),
            f64::from(min),
            f64::INFINITY,
            is_math,
        )?),
        CalcLength::Calc { px, pct } => {
            if !px.is_finite() || !pct.is_finite() {
                return None;
            }
            LengthPct::Calc { px, pct }
        }
        CalcLength::Expr(node) => return Some(Err(node)),
    };
    Some(Ok(value))
}

/// Intern a calc node that `length_pct_value` left for the pool.
fn intern_length_pct(node: CalcNode, min: f32, pool: &mut StylePool) -> ExtValue {
    let node = if min == 0.0 {
        node.non_negative()
    } else {
        node
    };
    ExtValue::LengthPct(LengthPct::Expr(pool.intern_calc_expr(node)))
}

#[inline(never)]
fn parse_number<'a>(
    min: f32,
    max: f32,
    input: &mut Input<'a>,
    ctx: &ExtCtx<'_>,
) -> Option<Option<ExtValue>> {
    let component = input.next_component()?;
    let (value, is_math) = match component.kind() {
        ComponentKind::Number => {
            let raw = f64::from(component.number());
            (raw.clamp(f64::from(f32::MIN), f64::from(f32::MAX)), false)
        }
        ComponentKind::Function => (eval_number(component.text(), ctx.eval, ctx.limits)?, true),
        _ => return None,
    };
    Some(number_value(value, min, max, is_math))
}

#[inline(never)]
fn parse_length<'a>(min: f32, input: &mut Input<'a>, ctx: &ExtCtx<'_>) -> Option<Option<ExtValue>> {
    let component = next_of(
        input,
        &[
            ComponentKind::Dimension,
            ComponentKind::Number,
            ComponentKind::Function,
        ],
    )?;
    let is_math = component.kind() == ComponentKind::Function;
    Some(length_value(component.text(), min, is_math, ctx))
}

#[inline(never)]
fn parse_length_pct<'a>(
    min: f32,
    input: &mut Input<'a>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<Option<ExtValue>> {
    let component = next_of(
        input,
        &[
            ComponentKind::Dimension,
            ComponentKind::Number,
            ComponentKind::Percentage,
            ComponentKind::Function,
        ],
    )?;
    let is_math = component.kind() == ComponentKind::Function;
    let parsed = length_pct_value(component.text(), min, is_math, ctx)?;
    let value = match parsed {
        Ok(value) => ExtValue::LengthPct(value),
        Err(node) => intern_length_pct(node, min, pool),
    };
    Some(Some(value))
}

#[inline(never)]
fn parse_seq<'a>(
    sep: Sep,
    items: &'static [Syntax],
    input: &mut Input<'a>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> Option<Option<ExtValue>> {
    let mut values = Vec::new();
    for item in items.iter() {
        let before_sep = input.save();
        if !values.is_empty() && !consume_sep(input, sep) {
            return None;
        }
        match parse_node(item, input, pool, ctx, depth + 1) {
            Some(Some(value)) => values.push(value),
            other => {
                input.restore(before_sep);
                other.as_ref()?;
            }
        }
    }
    Some(Some(ExtValue::List {
        sep,
        items: values.into_boxed_slice(),
    }))
}

#[inline(never)]
fn parse_any_order<'a>(
    alternatives: &'static [Syntax],
    input: &mut Input<'a>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> Option<Option<ExtValue>> {
    let mut used = vec![false; alternatives.len()];
    let mut values: Vec<Option<ExtValue>> = vec![None; alternatives.len()];
    let mut count = 0usize;
    loop {
        let mark = input.save();
        if input.peek().is_none() {
            break;
        }
        let mut matched = false;
        for (index, alternative) in alternatives.iter().enumerate() {
            if used[index] {
                continue;
            }
            input.restore(mark);
            match parse_node(alternative, input, pool, ctx, depth + 1) {
                Some(Some(value)) if input.save() != mark => {
                    used[index] = true;
                    values[index] = Some(value);
                    count += 1;
                    matched = true;
                    break;
                }
                _ => {}
            }
        }
        if !matched {
            input.restore(mark);
            break;
        }
    }
    if count == 0 {
        return None;
    }
    let items = values.into_iter().flatten().collect::<Vec<_>>();
    Some(Some(ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    }))
}

#[inline(never)]
fn parse_repeat<'a>(
    item: &'static Syntax,
    sep: Sep,
    bounds: (usize, usize),
    input: &mut Input<'a>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> Option<Option<ExtValue>> {
    let (min, max) = bounds;
    let mut values = Vec::new();
    while values.len() < max {
        let before_sep = input.save();
        if !values.is_empty() && !consume_sep(input, sep) {
            break;
        }
        let before_item = input.save();
        match parse_node(item, input, pool, ctx, depth + 1) {
            Some(Some(value)) if input.save() != before_item => values.push(value),
            _ => {
                input.restore(before_sep);
                break;
            }
        }
    }
    if values.len() < min {
        return None;
    }
    Some(Some(ExtValue::List {
        sep,
        items: values.into_boxed_slice(),
    }))
}

#[inline(never)]
fn parse_func<'a>(
    name: &'static str,
    args: &'static Syntax,
    input: &mut Input<'a>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> Option<Option<ExtValue>> {
    let component = next_of(input, &[ComponentKind::Function])?;
    let actual = unescape_css(component.name());
    if !crate::ascii::eq_ci(&actual, name) {
        return None;
    }
    let mut inner = input.enter(component)?;
    let value = parse_node(args, &mut inner, pool, ctx, depth + 1)??;
    if inner.peek().is_some() {
        return None;
    }
    Some(Some(ExtValue::Func {
        name,
        args: Box::new(value),
    }))
}

type NodeResult = Option<Option<ExtValue>>;

#[inline(never)]
fn parse_keywords(table: &'static [&'static str], input: &mut Input<'_>) -> NodeResult {
    let ident = next_ident(input)?;
    Some(Some(ExtValue::Keyword(find_ci(table, &ident)?)))
}

#[inline(never)]
fn parse_alias(
    table: &'static [(&'static str, &'static str)],
    input: &mut Input<'_>,
) -> NodeResult {
    let ident = next_ident(input)?;
    Some(Some(ExtValue::Keyword(alias_lookup(table, &ident)?)))
}

/// Bounded computed <integer> from a raw value.
fn integer_value(value: f64, min: i32, max: i32, is_math: bool) -> Option<ExtValue> {
    let value = bounded(value, f64::from(min), f64::from(max), is_math)? as i32;
    Some(ExtValue::Integer(value))
}

/// Bounded computed <percentage> from a raw value.
fn percent_value(value: f64, min: f32, is_math: bool) -> Option<ExtValue> {
    let value = bounded_f32(value, f64::from(min), f64::INFINITY, is_math)?;
    Some(ExtValue::Percent(value))
}

/// Computed <time> in seconds from one component's text.
fn time_value(text: &str, min: f32, is_math: bool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let seconds = eval_time(text, ctx.eval, ctx.limits)?;
    let seconds = bounded(f64::from(seconds), f64::from(min), f64::INFINITY, is_math)? as f32;
    Some(ExtValue::Time(seconds))
}

#[inline(never)]
fn parse_integer(min: i32, max: i32, input: &mut Input<'_>, ctx: &ExtCtx<'_>) -> NodeResult {
    let component = input.next_component()?;
    let (value, is_math) = match component.kind() {
        ComponentKind::Number if component.is_int() => {
            (f64::from(component.text().parse::<i32>().ok()?), false)
        }
        ComponentKind::Function => {
            let value = eval_number(component.text(), ctx.eval, ctx.limits)?;
            let clamped = value.min(f64::from(f32::MAX)).max(f64::from(f32::MIN));
            ((clamped + 0.5).floor(), true)
        }
        _ => return None,
    };
    Some(integer_value(value, min, max, is_math))
}

#[inline(never)]
fn parse_percent(min: f32, input: &mut Input<'_>, ctx: &ExtCtx<'_>) -> NodeResult {
    let component = input.next_component()?;
    let (value, is_math) = match component.kind() {
        ComponentKind::Percentage => (f64::from(component.number()), false),
        ComponentKind::Function => {
            match parse_length_or_pct_tree(component.text(), ctx.eval, ctx.limits)? {
                CalcLength::Pct(pct) => (f64::from(pct), true),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(percent_value(value, min, is_math))
}

#[inline(never)]
fn parse_angle(input: &mut Input<'_>, ctx: &ExtCtx<'_>) -> NodeResult {
    let component = next_of(input, &[ComponentKind::Dimension, ComponentKind::Function])?;
    let degrees = eval_angle(component.text(), ctx.eval, ctx.limits)? as f32;
    Some(Some(ExtValue::Angle(degrees)))
}

#[inline(never)]
fn parse_time(min: f32, input: &mut Input<'_>, ctx: &ExtCtx<'_>) -> NodeResult {
    let component = next_of(input, &[ComponentKind::Dimension, ComponentKind::Function])?;
    let is_math = component.kind() == ComponentKind::Function;
    Some(time_value(component.text(), min, is_math, ctx))
}

#[inline(never)]
fn parse_color(input: &mut Input<'_>, ctx: &ExtCtx<'_>) -> NodeResult {
    let component = next_of(
        input,
        &[
            ComponentKind::Ident,
            ComponentKind::Hash,
            ComponentKind::Function,
        ],
    )?;
    let color = parse_ext_color(component.text(), ctx.dark_mode, ctx.eval, ctx.limits)?;
    Some(Some(ExtValue::Color(color)))
}

#[inline(never)]
fn parse_image(input: &mut Input<'_>, ctx: &ExtCtx<'_>) -> NodeResult {
    let component = next_of(
        input,
        &[
            ComponentKind::Ident,
            ComponentKind::Url,
            ComponentKind::Function,
        ],
    )?;
    let images = parse_background_images(component.text(), ctx.eval, ctx.dark_mode, ctx.limits)?;
    if images.len() != 1 {
        return None;
    }
    Some(Some(ExtValue::Image(Box::new(images.into_iter().next()?))))
}

#[inline(never)]
fn parse_url(input: &mut Input<'_>) -> NodeResult {
    let component = next_of(input, &[ComponentKind::Url, ComponentKind::Function])?;
    Some(Some(ExtValue::Url(parse_url_text(component.text())?)))
}

#[inline(never)]
fn parse_str(input: &mut Input<'_>) -> NodeResult {
    let component = next_of(input, &[ComponentKind::String])?;
    Some(Some(ExtValue::Str(parse_string_text(component.text())?)))
}

#[inline(never)]
fn parse_ident(not: &'static [&'static str], input: &mut Input<'_>) -> NodeResult {
    let ident = next_ident(input)?;
    if is_reserved_ident(&ident) || crate::ascii::eq_ci_any(&ident, not) {
        return None;
    }
    Some(Some(ExtValue::Ident(ident.into_owned().into_boxed_str())))
}

#[inline(never)]
fn parse_one_of(
    alternatives: &'static [Syntax],
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> NodeResult {
    let mark = input.save();
    for alternative in alternatives.iter() {
        input.restore(mark);
        if let Some(result) = parse_node(alternative, input, pool, ctx, depth + 1) {
            return Some(result);
        }
    }
    input.restore(mark);
    None
}

#[inline(never)]
fn parse_opt(
    inner: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> NodeResult {
    let mark = input.save();
    let result = parse_node(inner, input, pool, ctx, depth + 1);
    if result.is_none() {
        input.restore(mark);
    }
    Some(result.flatten())
}

#[inline(never)]
fn parse_map(
    inner: &'static Syntax,
    rewrite: fn(ExtValue) -> Option<ExtValue>,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> NodeResult {
    let mark = input.save();
    match parse_node(inner, input, pool, ctx, depth + 1)? {
        Some(value) => match rewrite(value) {
            Some(value) => Some(Some(value)),
            None => {
                input.restore(mark);
                None
            }
        },
        None => Some(None),
    }
}

#[inline(never)]
fn parse_custom(
    custom: fn(&mut Input<'_>, &mut StylePool, &ExtCtx<'_>) -> Option<ExtValue>,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> NodeResult {
    let mark = input.save();
    match custom(input, pool, ctx) {
        Some(value) => Some(Some(value)),
        None => {
            input.restore(mark);
            None
        }
    }
}

fn parse_node(
    syntax: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> NodeResult {
    if depth > ctx.limits.max_nesting_depth || !input.charge() {
        return None;
    }
    match syntax {
        Syntax::Keywords(table) => parse_keywords(table, input),
        Syntax::Alias(table) => parse_alias(table, input),
        Syntax::AxisAliases {
            horizontal,
            vertical,
        } => parse_alias(axis_table(horizontal, vertical, ctx), input),
        Syntax::Integer { min, max } => parse_integer(*min, *max, input, ctx),
        Syntax::Number { min, max } => parse_number(*min, *max, input, ctx),
        Syntax::Percent { min } => parse_percent(*min, input, ctx),
        Syntax::Length { min } => parse_length(*min, input, ctx),
        Syntax::LengthPct { min } => parse_length_pct(*min, input, pool, ctx),
        Syntax::Angle => parse_angle(input, ctx),
        Syntax::Time { min } => parse_time(*min, input, ctx),
        Syntax::Color => parse_color(input, ctx),
        Syntax::Image => parse_image(input, ctx),
        Syntax::Url => parse_url(input),
        Syntax::Str => parse_str(input),
        Syntax::Ident { not } => parse_ident(not, input),
        Syntax::Seq(sep, items) => parse_seq(*sep, items, input, pool, ctx, depth),
        Syntax::AnyOrder(alternatives) => parse_any_order(alternatives, input, pool, ctx, depth),
        Syntax::OneOf(alternatives) => parse_one_of(alternatives, input, pool, ctx, depth),
        Syntax::Opt(inner) => parse_opt(inner, input, pool, ctx, depth),
        Syntax::Repeat {
            item,
            sep,
            min,
            max,
        } => parse_repeat(item, *sep, (*min, *max), input, pool, ctx, depth),
        Syntax::Pair(item) => parse_pair(item, false, input, pool, ctx, depth),
        Syntax::PairDedup(item) => parse_pair(item, true, input, pool, ctx, depth),
        Syntax::Func(name, args) => parse_func(name, args, input, pool, ctx, depth),
        Syntax::Map(inner, rewrite) => parse_map(inner, *rewrite, input, pool, ctx, depth),
        Syntax::FlagSet(spec) => parse_flag_set(spec, input).map(Some),
        Syntax::Custom(custom) => parse_custom(*custom, input, pool, ctx),
    }
}

/// Parse one syntax node from an existing cursor, for Custom combinators.
pub fn parse_part(
    syntax: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_node(syntax, input, pool, ctx, 0)?
}

/// Signature of one custom syntax parser.
pub(super) type Parser = fn(&mut Input<'_>, &mut StylePool, &ExtCtx<'_>) -> Option<ExtValue>;

/// Parse one syntax node, leaving the cursor untouched when it does not match.
pub(super) fn try_part(
    syntax: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mark = input.save();
    match parse_part(syntax, input, pool, ctx) {
        Some(value) => Some(value),
        None => {
            input.restore(mark);
            None
        }
    }
}

/// Parse one syntax node and keep its keyword name.
pub(super) fn keyword_part(
    syntax: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<&'static str> {
    match try_part(syntax, input, pool, ctx)? {
        ExtValue::Keyword(word) => Some(word),
        _ => None,
    }
}

/// Parse one <length-percentage> as a computed length percentage.
pub(super) fn length_pct_part(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<LengthPct> {
    match try_part(&super::LENGTH_PCT, input, pool, ctx)? {
        ExtValue::LengthPct(value) => Some(value),
        _ => None,
    }
}

/// Consume the next identifier when it equals `word`, ignoring case.
pub(super) fn take_keyword(input: &mut Input<'_>, word: &str) -> bool {
    let mark = input.save();
    match next_ident(input) {
        Some(ident) if crate::ascii::eq_ci(&ident, word) => true,
        _ => {
            input.restore(mark);
            false
        }
    }
}

/// First entry of a keyword table equal to `name`, ignoring ASCII case.
pub(super) fn find_ci(table: &[&'static str], name: &str) -> Option<&'static str> {
    table
        .iter()
        .copied()
        .find(|entry| crate::ascii::eq_ci(entry, name))
}

/// Clamp a <number> or <percentage> to the [0, 1] range.
pub(super) fn clamp_unit(value: ExtValue) -> Option<ExtValue> {
    let number = match value {
        ExtValue::Number(number) => number,
        ExtValue::Percent(percent) => percent / 100.0,
        _ => return None,
    };
    Some(ExtValue::Number(number.clamp(0.0, 1.0)))
}

/// Two items collapsed to one when the second equals the first.
pub(super) fn pair_dedup(first: ExtValue, second: Option<ExtValue>) -> ExtValue {
    match second {
        Some(second) if second != first => super::space_list(vec![first, second]),
        _ => first,
    }
}

/// Comma-separated list of one to `max` items.
pub(super) const fn comma_repeat(item: &'static Syntax, max: usize) -> Syntax {
    Syntax::Repeat {
        item,
        sep: Sep::Comma,
        min: 1,
        max,
    }
}

/// Space-separated list of one to `max` items.
pub(super) const fn space_repeat(item: &'static Syntax, max: usize) -> Syntax {
    Syntax::Repeat {
        item,
        sep: Sep::Space,
        min: 1,
        max,
    }
}

fn comma_follows(input: &mut Input<'_>) -> bool {
    if input.peek().map(|c| c.kind()) != Some(ComponentKind::Delim(',')) {
        return false;
    }
    input.next_component().is_some()
}

/// Comma-separated list of one to `max` items, optionally collapsing one item.
#[inline(never)]
pub(super) fn parse_comma_list(
    item: Parser,
    max: usize,
    collapse: bool,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mut items = Vec::new();
    loop {
        if items.len() >= max {
            return None;
        }
        items.push(item(input, pool, ctx)?);
        if !comma_follows(input) {
            break;
        }
    }
    if collapse && items.len() == 1 {
        return items.pop();
    }
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: items.into_boxed_slice(),
    })
}

/// One side of a <position>: left and top are start, right and bottom end.
#[derive(Clone, Copy)]
pub(super) enum Side {
    Start,
    End,
}

/// One component of a <position> or <transform-origin>.
#[derive(Clone, Copy)]
pub(super) enum PosPart {
    Center,
    Length(LengthPct),
    Side(Side, Option<LengthPct>),
}

static POS_CENTER: Syntax = Syntax::Keywords(&["center"]);
static POS_X_SIDE: Syntax = Syntax::Keywords(&["left", "right"]);
static POS_Y_SIDE: Syntax = Syntax::Keywords(&["top", "bottom"]);

fn side_of(keyword: &str) -> Side {
    if keyword == "left" || keyword == "top" {
        Side::Start
    } else {
        Side::End
    }
}

/// The side keyword syntax of one axis.
fn side_syntax(horizontal: bool) -> &'static Syntax {
    if horizontal {
        &POS_X_SIDE
    } else {
        &POS_Y_SIDE
    }
}

/// One side keyword with an optional offset when `allow_offset` is set.
pub(super) fn parse_side(
    horizontal: bool,
    allow_offset: bool,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<PosPart> {
    let word = keyword_part(side_syntax(horizontal), input, pool, ctx)?;
    let offset = if allow_offset {
        length_pct_part(input, pool, ctx)
    } else {
        None
    };
    Some(PosPart::Side(side_of(word), offset))
}

/// One position or origin component; `allow_offset` reads a side offset.
#[inline(never)]
pub(super) fn parse_pos_part(
    horizontal: bool,
    allow_offset: bool,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<PosPart> {
    if keyword_part(&POS_CENTER, input, pool, ctx).is_some() {
        return Some(PosPart::Center);
    }
    if let Some(value) = length_pct_part(input, pool, ctx) {
        return Some(PosPart::Length(value));
    }
    parse_side(horizontal, allow_offset, input, pool, ctx)
}

#[inline(never)]
fn center_first(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> (PosPart, PosPart) {
    if let Some(y) = parse_pos_part(false, true, input, pool, ctx) {
        return (PosPart::Center, y);
    }
    let x = parse_pos_part(true, true, input, pool, ctx).unwrap_or(PosPart::Center);
    (x, PosPart::Center)
}

#[inline(never)]
fn side_first(
    side: Side,
    offset: Option<LengthPct>,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> (PosPart, PosPart) {
    if keyword_part(&POS_CENTER, input, pool, ctx).is_some() {
        return (PosPart::Side(side, offset), PosPart::Center);
    }
    if let Some(y_word) = keyword_part(&POS_Y_SIDE, input, pool, ctx) {
        let y_offset = length_pct_part(input, pool, ctx);
        let y = PosPart::Side(side_of(y_word), y_offset);
        return (PosPart::Side(side, offset), y);
    }
    let y = offset.map_or(PosPart::Center, PosPart::Length);
    (PosPart::Side(side, None), y)
}

#[inline(never)]
fn length_first(
    value: LengthPct,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> (PosPart, PosPart) {
    if let Some(y_word) = keyword_part(&POS_Y_SIDE, input, pool, ctx) {
        let y = PosPart::Side(side_of(y_word), None);
        return (PosPart::Length(value), y);
    }
    if let Some(y_value) = length_pct_part(input, pool, ctx) {
        return (PosPart::Length(value), PosPart::Length(y_value));
    }
    let _ = keyword_part(&POS_CENTER, input, pool, ctx);
    (PosPart::Length(value), PosPart::Center)
}

#[inline(never)]
fn y_keyword_first(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(PosPart, PosPart)> {
    let y_word = keyword_part(&POS_Y_SIDE, input, pool, ctx)?;
    let mark = input.save();
    if let Some((y_offset, x)) = x_after_y_keyword(input, pool, ctx) {
        return Some((x, PosPart::Side(side_of(y_word), y_offset)));
    }
    input.restore(mark);
    Some((PosPart::Center, PosPart::Side(side_of(y_word), None)))
}

#[inline(never)]
fn x_after_y_keyword(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(Option<LengthPct>, PosPart)> {
    let y_offset = length_pct_part(input, pool, ctx);
    if let Some(x_word) = keyword_part(&POS_X_SIDE, input, pool, ctx) {
        let x_offset = length_pct_part(input, pool, ctx);
        let x = PosPart::Side(side_of(x_word), x_offset);
        return Some((y_offset, x));
    }
    keyword_part(&POS_CENTER, input, pool, ctx)?;
    Some((y_offset, PosPart::Center))
}

fn has_offset(part: PosPart) -> bool {
    matches!(part, PosPart::Side(_, Some(_)))
}

/// Two-component <position>, rejecting a lone side offset (three-value part).
#[inline(never)]
pub(super) fn parse_pos_pair(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<(PosPart, PosPart)> {
    let (x, y) = match parse_pos_part(true, true, input, pool, ctx) {
        Some(PosPart::Center) => center_first(input, pool, ctx),
        Some(PosPart::Side(side, offset)) => side_first(side, offset, input, pool, ctx),
        Some(PosPart::Length(value)) => length_first(value, input, pool, ctx),
        None => y_keyword_first(input, pool, ctx)?,
    };
    if has_offset(x) != has_offset(y) {
        return None;
    }
    Some((x, y))
}

#[inline(never)]
fn parse_pair<'a>(
    item: &'static Syntax,
    dedup: bool,
    input: &mut Input<'a>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> Option<Option<ExtValue>> {
    let first = parse_node(item, input, pool, ctx, depth + 1)??;
    let mark = input.save();
    let second = match parse_node(item, input, pool, ctx, depth + 1) {
        Some(Some(value)) if input.save() != mark => Some(value),
        _ => {
            input.restore(mark);
            None
        }
    };
    let value = if dedup {
        pair_dedup(first, second)
    } else {
        match second {
            Some(second) => super::space_list(vec![first, second]),
            None => first,
        }
    };
    Some(Some(value))
}

fn unclosed_stack(tokens: &[Token]) -> Vec<u8> {
    let mut stack: Vec<u8> = Vec::new();
    for token in tokens {
        match token.kind {
            TokenKind::Function | TokenKind::LParen => stack.push(b')'),
            TokenKind::LBracket => stack.push(b']'),
            TokenKind::LBrace => stack.push(b'}'),
            TokenKind::RParen if stack.last() == Some(&b')') => {
                stack.pop();
            }
            TokenKind::RBracket if stack.last() == Some(&b']') => {
                stack.pop();
            }
            TokenKind::RBrace if stack.last() == Some(&b'}') => {
                stack.pop();
            }
            _ => {}
        }
    }
    stack
}

fn close_text(text: &str, stack: &[u8]) -> String {
    let mut closed = String::with_capacity(text.len() + stack.len());
    closed.push_str(text);
    for closer in stack.iter().rev() {
        closed.push(*closer as char);
    }
    closed
}

/// One whitespace-free component value, classified without tokenizing.
struct Bare<'a> {
    text: &'a str,
    kind: ComponentKind,
    number: f32,
    is_int: bool,
}

/// Outcome of the tokenizer-free path for one bare component value.
pub(super) enum BareParse {
    Value(ExtValue),
    NoMatch,
    Bail,
}

/// Length of the ASCII identifier token at `at` when it spans to the end.
fn bare_ident_len(bytes: &[u8], at: usize) -> Option<usize> {
    let start = |byte: u8| byte.is_ascii_alphabetic() || byte == b'_';
    let first = *bytes.get(at)?;
    let opens = start(first)
        || (first == b'-' && bytes.get(at + 1).is_some_and(|&n| start(n) || n == b'-'));
    if !opens {
        return None;
    }
    let rest = bytes.get(at..)?;
    let len = rest
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        .count();
    (at + len == bytes.len()).then_some(len)
}

/// Classify a numeric token that runs to the end of the text.
fn bare_number<'a>(text: &'a str, bytes: &[u8], start: usize) -> Option<Bare<'a>> {
    let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    let skip_digits = |mut pos: usize| {
        while digit(pos) {
            pos += 1;
        }
        pos
    };
    let mut pos = skip_digits(start);
    let mut is_int = true;
    if bytes.get(pos) == Some(&b'.') && digit(pos + 1) {
        is_int = false;
        pos = skip_digits(pos + 1);
    }
    if matches!(bytes.get(pos), Some(b'e' | b'E')) {
        let end = pos + 1 + usize::from(matches!(bytes.get(pos + 1), Some(b'+' | b'-')));
        if digit(end) {
            is_int = false;
            pos = skip_digits(end);
        }
    }
    let number = crate::ascii::parse_css_f32(text.get(..pos)?)?;
    let kind = match bytes.get(pos) {
        None => ComponentKind::Number,
        Some(b'%') if pos + 1 == bytes.len() => ComponentKind::Percentage,
        Some(_) if bare_ident_len(bytes, pos).is_some() => ComponentKind::Dimension,
        _ => return None,
    };
    Some(Bare {
        text,
        kind,
        number,
        is_int,
    })
}

/// Classify whitespace-free text as one simple component, or refuse it.
fn bare_component(text: &str) -> Option<Bare<'_>> {
    let bytes = text.as_bytes();
    let start = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    if digit(start) || (bytes.get(start) == Some(&b'.') && digit(start + 1)) {
        return bare_number(text, bytes, start);
    }
    bare_ident_len(bytes, 0)?;
    Some(Bare {
        text,
        kind: ComponentKind::Ident,
        number: 0.0,
        is_int: false,
    })
}

fn bare_literal(value: Option<ExtValue>) -> BareParse {
    match value {
        Some(value) => BareParse::Value(value),
        None => BareParse::NoMatch,
    }
}

/// Match one identifier-only syntax against a bare ident.
fn bare_keyword(
    ident: Option<&str>,
    lookup: impl FnOnce(&str) -> Option<&'static str>,
) -> BareParse {
    match ident {
        Some(name) => bare_literal(lookup(name).map(ExtValue::Keyword)),
        None => BareParse::NoMatch,
    }
}

/// Match a flag set against one bare ident; multi-flag values need the tokenizer.
fn bare_flag_set(spec: &FlagSpec, ident: Option<&str>) -> BareParse {
    let Some(name) = ident else {
        return BareParse::NoMatch;
    };
    if let Some(single) = spec
        .singles
        .iter()
        .copied()
        .find(|&w| crate::ascii::eq_ci(w, name))
    {
        return BareParse::Value(ExtValue::Keyword(single));
    }
    if spec.names.iter().any(|&w| crate::ascii::eq_ci(w, name)) {
        return BareParse::Bail;
    }
    BareParse::NoMatch
}

/// Match one syntax node against a bare component without tokenizing.
fn fast_parse(syntax: &'static Syntax, bare: &Bare<'_>, ctx: &ExtCtx<'_>, depth: u16) -> BareParse {
    if depth > ctx.limits.max_nesting_depth {
        return BareParse::Bail;
    }
    let ident = match bare.kind {
        ComponentKind::Ident => Some(bare.text),
        _ => None,
    };
    match syntax {
        Syntax::Keywords(table) => bare_keyword(ident, |name| find_ci(table, name)),
        Syntax::Alias(table) => bare_keyword(ident, |name| alias_lookup(table, name)),
        Syntax::AxisAliases {
            horizontal,
            vertical,
        } => bare_keyword(ident, |name| {
            alias_lookup(axis_table(horizontal, vertical, ctx), name)
        }),
        Syntax::Ident { not } => bare_literal(
            ident
                .filter(|name| !is_reserved_ident(name) && !crate::ascii::eq_ci_any(name, not))
                .map(|name| ExtValue::Ident(name.into())),
        ),
        Syntax::FlagSet(spec) => bare_flag_set(spec, ident),
        Syntax::Color => bare_literal(
            ident
                .and_then(|name| parse_ext_color(name, ctx.dark_mode, ctx.eval, ctx.limits))
                .map(ExtValue::Color),
        ),
        Syntax::Number { min, max } if bare.kind == ComponentKind::Number => {
            let raw = f64::from(bare.number).clamp(f64::from(f32::MIN), f64::from(f32::MAX));
            bare_literal(number_value(raw, *min, *max, false))
        }
        Syntax::Integer { min, max } if bare.kind == ComponentKind::Number && bare.is_int => {
            let value = bare.text.parse::<i32>().ok().map(f64::from);
            bare_literal(value.and_then(|value| integer_value(value, *min, *max, false)))
        }
        Syntax::Percent { min } if bare.kind == ComponentKind::Percentage => {
            bare_literal(percent_value(f64::from(bare.number), *min, false))
        }
        Syntax::Length { min }
            if matches!(bare.kind, ComponentKind::Dimension | ComponentKind::Number) =>
        {
            bare_literal(length_value(bare.text, *min, false, ctx))
        }
        Syntax::LengthPct { min } if bare.kind != ComponentKind::Ident => {
            match length_pct_value(bare.text, *min, false, ctx) {
                Some(Ok(value)) => BareParse::Value(ExtValue::LengthPct(value)),
                Some(Err(_)) => BareParse::Bail,
                None => BareParse::NoMatch,
            }
        }
        Syntax::Angle if bare.kind == ComponentKind::Dimension => bare_literal(
            eval_angle(bare.text, ctx.eval, ctx.limits).map(|deg| ExtValue::Angle(deg as f32)),
        ),
        Syntax::Time { min } if bare.kind == ComponentKind::Dimension => {
            bare_literal(time_value(bare.text, *min, false, ctx))
        }
        Syntax::OneOf(alternatives) => alternatives
            .iter()
            .map(|alternative| fast_parse(alternative, bare, ctx, depth + 1))
            .find(|parsed| !matches!(parsed, BareParse::NoMatch))
            .unwrap_or(BareParse::NoMatch),
        Syntax::Map(inner, rewrite) => match fast_parse(inner, bare, ctx, depth + 1) {
            BareParse::Value(value) => match rewrite(value) {
                Some(value) => BareParse::Value(value),
                None => BareParse::NoMatch,
            },
            other => other,
        },
        _ => BareParse::Bail,
    }
}

/// Tokenizer-free parse of one bare component value.
pub(super) fn parse_bare(syntax: &'static Syntax, text: &str, ctx: &ExtCtx<'_>) -> BareParse {
    if ctx.limits.max_tokens == 0 {
        return BareParse::Bail;
    }
    let Some(bare) = bare_component(text.trim_ascii()) else {
        return BareParse::Bail;
    };
    fast_parse(syntax, &bare, ctx, 0)
}

/// Parse `text` completely against `syntax`.
pub fn parse(
    syntax: &'static Syntax,
    text: &str,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    match parse_bare(syntax, text, ctx) {
        BareParse::Value(value) => return Some(value),
        BareParse::NoMatch => return None,
        BareParse::Bail => {}
    }
    let tokens = tokenize_buf(text, ctx.limits)?;
    let stack = unclosed_stack(&tokens);
    let closed = if stack.is_empty() {
        None
    } else {
        Some(close_text(text, &stack))
    };
    let mut input = match closed.as_deref() {
        None => Input::from_tokens(text, tokens, ctx.limits),
        Some(closed) => Input::new(closed, ctx.limits)?,
    };
    let value = parse_node(syntax, &mut input, pool, ctx, 0)??;
    if input.peek().is_some() {
        return None;
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::values::calc::EvalContext;

    fn parse_value(syntax: &'static Syntax, text: &str) -> Option<ExtValue> {
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: WritingMode::HorizontalTb,
        };
        let mut pool = StylePool::new();
        parse(syntax, text, &mut pool, &ctx)
    }

    #[test]
    fn integer_calc_rounds_like_stylo() {
        let syntax = Box::leak(Box::new(Syntax::Integer { min: -10, max: 10 }));
        assert_eq!(
            parse_value(syntax, "calc(-2.5)"),
            Some(ExtValue::Integer(-2))
        );
        assert_eq!(
            parse_value(syntax, "calc(-3.6)"),
            Some(ExtValue::Integer(-4))
        );
        assert_eq!(parse_value(syntax, "calc(2.5)"), Some(ExtValue::Integer(3)));
    }

    #[test]
    fn unclosed_function_closes_at_end() {
        let inner = Box::leak(Box::new(Syntax::Length { min: 0.0 }));
        let func = Box::leak(Box::new(Syntax::Func("foo", inner)));
        assert_eq!(
            parse_value(func, "foo(10px"),
            Some(ExtValue::Func {
                name: "foo",
                args: Box::new(ExtValue::Px(10.0)),
            })
        );
        assert_eq!(parse_value(inner, "calc(10px"), Some(ExtValue::Px(10.0)));
    }

    #[test]
    fn finite_literal_over_f32_is_clamped() {
        let syntax = Box::leak(Box::new(Syntax::Number {
            min: 0.0,
            max: f32::MAX,
        }));
        assert_eq!(
            parse_value(syntax, "1e40"),
            Some(ExtValue::Number(f32::MAX))
        );
        assert_eq!(parse_value(syntax, "-1e40"), None);
        let bounded = Box::leak(Box::new(Syntax::Number { min: 0.0, max: 1.0 }));
        assert_eq!(parse_value(bounded, "1e40"), None);
    }

    #[test]
    fn axis_aliases_follow_writing_mode() {
        let syntax = Box::leak(Box::new(Syntax::AxisAliases {
            horizontal: &[("inline", "horizontal"), ("block", "vertical")],
            vertical: &[("inline", "vertical"), ("block", "horizontal")],
        }));
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let mut pool = StylePool::new();
        let h = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: WritingMode::HorizontalTb,
        };
        assert_eq!(
            parse(syntax, "inline", &mut pool, &h),
            Some(ExtValue::Keyword("horizontal"))
        );
        let v = ExtCtx {
            writing_mode: WritingMode::VerticalRl,
            ..h
        };
        assert_eq!(
            parse(syntax, "inline", &mut pool, &v),
            Some(ExtValue::Keyword("vertical"))
        );
    }
}
