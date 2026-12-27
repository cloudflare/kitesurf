// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Standalone CSS Grid style types and bounded parsers.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

use rustc_hash::FxHashMap;

use crate::computed::types::canon_f32;
use crate::computed::LengthPct;
use crate::limits::{StyleLimits, MAX_GRID_TRACKS};
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{unescape_css, Token, TokenKind};
use crate::values::calc::eval_number;
use crate::values::{parse_length_or_pct, EvalContext, ResolvedLengthPct};

/// Maximum repeat() iteration count accepted by the parser.
pub const MAX_REPEAT: u16 = 10_000;

#[derive(Clone, Debug, PartialEq)]
pub enum GridTrackBreadth {
    Auto,
    MinContent,
    MaxContent,
    Px(f32),
    Pct(f32),
    Calc(f32, f32),
    Fr(f32),
}

impl Eq for GridTrackBreadth {}

impl Hash for GridTrackBreadth {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Auto | Self::MinContent | Self::MaxContent => {
                canon_f32(0.0).to_bits().hash(state);
            }
            Self::Px(v) | Self::Pct(v) | Self::Fr(v) => canon_f32(*v).to_bits().hash(state),
            Self::Calc(px, pct) => {
                canon_f32(*px).to_bits().hash(state);
                canon_f32(*pct).to_bits().hash(state);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrackSize {
    Single(GridTrackBreadth),
    MinMax(GridTrackBreadth, GridTrackBreadth),
    FitContent(LengthPct),
}

impl Eq for TrackSize {}

impl Hash for TrackSize {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Single(breadth) => breadth.hash(state),
            Self::MinMax(min, max) => (min, max).hash(state),
            Self::FitContent(value) => hash_length_pct(state, value),
        }
    }
}

