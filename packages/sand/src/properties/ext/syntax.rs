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
use crate::syntax::tokenizer::{tokenize, unescape_css};
use crate::syntax::{Token, TokenKind};
use crate::values::calc::{
    eval_angle, eval_number, eval_time, parse_length_or_pct_tree, CalcLength, EvalContext,
};

use super::value::{ExtValue, Sep};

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
    Func(&'static str, &'static Syntax),
    Map(&'static Syntax, fn(ExtValue) -> Option<ExtValue>),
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

/// Cursor over the component values of one value text.
pub struct Input<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    limits: &'a StyleLimits,
    depth: u16,
    steps: Rc<Cell<usize>>,
}

impl<'a> Input<'a> {
    /// Tokenize `text` into a fresh cursor; refuses truncated input.
    pub fn new(text: &'a str, limits: &'a StyleLimits) -> Option<Self> {
        let (tokens, truncated) = tokenize(text, limits);
        if truncated {
            return None;
        }
        Some(Self {
            src: text,
            tokens,
            pos: 0,
            limits,
            depth: 0,
            steps: Rc::new(Cell::new(0)),
        })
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
        let (tokens, truncated) = tokenize(component.inner(), self.limits);
        if truncated {
            return None;
        }
        Some(Input {
            src: component.inner(),
            tokens,
            pos: 0,
            limits: self.limits,
            depth,
            steps: Rc::clone(&self.steps),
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
                match self.find_close(index) {
                    Some(close) => {
                        let close_span = self.tokens.get(close)?.span;
                        component.text = self.src.get(start..close_span.end as usize).unwrap_or("");
                        component.inner = self
                            .src
                            .get(span.end as usize..close_span.start as usize)
                            .unwrap_or("");
                        component.next = close + 1;
                    }
                    None => {
                        component.text = self.src.get(start..).unwrap_or("");
                        component.inner = self.src.get(span.end as usize..).unwrap_or("");
                        component.next = self.tokens.len();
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
        Some(value.clamp(min, max))
    } else if value < min || value > max {
        None
    } else {
        Some(value)
    }
}

pub(crate) fn is_reserved_ident(text: &str) -> bool {
    parse_css_wide(text).is_some() || text.eq_ignore_ascii_case("default")
}

fn parse_url_text(raw: &str) -> Option<Box<str>> {
    if !raw.get(..4)?.eq_ignore_ascii_case("url(") {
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

fn parse_node<'a>(
    syntax: &'static Syntax,
    input: &mut Input<'a>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    depth: u16,
) -> Option<Option<ExtValue>> {
    if depth > ctx.limits.max_nesting_depth || !input.charge() {
        return None;
    }
    match syntax {
        Syntax::Keywords(table) => {
            let component = input.next_component()?;
            if component.kind() != ComponentKind::Ident {
                return None;
            }
            let ident = unescape_css(component.text());
            let keyword = table
                .iter()
                .copied()
                .find(|k| k.eq_ignore_ascii_case(&ident))?;
            Some(Some(ExtValue::Keyword(keyword)))
        }
        Syntax::Alias(table) => {
            let component = input.next_component()?;
            if component.kind() != ComponentKind::Ident {
                return None;
            }
            let ident = unescape_css(component.text());
            let (_, computed) = table
                .iter()
                .find(|(input, _)| input.eq_ignore_ascii_case(&ident))?;
            Some(Some(ExtValue::Keyword(computed)))
        }
        Syntax::AxisAliases {
            horizontal,
            vertical,
        } => {
            let component = input.next_component()?;
            if component.kind() != ComponentKind::Ident {
                return None;
            }
            let ident = unescape_css(component.text());
            let table = if matches!(ctx.writing_mode, WritingMode::HorizontalTb) {
                *horizontal
            } else {
                *vertical
            };
            let (_, computed) = table
                .iter()
                .find(|(input, _)| input.eq_ignore_ascii_case(&ident))?;
            Some(Some(ExtValue::Keyword(computed)))
        }
        Syntax::Integer { min, max } => {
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
            let value = bounded(value, f64::from(*min), f64::from(*max), is_math)? as i32;
            Some(Some(ExtValue::Integer(value)))
        }
        Syntax::Number { min, max } => {
            let component = input.next_component()?;
            let (value, is_math) = match component.kind() {
                ComponentKind::Number => {
                    let raw = f64::from(component.number());
                    let value = if raw == f64::INFINITY {
                        f64::from(f32::MAX)
                    } else if raw == f64::NEG_INFINITY {
                        f64::from(f32::MIN)
                    } else {
                        raw
                    };
                    (value, false)
                }
                ComponentKind::Function => {
                    (eval_number(component.text(), ctx.eval, ctx.limits)?, true)
                }
                _ => return None,
            };
            let value = bounded(value, f64::from(*min), f64::from(*max), is_math)? as f32;
            if !value.is_finite() {
                return None;
            }
            Some(Some(ExtValue::Number(value)))
        }
        Syntax::Percent { min } => {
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
            let value = bounded(value, f64::from(*min), f64::INFINITY, is_math)? as f32;
            if !value.is_finite() {
                return None;
            }
            Some(Some(ExtValue::Percent(value)))
        }
        Syntax::Length { min } => {
            let component = input.next_component()?;
            if !matches!(
                component.kind(),
                ComponentKind::Dimension | ComponentKind::Number | ComponentKind::Function
            ) {
                return None;
            }
            let is_math = component.kind() == ComponentKind::Function;
            let CalcLength::Px(px) =
                parse_length_or_pct_tree(component.text(), ctx.eval, ctx.limits)?
            else {
                return None;
            };
            let px = bounded(f64::from(px), f64::from(*min), f64::INFINITY, is_math)? as f32;
            if !px.is_finite() {
                return None;
            }
            Some(Some(ExtValue::Px(px)))
        }
        Syntax::LengthPct { min } => {
            let component = input.next_component()?;
            if !matches!(
                component.kind(),
                ComponentKind::Dimension
                    | ComponentKind::Number
                    | ComponentKind::Percentage
                    | ComponentKind::Function
            ) {
                return None;
            }
            let is_math = component.kind() == ComponentKind::Function;
            let value = match parse_length_or_pct_tree(component.text(), ctx.eval, ctx.limits)? {
                CalcLength::Px(px) => {
                    let px =
                        bounded(f64::from(px), f64::from(*min), f64::INFINITY, is_math)? as f32;
                    if !px.is_finite() {
                        return None;
                    }
                    LengthPct::Px(px)
                }
                CalcLength::Pct(pct) => {
                    let pct =
                        bounded(f64::from(pct), f64::from(*min), f64::INFINITY, is_math)? as f32;
                    if !pct.is_finite() {
                        return None;
                    }
                    LengthPct::Pct(pct)
                }
                CalcLength::Calc { px, pct } => {
                    if !px.is_finite() || !pct.is_finite() {
                        return None;
                    }
                    LengthPct::Calc { px, pct }
                }
                CalcLength::Expr(node) => {
                    let node = if *min == 0.0 {
                        node.non_negative()
                    } else {
                        node
                    };
                    LengthPct::Expr(pool.intern_calc_expr(node))
                }
            };
            Some(Some(ExtValue::LengthPct(value)))
        }
        Syntax::Angle => {
            let component = input.next_component()?;
            if !matches!(
                component.kind(),
                ComponentKind::Dimension | ComponentKind::Function
            ) {
                return None;
            }
            let degrees = eval_angle(component.text(), ctx.eval, ctx.limits)? as f32;
            Some(Some(ExtValue::Angle(degrees)))
        }
        Syntax::Time { min } => {
            let component = input.next_component()?;
            if !matches!(
                component.kind(),
                ComponentKind::Dimension | ComponentKind::Function
            ) {
                return None;
            }
            let is_math = component.kind() == ComponentKind::Function;
            let seconds = eval_time(component.text(), ctx.eval, ctx.limits)?;
            let seconds =
                bounded(f64::from(seconds), f64::from(*min), f64::INFINITY, is_math)? as f32;
            Some(Some(ExtValue::Time(seconds)))
        }
        Syntax::Color => {
            let component = input.next_component()?;
            if !matches!(
                component.kind(),
                ComponentKind::Ident | ComponentKind::Hash | ComponentKind::Function
            ) {
                return None;
            }
            let color = parse_ext_color(component.text(), ctx.dark_mode, ctx.eval, ctx.limits)?;
            Some(Some(ExtValue::Color(color)))
        }
        Syntax::Image => {
            let component = input.next_component()?;
            if !matches!(
                component.kind(),
                ComponentKind::Ident | ComponentKind::Url | ComponentKind::Function
            ) {
                return None;
            }
            let images =
                parse_background_images(component.text(), ctx.eval, ctx.dark_mode, ctx.limits)?;
            if images.len() != 1 {
                return None;
            }
            Some(Some(ExtValue::Image(Box::new(images.into_iter().next()?))))
        }
        Syntax::Url => {
            let component = input.next_component()?;
            if !matches!(
                component.kind(),
                ComponentKind::Url | ComponentKind::Function
            ) {
                return None;
            }
            Some(Some(ExtValue::Url(parse_url_text(component.text())?)))
        }
        Syntax::Str => {
            let component = input.next_component()?;
            if component.kind() != ComponentKind::String {
                return None;
            }
            Some(Some(ExtValue::Str(parse_string_text(component.text())?)))
        }
        Syntax::Ident { not } => {
            let component = input.next_component()?;
            if component.kind() != ComponentKind::Ident {
                return None;
            }
            let ident = unescape_css(component.text());
            if is_reserved_ident(&ident) || not.iter().any(|name| name.eq_ignore_ascii_case(&ident))
            {
                return None;
            }
            Some(Some(ExtValue::Ident(ident.into_owned().into_boxed_str())))
        }
        Syntax::Seq(sep, items) => {
            let mut values = Vec::new();
            for item in items.iter() {
                let before_sep = input.save();
                if !values.is_empty() && !consume_sep(input, *sep) {
                    return None;
                }
                match parse_node(item, input, pool, ctx, depth + 1) {
                    Some(Some(value)) => values.push(value),
                    Some(None) => input.restore(before_sep),
                    None => {
                        input.restore(before_sep);
                        return None;
                    }
                }
            }
            Some(Some(ExtValue::List {
                sep: *sep,
                items: values.into_boxed_slice(),
            }))
        }
        Syntax::AnyOrder(alternatives) => {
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
        Syntax::OneOf(alternatives) => {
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
        Syntax::Opt(inner) => {
            let mark = input.save();
            match parse_node(inner, input, pool, ctx, depth + 1) {
                Some(result) => Some(result),
                None => {
                    input.restore(mark);
                    Some(None)
                }
            }
        }
        Syntax::Repeat {
            item,
            sep,
            min,
            max,
        } => {
            let mut values = Vec::new();
            while values.len() < *max {
                let before_sep = input.save();
                if !values.is_empty() && !consume_sep(input, *sep) {
                    break;
                }
                let before_item = input.save();
                match parse_node(item, input, pool, ctx, depth + 1) {
                    Some(Some(value)) if input.save() != before_item => values.push(value),
                    Some(Some(_)) | Some(None) | None => {
                        input.restore(before_sep);
                        break;
                    }
                }
            }
            if values.len() < *min {
                return None;
            }
            Some(Some(ExtValue::List {
                sep: *sep,
                items: values.into_boxed_slice(),
            }))
        }
        Syntax::Func(name, args) => {
            let component = input.next_component()?;
            if component.kind() != ComponentKind::Function {
                return None;
            }
            let actual = unescape_css(component.name());
            if !actual.eq_ignore_ascii_case(name) {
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
        Syntax::Map(inner, rewrite) => {
            let mark = input.save();
            match parse_node(inner, input, pool, ctx, depth + 1) {
                Some(Some(value)) => match (*rewrite)(value) {
                    Some(value) => Some(Some(value)),
                    None => {
                        input.restore(mark);
                        None
                    }
                },
                Some(None) => Some(None),
                None => None,
            }
        }
        Syntax::Custom(custom) => {
            let mark = input.save();
            match (*custom)(input, pool, ctx) {
                Some(value) => Some(Some(value)),
                None => {
                    input.restore(mark);
                    None
                }
            }
        }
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

fn close_open_blocks<'a>(text: &'a str, limits: &StyleLimits) -> Option<Cow<'a, str>> {
    let (tokens, truncated) = tokenize(text, limits);
    if truncated {
        return None;
    }
    let mut stack: Vec<u8> = Vec::new();
    for token in &tokens {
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
    if stack.is_empty() {
        return Some(Cow::Borrowed(text));
    }
    let mut closed = String::with_capacity(text.len() + stack.len());
    closed.push_str(text);
    for closer in stack.iter().rev() {
        closed.push(*closer as char);
    }
    Some(Cow::Owned(closed))
}

/// Parse `text` completely against `syntax`.
pub fn parse(
    syntax: &'static Syntax,
    text: &str,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let closed = close_open_blocks(text, ctx.limits)?;
    let mut input = Input::new(closed.as_ref(), ctx.limits)?;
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