fn hash_length_pct<H: Hasher>(state: &mut H, value: &LengthPct) {
    let (tag, first, second) = match value {
        LengthPct::Px(v) => (0u8, *v, 0.0),
        LengthPct::Pct(v) => (1u8, 0.0, *v),
        LengthPct::Calc { px, pct } => (2u8, *px, *pct),
        LengthPct::Expr(id) => {
            state.write_u8(3);
            state.write_u32(id.0);
            return;
        }
    };
    (tag, canon_f32(first).to_bits(), canon_f32(second).to_bits()).hash(state);
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TrackRepeatCount {
    Count(u16),
    AutoFill,
    AutoFit,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum TrackListItem {
    Track(TrackSize),
    Repeat(TrackRepeatCount, Vec<TrackSize>),
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum GridTrackList {
    #[default]
    None,
    Subgrid,
    Tracks(Vec<TrackListItem>),
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum GridLine {
    #[default]
    Auto,
    Number(i32),
    Span(u16),
    Named(String, Option<i32>),
    SpanNamed(u16, String),
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum GridAutoFlow {
    #[default]
    Row,
    Column,
    RowDense,
    ColumnDense,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct GridTemplateArea {
    pub name: String,
    pub row_start: u16,
    pub row_end: u16,
    pub col_start: u16,
    pub col_end: u16,
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct GridStyle {
    pub template_columns: GridTrackList,
    pub template_rows: GridTrackList,
    pub auto_columns: Vec<TrackSize>,
    pub auto_rows: Vec<TrackSize>,
    pub auto_flow: GridAutoFlow,
    pub areas: Vec<GridTemplateArea>,
    pub row_start: GridLine,
    pub row_end: GridLine,
    pub col_start: GridLine,
    pub col_end: GridLine,
}

/// Cursor over one declaration value's tokens, skipping whitespace.
struct Value<'a> {
    src: &'a str,
    toks: &'a [Token],
    pos: usize,
    end: usize,
}

impl<'a> Value<'a> {
    fn new(src: &'a str, toks: &'a [Token]) -> Self {
        Self {
            src,
            toks,
            pos: 0,
            end: toks.len().saturating_sub(1),
        }
    }

    fn kind_at(&self, index: usize) -> Option<TokenKind> {
        self.token_at(index).map(|token| token.kind)
    }

    fn token_at(&self, index: usize) -> Option<Token> {
        if index >= self.end {
            return None;
        }
        self.toks.get(index).copied()
    }

    fn text(&self, token: Token) -> &'a str {
        token.span.slice(self.src)
    }

    fn ident_at(&self, index: usize) -> Option<Cow<'a, str>> {
        match self.kind_at(index)? {
            TokenKind::Ident => Some(unescape_css(self.text(self.token_at(index)?))),
            _ => None,
        }
    }

    fn skip_ws(&mut self) {
        while matches!(self.kind_at(self.pos), Some(TokenKind::Whitespace)) {
            self.pos += 1;
        }
    }

    fn done(&mut self) -> bool {
        self.skip_ws();
        self.pos >= self.end
    }

    fn peek_lbracket(&mut self) -> bool {
        self.skip_ws();
        matches!(self.kind_at(self.pos), Some(TokenKind::LBracket))
    }

    fn eat_keyword(&mut self, word: &str) -> bool {
        self.skip_ws();
        let matched = self
            .ident_at(self.pos)
            .is_some_and(|name| crate::ascii::eq_ci(&name, word));
        if matched {
            self.pos += 1;
        }
        matched
    }

    fn expect_comma(&mut self) -> Option<()> {
        self.skip_ws();
        matches!(self.kind_at(self.pos), Some(TokenKind::Comma)).then_some(())?;
        self.pos += 1;
        Some(())
    }

    /// Name of the function token at `index`, without scanning its body.
    fn function_name_at(&self, index: usize) -> Option<Cow<'a, str>> {
        let token = self.token_at(index)?;
        matches!(token.kind, TokenKind::Function).then_some(())?;
        Some(unescape_css(self.text(token).strip_suffix('(')?))
    }

    fn take_keyword_function(&mut self, word: &str) -> Option<Value<'a>> {
        let save = self.pos;
        self.skip_ws();
        let matched = self
            .function_name_at(self.pos)
            .is_some_and(|name| crate::ascii::eq_ci(&name, word));
        if !matched {
            self.pos = save;
            return None;
        }
        Some(self.take_function()?.2)
    }

    fn skip_line_names(&mut self) -> Option<bool> {
        if !self.peek_lbracket() {
            return Some(false);
        }
        self.parse_line_names(&["span", "auto"])?;
        Some(true)
    }

    /// Consume one function block, returning its name, raw text and inner tokens.
    #[inline(never)]
    fn take_function(&mut self) -> Option<(Cow<'a, str>, &'a str, Value<'a>)> {
        self.skip_ws();
        let token = self.token_at(self.pos)?;
        if !matches!(token.kind, TokenKind::Function) {
            return None;
        }
        let name = self.function_name_at(self.pos)?;
        let mut depth = 1usize;
        let mut close = self.pos + 1;
        loop {
            match self.kind_at(close)? {
                TokenKind::Function | TokenKind::LParen => depth += 1,
                TokenKind::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            close += 1;
        }
        let start = token.span.start as usize;
        let end = self.toks.get(close)?.span.end as usize;
        let raw_text = self.src.get(start..end)?;
        let toks = self.toks;
        let inner = Value {
            src: self.src,
            toks: &toks[self.pos + 1..close],
            pos: 0,
            end: close - self.pos - 1,
        };
        self.pos = close + 1;
        Some((name, raw_text, inner))
    }

    #[inline(never)]
    fn parse_line_names(&mut self, excluded: &[&str]) -> Option<()> {
        self.skip_ws();
        if !matches!(self.kind_at(self.pos), Some(TokenKind::LBracket)) {
            return None;
        }
        self.pos += 1;
        loop {
            self.skip_ws();
            if matches!(self.kind_at(self.pos), Some(TokenKind::RBracket)) {
                self.pos += 1;
                return Some(());
            }
            let name = self.ident_at(self.pos)?;
            if !is_custom_ident(&name, excluded) {
                return None;
            }
            self.pos += 1;
        }
    }

    fn take_length_component(
        &mut self,
        ctx: &EvalContext,
        limits: &StyleLimits,
    ) -> Option<LengthPct> {
        self.skip_ws();
        let token = self.token_at(self.pos)?;
        let function = matches!(token.kind, TokenKind::Function);
        let numeric = matches!(
            token.kind,
            TokenKind::Dimension { .. } | TokenKind::Percentage(_) | TokenKind::Number { .. }
        );
        if !function && !numeric {
            return None;
        }
        let raw = if function {
            let (_name, raw, _inner) = self.take_function()?;
            raw
        } else {
            let raw = self.text(token);
            self.pos += 1;
            raw
        };
        length_pct_from_resolved(parse_length_or_pct(raw, ctx, limits)?, function)
    }

    #[inline(never)]
    fn parse_breadth(
        &mut self,
        ctx: &EvalContext,
        limits: &StyleLimits,
    ) -> Option<GridTrackBreadth> {
        if self.eat_keyword("auto") {
            return Some(GridTrackBreadth::Auto);
        }
        if self.eat_keyword("min-content") {
            return Some(GridTrackBreadth::MinContent);
        }
        if self.eat_keyword("max-content") {
            return Some(GridTrackBreadth::MaxContent);
        }
        let token = self.token_at(self.pos)?;
        if let TokenKind::Dimension {
            value,
            unit_start,
            unit_end,
        } = token.kind
        {
            let unit = self.src.get(unit_start as usize..unit_end as usize)?;
            if crate::ascii::eq_ci(unit, "fr") {
                if !value.is_finite() || !value.is_sign_positive() {
                    return None;
                }
                self.pos += 1;
                return Some(GridTrackBreadth::Fr(value));
            }
        }
        match self.take_length_component(ctx, limits)? {
            LengthPct::Px(px) => Some(GridTrackBreadth::Px(px)),
            LengthPct::Pct(pct) => Some(GridTrackBreadth::Pct(pct)),
            LengthPct::Calc { px, pct } => Some(GridTrackBreadth::Calc(px, pct)),
            LengthPct::Expr(_) => None,
        }
    }

    #[inline(never)]
    fn parse_track_size(&mut self, ctx: &EvalContext, limits: &StyleLimits) -> Option<TrackSize> {
        self.skip_ws();
        if let Some(name) = self.function_name_at(self.pos) {
            if crate::ascii::eq_ci(&name, "minmax") {
                let mut inner = self.take_function()?.2;
                let min = inner.parse_breadth(ctx, limits)?;
                (!matches!(min, GridTrackBreadth::Fr(_))).then_some(())?;
                inner.expect_comma()?;
                let max = inner.parse_breadth(ctx, limits)?;
                return inner.done().then_some(TrackSize::MinMax(min, max));
            }
            if crate::ascii::eq_ci(&name, "fit-content") {
                let mut inner = self.take_function()?.2;
                let value = inner.take_length_component(ctx, limits)?;
                return inner.done().then_some(TrackSize::FitContent(value));
            }
        }
        self.parse_breadth(ctx, limits).map(TrackSize::Single)
    }

    fn parse_repeat_count(
        &mut self,
        ctx: &EvalContext,
        limits: &StyleLimits,
    ) -> Option<TrackRepeatCount> {
        self.skip_ws();
        if let Some(name) = self.ident_at(self.pos) {
            let count = if crate::ascii::eq_ci(&name, "auto-fill") {
                TrackRepeatCount::AutoFill
            } else if crate::ascii::eq_ci(&name, "auto-fit") {
                TrackRepeatCount::AutoFit
            } else {
                return None;
            };
            self.pos += 1;
            return Some(count);
        }
        let (value, _plain) = self.parse_integer(ctx, limits, true)?;
        let count = u32::try_from(value).ok()?;
        (1..=u32::from(MAX_REPEAT)).contains(&count).then_some(())?;
        u16::try_from(count).ok().map(TrackRepeatCount::Count)
    }

    fn parse_integer(
        &mut self,
        ctx: &EvalContext,
        limits: &StyleLimits,
        at_least_one: bool,
    ) -> Option<(i32, bool)> {
        self.skip_ws();
        let token = self.token_at(self.pos)?;
        match token.kind {
            TokenKind::Number { is_int: true, .. } => {
                let value = self.text(token).parse::<i32>().ok()?;
                (!at_least_one || value >= 1).then_some(())?;
                self.pos += 1;
                Some((value, true))
            }
            TokenKind::Function => {
                let (_name, raw, _inner) = self.take_function()?;
                let number = eval_number(raw, ctx, limits)?;
                let number = if at_least_one {
                    number.max(1.0)
                } else {
                    number
                };
                let rounded = (number + 0.5).floor();
                let fits = rounded >= f64::from(i32::MIN) && rounded <= f64::from(i32::MAX);
                fits.then_some((rounded as i32, false))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum RepeatKind {
    Auto,
    Normal,
    Fixed,
}

fn is_custom_ident(name: &str, excluded: &[&str]) -> bool {
    const WIDE: [&str; 6] = [
        "initial",
        "inherit",
        "unset",
        "revert",
        "revert-layer",
        "default",
    ];
    !WIDE
        .iter()
        .chain(excluded)
        .any(|word| crate::ascii::eq_ci(name, word))
}

fn length_pct_from_resolved(value: ResolvedLengthPct, clamp: bool) -> Option<LengthPct> {
    let fix = |v: f32| if clamp { v.max(0.0) } else { v };
    match value {
        ResolvedLengthPct::Px(px) => {
            (px.is_finite() && (clamp || px >= 0.0)).then_some(LengthPct::Px(fix(px)))
        }
        ResolvedLengthPct::Pct(pct) => {
            (pct.is_finite() && (clamp || pct >= 0.0)).then_some(LengthPct::Pct(fix(pct)))
        }
        ResolvedLengthPct::Calc { px, pct } => {
            (px.is_finite() && pct.is_finite()).then_some(LengthPct::Calc { px, pct })
        }
    }
}

fn is_fixed_breadth(breadth: &GridTrackBreadth) -> bool {
    matches!(
        breadth,
        GridTrackBreadth::Px(_) | GridTrackBreadth::Pct(_) | GridTrackBreadth::Calc(..)
    )
}

fn track_size_is_fixed(size: &TrackSize) -> bool {
    match size {
        TrackSize::Single(breadth) => is_fixed_breadth(breadth),
        TrackSize::MinMax(min, max) => {
            is_fixed_breadth(min)
                || (!matches!(min, GridTrackBreadth::Fr(_)) && is_fixed_breadth(max))
        }
        TrackSize::FitContent(_) => false,
    }
}

#[inline(never)]
fn parse_repeat_inner(
    mut inner: Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<(TrackRepeatCount, Vec<TrackSize>, RepeatKind)> {
    let count = inner.parse_repeat_count(ctx, limits)?;
    if matches!(count, TrackRepeatCount::Count(n) if usize::from(n) > MAX_GRID_TRACKS) {
        return None;
    }
    inner.expect_comma()?;
    let mut tracks: Vec<TrackSize> = Vec::with_capacity(4);
    let mut intrinsic = false;
    loop {
        inner.skip_line_names()?;
        let save = inner.pos;
        let Some(size) = inner.parse_track_size(ctx, limits) else {
            inner.pos = save;
            if tracks.is_empty() {
                return None;
            }
            break;
        };
        intrinsic |= !track_size_is_fixed(&size);
        tracks.push(size);
    }
    inner.done().then_some(())?;
    let auto = matches!(
        count,
        TrackRepeatCount::AutoFill | TrackRepeatCount::AutoFit
    );
    let kind = match (auto, intrinsic) {
        (true, true) => return None,
        (true, false) => RepeatKind::Auto,
        (false, true) => RepeatKind::Normal,
        (false, false) => RepeatKind::Fixed,
    };
    Some((count, tracks, kind))
}

fn add_tracks(total: &mut usize, added: usize) -> Option<()> {
    *total = total.saturating_add(added);
    (*total <= MAX_GRID_TRACKS).then_some(())
}

#[inline(never)]
fn parse_track_items(
    value: &mut Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<GridTrackList> {
    let mut items: Vec<TrackListItem> = Vec::with_capacity(4);
    let mut total_tracks: usize = 0;
    let mut auto_repeat = false;
    let mut not_fixed = false;
    loop {
        value.skip_line_names()?;
        if let Some(inner) = value.take_keyword_function("repeat") {
            let (count, tracks, kind) = parse_repeat_inner(inner, ctx, limits)?;
            match kind {
                RepeatKind::Auto if auto_repeat || not_fixed => return None,
                RepeatKind::Auto => auto_repeat = true,
                RepeatKind::Normal if auto_repeat => return None,
                RepeatKind::Normal => not_fixed = true,
                RepeatKind::Fixed => {}
            }
            let added = match count {
                TrackRepeatCount::Count(n) => usize::from(n).saturating_mul(tracks.len()),
                _ => tracks.len(),
            };
            add_tracks(&mut total_tracks, added)?;
            items.push(TrackListItem::Repeat(count, tracks));
            continue;
        }
        let save = value.pos;
        let Some(size) = value.parse_track_size(ctx, limits) else {
            value.pos = save;
            if items.is_empty() {
                return None;
            }
            break;
        };
        if !track_size_is_fixed(&size) {
            (!auto_repeat).then_some(())?;
            not_fixed = true;
        }
        add_tracks(&mut total_tracks, 1)?;
        items.push(TrackListItem::Track(size));
    }
    value.done().then_some(GridTrackList::Tracks(items))
}

#[inline(never)]
fn parse_subgrid_names(
    value: &mut Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<()> {
    let mut auto_fill = false;
    loop {
        if value.skip_line_names()? {
            continue;
        }
        let Some(mut inner) = value.take_keyword_function("repeat") else {
            break;
        };
        let count = inner.parse_repeat_count(ctx, limits)?;
        match count {
            TrackRepeatCount::AutoFit => return None,
            TrackRepeatCount::AutoFill if auto_fill => return None,
            TrackRepeatCount::AutoFill => auto_fill = true,
            TrackRepeatCount::Count(_) => {}
        }
        inner.expect_comma()?;
        inner.peek_lbracket().then_some(())?;
        while inner.skip_line_names()? {}
        inner.done().then_some(())?;
    }
    value.done().then_some(())
}

#[cold]
#[inline(never)]
pub fn parse_track_list(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<GridTrackList> {
    with_tokens(input, limits, |tokens, truncated| {
        (!truncated).then_some(())?;
        let mut value = Value::new(input, tokens);
        (!value.done()).then_some(())?;
        if value.eat_keyword("none") {
            return value.done().then_some(GridTrackList::None);
        }
        if value.eat_keyword("subgrid") {
            parse_subgrid_names(&mut value, ctx, limits)?;
            return Some(GridTrackList::Subgrid);
        }
        parse_track_items(&mut value, ctx, limits)
    })
}

/// Parse `grid-auto-columns` / `grid-auto-rows`: one or more track sizes.
#[cold]
#[inline(never)]
pub fn parse_implicit_tracks(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<Vec<TrackSize>> {
    with_tokens(input, limits, |tokens, truncated| {
        (!truncated).then_some(())?;
        let mut value = Value::new(input, tokens);
        let mut tracks: Vec<TrackSize> = Vec::new();
        while !value.done() {
            tracks.push(value.parse_track_size(ctx, limits)?);
        }
        if tracks.as_slice() == [TrackSize::Single(GridTrackBreadth::Auto)] {
            return Some(Vec::new());
        }
        (!tracks.is_empty()).then_some(tracks)
    })
}

#[inline(never)]
fn parse_grid_line_value<'a>(
    value: &mut Value<'a>,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<GridLine> {
    if value.eat_keyword("auto") {
        return value.done().then_some(GridLine::Auto);
    }
    let mut is_span = false;
    let mut val_before_span = false;
    let mut number: Option<(i32, bool)> = None;
    let mut name: Option<Cow<'a, str>> = None;
    for _ in 0..3 {
        if value.eat_keyword("span") {
            (!is_span).then_some(())?;
            val_before_span |= number.is_some() || name.is_some();
            is_span = true;
            continue;
        }
        let save = value.pos;
        if let Some(parsed) = value.parse_integer(ctx, limits, false) {
            if val_before_span || number.is_some() || (parsed.1 && parsed.0 == 0) {
                return None;
            }
            number = Some(parsed);
            continue;
        }
        value.pos = save;
        value.skip_ws();
        if let Some(ident) = value.ident_at(value.pos) {
            if val_before_span || name.is_some() || !is_custom_ident(&ident, &["auto"]) {
                return None;
            }
            name = Some(ident);
            value.pos += 1;
            continue;
        }
        break;
    }
    if (number.is_none() && name.is_none()) || !value.done() {
        return None;
    }
    let name = name.map(Cow::into_owned);
    let Some((num, plain)) = number else {
        if !is_span {
            return Some(GridLine::Named(name?, None));
        }
        return Some(match name {
            Some(name) => GridLine::SpanNamed(1, name),
            None => GridLine::Span(1),
        });
    };
    if is_span {
        let count = if plain {
            (num >= 1).then_some(num)?
        } else {
            num.max(1)
        };
        let count = u16::try_from(count).ok()?;
        return Some(match name {
            Some(name) => GridLine::SpanNamed(count, name),
            None => GridLine::Span(count),
        });
    }
    if num == 0 {
        return Some(match name {
            Some(name) => GridLine::Named(name, None),
            None => GridLine::Auto,
        });
    }
    Some(match name {
        Some(name) => GridLine::Named(name, Some(num)),
        None => GridLine::Number(num),
    })
}

/// Parse one `<grid-line>` with the given evaluation context.
#[cold]
#[inline(never)]
pub fn parse_grid_line_with(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<GridLine> {
    let small = StyleLimits {
        max_tokens: limits.max_tokens.min(256),
        ..*limits
    };
    with_tokens(input, &small, |tokens, truncated| {
        (!truncated).then_some(())?;
        let mut value = Value::new(input, tokens);
        parse_grid_line_value(&mut value, ctx, &small)
    })
}

#[cold]
#[inline(never)]
pub fn parse_grid_line(input: &str) -> Option<GridLine> {
    parse_grid_line_with(input, &EvalContext::default(), &StyleLimits::default())
}

#[cold]
#[inline(never)]
pub fn parse_grid_auto_flow(input: &str) -> Option<GridAutoFlow> {
    let lower = input.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_ascii_whitespace().take(3).collect();
    match tokens.as_slice() {
        ["row"] => Some(GridAutoFlow::Row),
        ["column"] => Some(GridAutoFlow::Column),
        ["dense"] | ["row", "dense"] | ["dense", "row"] => Some(GridAutoFlow::RowDense),
        ["column", "dense"] | ["dense", "column"] => Some(GridAutoFlow::ColumnDense),
        _ => None,
    }
}

fn is_area_name_code_point(c: char) -> bool {
    c.is_ascii_alphanumeric() || c >= '\u{80}' || c == '_' || c == '-'
}

fn is_html_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{0C}')
}

enum AreaCell<'a> {
    Cell(Option<&'a str>),
    End,
    Invalid,
}

fn next_area_cell<'a>(rest: &mut &'a str) -> AreaCell<'a> {
    let text: &'a str = (*rest).trim_start_matches(is_html_space);
    let Some(first) = text.chars().next() else {
        *rest = "";
        return AreaCell::End;
    };
    if first == '.' {
        let end = text.find(|c: char| c != '.').unwrap_or(text.len());
        *rest = text.get(end..).unwrap_or("");
        return AreaCell::Cell(None);
    }
    if !is_area_name_code_point(first) {
        *rest = "";
        return AreaCell::Invalid;
    }
    let end = text
        .find(|c: char| !is_area_name_code_point(c))
        .unwrap_or(text.len());
    *rest = text.get(end..).unwrap_or("");
    AreaCell::Cell(text.get(..end))
}

#[inline(never)]
fn build_areas(rows: &[String]) -> Option<Vec<GridTemplateArea>> {
    let mut areas: Vec<GridTemplateArea> = Vec::new();
    let mut indices: FxHashMap<String, usize> = FxHashMap::default();
    let mut width = 0usize;
    for (row_index, row) in rows.iter().enumerate() {
        let row_start = u16::try_from(row_index + 1).ok()?;
        let row_end = row_start.checked_add(1)?;
        let mut column = 0u16;
        let mut current: Option<usize> = None;
        let mut rest = row.as_str();
        loop {
            let cell = match next_area_cell(&mut rest) {
                AreaCell::End => break,
                AreaCell::Invalid => return None,
                AreaCell::Cell(cell) => cell,
            };
            column = column.checked_add(1)?;
            let Some(name) = cell else {
                if let Some(index) = current.take() {
                    (areas.get(index)?.col_end == column).then_some(())?;
                }
                continue;
            };
            if let Some(index) = current {
                let area = areas.get(index)?;
                let same = area.name == name;
                let started = area.row_start == row_start;
                let end = area.col_end;
                if same && started {
                    areas.get_mut(index)?.col_end = column.checked_add(1)?;
                }
                if same {
                    continue;
                }
                (end == column).then_some(())?;
            }
            let index = match indices.get(name) {
                Some(&index) => {
                    let area = areas.get_mut(index)?;
                    (area.col_start == column && area.row_end == row_start).then_some(())?;
                    area.row_end = row_end;
                    index
                }
                None => {
                    let owned = name.to_owned();
                    indices.insert(owned.clone(), areas.len());
                    areas.push(GridTemplateArea {
                        name: owned,
                        row_start,
                        row_end,
                        col_start: column,
                        col_end: column.checked_add(1)?,
                    });
                    areas.len() - 1
                }
            };
            current = Some(index);
        }
        (column != 0).then_some(())?;
        if let Some(index) = current {
            (areas.get(index)?.col_end == column.checked_add(1)?).then_some(())?;
        }
        if row_index == 0 {
            width = usize::from(column);
        } else {
            (width == usize::from(column)).then_some(())?;
        }
    }
    Some(areas)
}

#[cold]
#[inline(never)]
pub fn parse_grid_template_areas(input: &str) -> Option<Vec<GridTemplateArea>> {
    let limits = StyleLimits {
        max_tokens: 65_536,
        ..StyleLimits::default()
    };
    with_tokens(input, &limits, |tokens, truncated| {
        (!truncated).then_some(())?;
        let mut value = Value::new(input, tokens);
        if value.eat_keyword("none") {
            return value.done().then_some(Vec::new());
        }
        let mut rows: Vec<String> = Vec::new();
        while !value.done() {
            value.skip_ws();
            let token = value.token_at(value.pos)?;
            value.pos += 1;
            if !matches!(token.kind, TokenKind::String) {
                return None;
            }
            let raw = value.text(token);
            let quote = *raw.as_bytes().first()?;
            (raw.len() >= 2 && raw.as_bytes().last() == Some(&quote)).then_some(())?;
            let inner = raw.get(1..raw.len() - 1)?;
            rows.push(unescape_css(inner).into_owned());
            if rows.len() >= usize::from(u16::MAX) {
                return None;
            }
        }
        (!rows.is_empty()).then_some(())?;
        build_areas(&rows)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval() -> (EvalContext, StyleLimits) {
        (EvalContext::default(), StyleLimits::default())
    }

    fn tracks(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Vec<TrackListItem> {
        match parse_track_list(input, ctx, limits) {
            Some(GridTrackList::Tracks(items)) => items,
            _ => Vec::new(),
        }
    }

    #[test]
    fn parses_track_list_keywords_and_repeats() {
        let (c, l) = eval();
        assert_eq!(parse_track_list("none", &c, &l), Some(GridTrackList::None));
        assert_eq!(
            parse_track_list("subgrid", &c, &l),
            Some(GridTrackList::Subgrid)
        );
        let auto_fill = parse_track_list("repeat(auto-fill, minmax(100px, 1fr))", &c, &l);
        let repeated = vec![TrackSize::MinMax(
            GridTrackBreadth::Px(100.0),
            GridTrackBreadth::Fr(1.0),
        )];
        let expected = GridTrackList::Tracks(vec![TrackListItem::Repeat(
            TrackRepeatCount::AutoFill,
            repeated,
        )]);
        assert_eq!(auto_fill, Some(expected));
        let fixed = parse_track_list("repeat(2, 100px 1fr) 50%", &c, &l);
        let expected = GridTrackList::Tracks(vec![
            TrackListItem::Repeat(
                TrackRepeatCount::Count(2),
                vec![
                    TrackSize::Single(GridTrackBreadth::Px(100.0)),
                    TrackSize::Single(GridTrackBreadth::Fr(1.0)),
                ],
            ),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Pct(50.0))),
        ]);
        assert_eq!(fixed, Some(expected));
    }

    #[test]
    fn parses_subgrid_with_line_names() {
        let (c, l) = eval();
        let named = parse_track_list("subgrid [a] [b]", &c, &l);
        assert_eq!(named, Some(GridTrackList::Subgrid));
        let repeated = parse_track_list("SUBGRID [a] [b] repeat(2, [c])", &c, &l);
        assert_eq!(repeated, Some(GridTrackList::Subgrid));
        let names = parse_track_list("subgrid repeat(2, [c] [d e]) [g]", &c, &l);
        assert_eq!(names, Some(GridTrackList::Subgrid));
        assert_eq!(parse_track_list("subgrid 1fr", &c, &l), None);
        assert_eq!(parse_track_list("subgrid repeat(2, 1fr)", &c, &l), None);
        assert_eq!(
            parse_track_list(
                "subgrid repeat(auto-fill, [c]) repeat(auto-fill, [d])",
                &c,
                &l
            ),
            None
        );
        assert_eq!(
            parse_track_list("subgrid repeat(auto-fit, [c])", &c, &l),
            None
        );
    }

    #[test]
    fn parses_fit_content_and_track_sizes() {
        let (c, l) = eval();
        let fit = parse_track_list("fit-content(50%)", &c, &l);
        let expected = GridTrackList::Tracks(vec![TrackListItem::Track(TrackSize::FitContent(
            LengthPct::Pct(50.0),
        ))]);
        assert_eq!(fit, Some(expected));
        let sizes = parse_track_list("auto min-content max-content 2em 3fr", &c, &l);
        let expected = GridTrackList::Tracks(vec![
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Auto)),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::MinContent)),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::MaxContent)),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Px(32.0))),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Fr(3.0))),
        ]);
        assert_eq!(sizes, Some(expected));
        assert_eq!(parse_track_list("minmax(1fr, 10px)", &c, &l), None);
    }

    #[test]
    fn clamps_calc_and_keeps_mixed_lengths() {
        let ctx = EvalContext {
            font_size: 40.0,
            ..EvalContext::default()
        };
        let limits = StyleLimits::default();
        let clamped = tracks("calc(-0.5em + 10px)", &ctx, &limits);
        assert_eq!(
            clamped,
            vec![TrackListItem::Track(TrackSize::Single(
                GridTrackBreadth::Px(0.0)
            ))]
        );
        let resolved = tracks("calc(0.5em + 10px)", &ctx, &limits);
        assert_eq!(
            resolved,
            vec![TrackListItem::Track(TrackSize::Single(
                GridTrackBreadth::Px(30.0)
            ))]
        );
        let mixed = tracks("calc(30% + 40px)", &ctx, &limits);
        assert_eq!(
            mixed,
            vec![TrackListItem::Track(TrackSize::Single(
                GridTrackBreadth::Calc(40.0, 30.0)
            ))]
        );
        let minmax = tracks("minmax(min-content, calc(-0.5em + 10px))", &ctx, &limits);
        assert_eq!(
            minmax,
            vec![TrackListItem::Track(TrackSize::MinMax(
                GridTrackBreadth::MinContent,
                GridTrackBreadth::Px(0.0)
            ))]
        );
        let fit = tracks("fit-content(calc(-0.5em + 10px))", &ctx, &limits);
        assert_eq!(
            fit,
            vec![TrackListItem::Track(TrackSize::FitContent(LengthPct::Px(
                0.0
            )))]
        );
        assert_eq!(parse_track_list("-10px", &ctx, &limits), None);
        assert_eq!(parse_track_list("fit-content(-10px)", &ctx, &limits), None);
    }

    #[test]
    fn auto_repeat_requires_fixed_tracks() {
        let (c, l) = eval();
        assert_eq!(parse_track_list("repeat(auto-fill, auto)", &c, &l), None);
        assert_eq!(
            parse_track_list("repeat(auto-fit, min-content)", &c, &l),
            None
        );
        let intrinsic = "1px [a] repeat(auto-fill, [b] fit-content(200px) [c]) [d] 3px";
        assert_eq!(parse_track_list(intrinsic, &c, &l), None);
        assert_eq!(
            parse_track_list("repeat(auto-fill, 10px) repeat(auto-fit, 20%)", &c, &l),
            None
        );
        assert_eq!(
            parse_track_list("auto repeat(auto-fill, 10px)", &c, &l),
            None
        );
        let valid = parse_track_list("repeat(auto-fill, minmax(30px, 5fr) [two])", &c, &l);
        let expected = GridTrackList::Tracks(vec![TrackListItem::Repeat(
            TrackRepeatCount::AutoFill,
            vec![TrackSize::MinMax(
                GridTrackBreadth::Px(30.0),
                GridTrackBreadth::Fr(5.0),
            )],
        )]);
        assert_eq!(valid, Some(expected));
        let fixed = parse_track_list("repeat(2, minmax(10px, auto)) [two] 30px", &c, &l);
        assert!(fixed.is_some());
    }

    #[test]
    fn line_names_follow_the_track_grammar() {
        let (c, l) = eval();
        assert_eq!(parse_track_list("[one] 10px [two] [three]", &c, &l), None);
        assert_eq!(parse_track_list("[a] [b] 10px", &c, &l), None);
        assert_eq!(parse_track_list("[auto] 1px", &c, &l), None);
        let empty = parse_track_list("[] 150px [] 1fr []", &c, &l);
        let expected = GridTrackList::Tracks(vec![
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Px(150.0))),
            TrackListItem::Track(TrackSize::Single(GridTrackBreadth::Fr(1.0))),
        ]);
        assert_eq!(empty, Some(expected));
    }

    #[test]
    fn repeat_count_accepts_resolved_calc() {
        let (c, l) = eval();
        let items = tracks("repeat(calc(1 + 3 * sign(100em - 1px)), 150px)", &c, &l);
        let expected = vec![TrackListItem::Repeat(
            TrackRepeatCount::Count(4),
            vec![TrackSize::Single(GridTrackBreadth::Px(150.0))],
        )];
        assert_eq!(items, expected);
        assert_eq!(parse_track_list("repeat(2.5, 1fr)", &c, &l), None);
    }

    #[test]
    fn parses_implicit_tracks() {
        let (c, l) = eval();
        assert_eq!(parse_implicit_tracks("auto", &c, &l), Some(Vec::new()));
        assert_eq!(parse_implicit_tracks("auto /**/", &c, &l), Some(Vec::new()));
        let two = parse_implicit_tracks("auto auto", &c, &l);
        assert_eq!(
            two,
            Some(vec![
                TrackSize::Single(GridTrackBreadth::Auto),
                TrackSize::Single(GridTrackBreadth::Auto),
            ])
        );
        let calc = parse_implicit_tracks("calc(2em + 3ex)", &c, &l);
        assert_eq!(
            calc,
            Some(vec![TrackSize::Single(GridTrackBreadth::Px(56.0))])
        );
        assert_eq!(parse_implicit_tracks("1px [a] 1px", &c, &l), None);
        assert_eq!(parse_implicit_tracks("[] 1px []", &c, &l), None);
    }

    #[test]
    fn caps_repeat_count_and_rejects_bad_syntax() {
        let (c, l) = eval();
        assert_eq!(parse_track_list("repeat(1000000, 1fr)", &c, &l), None);
        assert_eq!(parse_track_list("repeat(10001, 1fr)", &c, &l), None);
        assert_eq!(parse_track_list("repeat(10000, 1fr)", &c, &l), None);
        assert_eq!(parse_track_list("repeat(0, 1fr)", &c, &l), None);
        let max = parse_track_list("repeat(1024, 1fr)", &c, &l);
        let expected = GridTrackList::Tracks(vec![TrackListItem::Repeat(
            TrackRepeatCount::Count(1024),
            vec![TrackSize::Single(GridTrackBreadth::Fr(1.0))],
        )]);
        assert_eq!(max, Some(expected));
        assert_eq!(parse_track_list("repeat(2, repeat(2, 1fr))", &c, &l), None);
        assert_eq!(parse_track_list("repeat(auto-fill, 1fr", &c, &l), None);
    }

    #[test]
    fn rejects_repeat_bomb_without_oom() {
        let (c, l) = eval();
        let bomb = "repeat(10000, 1px) ".repeat(200);
        assert_eq!(parse_track_list(&bomb, &c, &l), None);
        assert_eq!(
            parse_track_list("repeat(600, 1px) repeat(600, 1px)", &c, &l),
            None
        );
    }

    #[test]
    fn caps_total_grid_tracks_at_boundary() {
        let (c, l) = eval();
        assert!(parse_track_list("repeat(1024, 1px)", &c, &l).is_some());
        assert_eq!(parse_track_list("repeat(1025, 1px)", &c, &l), None);
        let many = vec!["1px"; MAX_GRID_TRACKS + 1].join(" ");
        assert_eq!(parse_track_list(&many, &c, &l), None);
    }

    #[test]
    fn repeat_serializes_expanded_under_cap() {
        let (c, l) = eval();
        let list = parse_track_list("repeat(3, 10px 20px)", &c, &l).unwrap();
        let pool = crate::computed::StylePool::new();
        let text = crate::computed::serialize::fmt_grid_tracks(&pool, &list);
        assert_eq!(text, "10px 20px 10px 20px 10px 20px");
        let huge = GridTrackList::Tracks(vec![TrackListItem::Repeat(
            TrackRepeatCount::Count(10_000),
            vec![TrackSize::Single(GridTrackBreadth::Px(1.0))],
        )]);
        let symbolic = crate::computed::serialize::fmt_grid_tracks(&pool, &huge);
        assert_eq!(symbolic, "repeat(10000, 1px)");
    }

    #[test]
    fn parses_grid_lines_and_auto_flow() {
        assert_eq!(parse_grid_line("auto"), Some(GridLine::Auto));
        assert_eq!(parse_grid_line("3"), Some(GridLine::Number(3)));
        assert_eq!(parse_grid_line("0"), None);
        let named = Some(GridLine::Named("header-start".to_owned(), None));
        assert_eq!(parse_grid_line("header-start"), named);
        let named_two = Some(GridLine::Named("header-start".to_owned(), Some(2)));
        assert_eq!(parse_grid_line("2 header-start"), named_two);
        assert_eq!(parse_grid_line("span 2"), Some(GridLine::Span(2)));
        let spanned = Some(GridLine::SpanNamed(2, "header".to_owned()));
        assert_eq!(parse_grid_line("span 2 header"), spanned);
        assert_eq!(parse_grid_line("header 2 span"), spanned);
        assert_eq!(parse_grid_line("header span 2"), None);
        assert_eq!(parse_grid_line("span 0 header"), None);
        assert_eq!(
            parse_grid_line("\\31st"),
            Some(GridLine::Named("1st".to_owned(), None))
        );
        let calc_named = Some(GridLine::Named("-a-".to_owned(), Some(1)));
        assert_eq!(parse_grid_line("calc(1.1) -a-"), calc_named);
        assert_eq!(parse_grid_line("span calc(-2)"), Some(GridLine::Span(1)));
        assert_eq!(parse_grid_line("span min(-1, 6)"), Some(GridLine::Span(1)));
        assert_eq!(parse_grid_line("4 4"), None);
        assert_eq!(parse_grid_line("span first last"), None);
        assert_eq!(
            parse_grid_auto_flow("row dense"),
            Some(GridAutoFlow::RowDense)
        );
        assert_eq!(parse_grid_auto_flow("dense"), Some(GridAutoFlow::RowDense));
        assert_eq!(
            parse_grid_auto_flow("dense column"),
            Some(GridAutoFlow::ColumnDense)
        );
        assert_eq!(parse_grid_auto_flow("row column"), None);
    }

    #[test]
    fn parses_rectangular_template_areas() {
        let areas = parse_grid_template_areas("\"a a\" \"b c\"").unwrap();
        assert_eq!(areas.len(), 3);
        let find = |name: &str| areas.iter().find(|a| a.name == name).unwrap().clone();
        assert_eq!(find("a").row_start, 1);
        assert_eq!(find("a").row_end, 2);
        assert_eq!(find("a").col_start, 1);
        assert_eq!(find("a").col_end, 3);
        assert_eq!(find("b").col_end, 2);
        assert_eq!(parse_grid_template_areas("\"a a\" \"a\""), None);
        assert_eq!(parse_grid_template_areas("\"a b\" \"b a\""), None);
        assert_eq!(parse_grid_template_areas("\"a .\" \"a a\""), None);
        assert_eq!(parse_grid_template_areas("none"), Some(Vec::new()));
        assert_eq!(parse_grid_template_areas("\" . \""), Some(Vec::new()));
        assert_eq!(parse_grid_template_areas(""), None);
        let digits = parse_grid_template_areas("\"1st 2nd 3rd\"").unwrap();
        assert_eq!(digits.len(), 3);
        assert_eq!(digits[0].name, "1st");
        assert_eq!(digits[2].col_end, 4);
        assert_eq!(parse_grid_template_areas("\"a b a\""), None);
        assert_eq!(parse_grid_template_areas("\"first\" \"\""), None);
    }
}
