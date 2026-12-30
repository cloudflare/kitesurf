// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Standalone CSS Grid style types and bounded parsers.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

use crate::hash::TextMap;

use crate::ascii::eq_ci;
use crate::computed::types::canon_f32;
use self::GridTrackBreadth::{Auto, Calc, Expr, Fr, MaxContent, MinContent, Pct, Px};
use crate::limits::StyleLimits;
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{unescape_css, Token, TokenKind};
use crate::values::calc::{eval_number, parse_length_or_pct_tree, CalcLength, CalcNode};
use crate::values::EvalContext;

/// Maximum repeat() iteration count and span, matching Chromium's kGridMaxTracks.
pub const MAX_REPEAT: u32 = 10_000_000;
#[derive(Clone, Debug)]
pub enum GridTrackBreadth {
    Auto,
    MinContent,
    MaxContent,
    Px(f32),
    Pct(f32),
    Calc(f32, f32),
    Fr(f32),
    Expr(Box<CalcNode>),
}

/// A length-percentage track argument that may stay an unresolved expression.
#[derive(Clone, Debug)]
pub enum TrackLength {
    Px(f32),
    Pct(f32),
    Calc { px: f32, pct: f32 },
    Expr(Box<CalcNode>),
}

impl PartialEq for TrackLength {
    fn eq(&self, other: &Self) -> bool {
        let bits = |v: f32| canon_f32(v).to_bits();
        match (self, other) {
            (Self::Px(a), Self::Px(b)) | (Self::Pct(a), Self::Pct(b)) => bits(*a) == bits(*b),
            (Self::Calc { px: ap, pct: aq }, Self::Calc { px: bp, pct: bq }) => {
                bits(*ap) == bits(*bp) && bits(*aq) == bits(*bq)
            }
            (Self::Expr(a), Self::Expr(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for TrackLength {}

impl Hash for TrackLength {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Expr(node) => node.hash(state),
            Self::Calc { px, pct } => {
                canon_f32(*px).to_bits().hash(state);
                canon_f32(*pct).to_bits().hash(state);
            }
            Self::Px(v) | Self::Pct(v) => canon_f32(*v).to_bits().hash(state),
        }
    }
}

impl PartialEq for GridTrackBreadth {
    fn eq(&self, other: &Self) -> bool {
        let bits = |v: f32| canon_f32(v).to_bits();
        match (self, other) {
            (Self::Auto, Self::Auto)
            | (Self::MinContent, Self::MinContent)
            | (Self::MaxContent, Self::MaxContent) => true,
            (Self::Px(a), Self::Px(b))
            | (Self::Pct(a), Self::Pct(b))
            | (Self::Fr(a), Self::Fr(b)) => bits(*a) == bits(*b),
            (Self::Calc(ap, aq), Self::Calc(bp, bq)) => {
                bits(*ap) == bits(*bp) && bits(*aq) == bits(*bq)
            }
            (Self::Expr(a), Self::Expr(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for GridTrackBreadth {}

impl Hash for GridTrackBreadth {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Expr(node) => node.hash(state),
            Self::Calc(px, pct) => {
                canon_f32(*px).to_bits().hash(state);
                canon_f32(*pct).to_bits().hash(state);
            }
            Self::Auto | Self::MinContent | Self::MaxContent => 0.0f32.to_bits().hash(state),
            Self::Px(v) | Self::Pct(v) | Self::Fr(v) => canon_f32(*v).to_bits().hash(state),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrackSize {
    Single(GridTrackBreadth),
    MinMax(GridTrackBreadth, GridTrackBreadth),
    FitContent(TrackLength),
}

impl Eq for TrackSize {}

impl Hash for TrackSize {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Single(breadth) => breadth.hash(state),
            Self::MinMax(min, max) => (min, max).hash(state),
            Self::FitContent(value) => value.hash(state),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TrackRepeatCount {
    Count(u32),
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
    Span(u32),
    Named(String, Option<i32>),
    SpanNamed(u32, String),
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
    pub row_start: u32,
    pub row_end: u32,
    pub col_start: u32,
    pub col_end: u32,
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct GridStyle {
    pub template_columns: GridTrackList,
    pub template_rows: GridTrackList,
    pub template_column_names: Vec<String>,
    pub template_row_names: Vec<String>,
    pub auto_columns: Vec<TrackSize>,
    pub auto_rows: Vec<TrackSize>,
    pub auto_flow: GridAutoFlow,
    pub areas: Vec<GridTemplateArea>,
    pub area_rows: u32,
    pub area_cols: u32,
    pub row_start: GridLine,
    pub row_end: GridLine,
    pub col_start: GridLine,
    pub col_end: GridLine,
}

/// Cursor over one declaration value's tokens, skipping whitespace.
#[derive(Clone, Copy)]
pub(crate) struct Value<'a> {
    src: &'a str,
    toks: &'a [Token],
    pub(crate) pos: usize,
    end: usize,
}

impl<'a> Value<'a> {
    pub(crate) fn new(src: &'a str, toks: &'a [Token]) -> Self {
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
        let index = (index < self.end).then_some(index)?;
        self.toks.get(index).copied()
    }

    fn text(&self, token: Token) -> &'a str {
        token.span.slice(self.src)
    }

    fn ident_at(&self, index: usize) -> Option<Cow<'a, str>> {
        let token = self.token_at(index)?;
        matches!(token.kind, TokenKind::Ident).then(|| unescape_css(self.text(token)))
    }

    pub(crate) fn skip_ws(&mut self) {
        while matches!(self.kind_at(self.pos), Some(TokenKind::Whitespace)) {
            self.pos += 1;
        }
    }

    pub(crate) fn done(&mut self) -> bool {
        self.skip_ws();
        self.pos >= self.end
    }

    pub(crate) fn at_string(&mut self) -> bool {
        self.skip_ws();
        matches!(self.kind_at(self.pos), Some(TokenKind::String))
    }

    /// Raw text of the string token at the cursor, quotes included.
    pub(crate) fn take_string(&mut self) -> Option<&'a str> {
        self.skip_ws();
        let token = self.token_at(self.pos)?;
        matches!(token.kind, TokenKind::String).then_some(())?;
        self.pos += 1;
        Some(self.text(token))
    }

    pub(crate) fn at_slash(&mut self) -> bool {
        self.skip_ws();
        matches!(self.kind_at(self.pos), Some(TokenKind::Delim('/')))
    }

    pub(crate) fn eat_slash(&mut self) -> bool {
        let slash = self.at_slash();
        if slash {
            self.pos += 1;
        }
        slash
    }

    pub(crate) fn at_line_names(&mut self) -> bool {
        self.skip_ws();
        matches!(self.kind_at(self.pos), Some(TokenKind::LBracket))
    }

    /// Source text of the tokens from `start` up to the cursor, trimmed to token bounds.
    pub(crate) fn slice(&self, start: usize) -> Option<&'a str> {
        let (mut from, mut to) = (None, 0usize);
        for index in start..self.pos {
            if matches!(self.kind_at(index), Some(TokenKind::Whitespace)) {
                continue;
            }
            let span = self.token_at(index)?.span;
            from.get_or_insert(span.start as usize);
            to = span.end as usize;
        }
        self.src.get(from?..to)
    }

    fn eat_keyword_in(&mut self, words: &[&str]) -> Option<usize> {
        self.skip_ws();
        let name = self.ident_at(self.pos)?;
        let index = words.iter().position(|word| eq_ci(&name, word))?;
        self.pos += 1;
        Some(index)
    }

    pub(crate) fn eat_keyword(&mut self, word: &str) -> bool {
        self.eat_keyword_in(&[word]).is_some()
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
            .is_some_and(|name| eq_ci(&name, word));
        if !matched {
            self.pos = save;
            return None;
        }
        Some(self.take_function()?.2)
    }

    pub(crate) fn skip_line_names(&mut self) -> Option<bool> {
        if !self.at_line_names() {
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
        matches!(token.kind, TokenKind::Function).then_some(())?;
        let name = self.function_name_at(self.pos)?;
        let (mut depth, mut close) = (1usize, self.pos + 1);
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
    fn parse_line_names(&mut self, excluded: &[&str]) -> Option<String> {
        self.skip_ws();
        matches!(self.kind_at(self.pos), Some(TokenKind::LBracket)).then_some(())?;
        self.pos += 1;
        let mut names = String::new();
        loop {
            self.skip_ws();
            if matches!(self.kind_at(self.pos), Some(TokenKind::RBracket)) {
                self.pos += 1;
                return Some(names);
            }
            let name = self.ident_at(self.pos)?.into_owned();
            is_custom_ident(&name, excluded).then_some(())?;
            self.pos += 1;
            if !names.is_empty() {
                names.push(' ');
            }
            names.push_str(&name);
        }
    }

    fn take_length_component(
        &mut self,
        ctx: &EvalContext,
        limits: &StyleLimits,
    ) -> Option<TrackLength> {
        self.skip_ws();
        let token = self.token_at(self.pos)?;
        let function = matches!(token.kind, TokenKind::Function);
        let numeric = matches!(
            token.kind,
            TokenKind::Dimension { .. } | TokenKind::Percentage(_) | TokenKind::Number { .. }
        );
        (function || numeric).then_some(())?;
        let raw = if function {
            self.take_function()?.1
        } else {
            let raw = self.text(token);
            self.pos += 1;
            raw
        };
        let value = parse_length_or_pct_tree(raw, ctx, limits)?;
        Some(match value {
            CalcLength::Px(px) if px.is_finite() && (function || px >= 0.0) => {
                TrackLength::Px(if function { px.max(0.0) } else { px })
            }
            CalcLength::Pct(pct) if pct.is_finite() && (function || pct >= 0.0) => {
                TrackLength::Pct(if function { pct.max(0.0) } else { pct })
            }
            CalcLength::Calc { px, pct } if px.is_finite() && pct.is_finite() => {
                TrackLength::Calc { px, pct }
            }
            CalcLength::Expr(node) => {
                let node = if function { node.non_negative() } else { node };
                TrackLength::Expr(Box::new(node))
            }
            _ => return None,
        })
    }

    #[inline(never)]
    fn parse_breadth(
        &mut self,
        ctx: &EvalContext,
        limits: &StyleLimits,
    ) -> Option<GridTrackBreadth> {
        if let Some(index) = self.eat_keyword_in(&["auto", "min-content", "max-content"]) {
            return Some(match index {
                0 => Auto,
                1 => MinContent,
                _ => MaxContent,
            });
        }
        let token = self.token_at(self.pos)?;
        if let TokenKind::Dimension {
            value,
            unit_start,
            unit_end,
        } = token.kind
        {
            let unit = self.src.get(unit_start as usize..unit_end as usize)?;
            if eq_ci(unit, "fr") {
                (value.is_finite() && value >= 0.0).then_some(())?;
                self.pos += 1;
                return Some(Fr(value));
            }
        }
        match self.take_length_component(ctx, limits)? {
            TrackLength::Px(px) => Some(GridTrackBreadth::Px(px)),
            TrackLength::Pct(pct) => Some(GridTrackBreadth::Pct(pct)),
            TrackLength::Calc { px, pct } => Some(GridTrackBreadth::Calc(px, pct)),
            TrackLength::Expr(node) => Some(GridTrackBreadth::Expr(node)),
        }
    }

    #[inline(never)]
    pub(crate) fn parse_track_size(
        &mut self,
        ctx: &EvalContext,
        limits: &StyleLimits,
    ) -> Option<TrackSize> {
        if let Some(mut inner) = self.take_keyword_function("minmax") {
            let min = inner.parse_breadth(ctx, limits)?;
            (!matches!(min, Fr(_))).then_some(())?;
            inner.expect_comma()?;
            let max = inner.parse_breadth(ctx, limits)?;
            return inner.done().then_some(TrackSize::MinMax(min, max));
        }
        if let Some(mut inner) = self.take_keyword_function("fit-content") {
            let value = inner.take_length_component(ctx, limits)?;
            return inner.done().then_some(TrackSize::FitContent(value));
        }
        self.parse_breadth(ctx, limits).map(TrackSize::Single)
    }

    fn parse_repeat_count(
        &mut self,
        ctx: &EvalContext,
        limits: &StyleLimits,
    ) -> Option<TrackRepeatCount> {
        if let Some(index) = self.eat_keyword_in(&["auto-fill", "auto-fit"]) {
            return Some([TrackRepeatCount::AutoFill, TrackRepeatCount::AutoFit][index]);
        }
        let (value, _plain) = self.parse_integer(ctx, limits, true)?;
        let count = u32::try_from(value).ok()?.min(MAX_REPEAT);
        Some(TrackRepeatCount::Count(count))
    }

    fn parse_integer(
        &mut self,
        ctx: &EvalContext,
        limits: &StyleLimits,
        at_least_one: bool,
    ) -> Option<(i32, bool)> {
        self.skip_ws();
        let token = self.token_at(self.pos)?;
        let limit = MAX_REPEAT as i32;
        match token.kind {
            TokenKind::Number { is_int: true, .. } => {
                let value =
                    crate::cascade::rule_index::compiled_val::signed_int_clamped(self.text(token))?
                        .clamp(-limit, limit);
                (!at_least_one || value >= 1).then_some(())?;
                self.pos += 1;
                Some((value, true))
            }
            TokenKind::Function => {
                let (_name, raw, _inner) = self.take_function()?;
                let number = eval_number(raw, ctx, limits)?;
                let number = at_least_one
                    .then_some(1.0)
                    .map_or(number, |m| number.max(m));
                let rounded = (number + 0.5)
                    .floor()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
                    as i32;
                let value = rounded.clamp(-limit, limit);
                (!at_least_one || value >= 1).then_some(())?;
                Some((value, false))
            }
            _ => None,
        }
    }
}

fn is_custom_ident(name: &str, excluded: &[&str]) -> bool {
    const WIDE: [&str; 7] = [
        "initial",
        "inherit",
        "unset",
        "revert",
        "revert-layer",
        "revert-rule",
        "default",
    ];
    !WIDE.iter().chain(excluded).any(|word| eq_ci(name, word))
}

fn track_size_is_fixed(size: &TrackSize) -> bool {
    let fixed = |b: &GridTrackBreadth| matches!(b, Px(_) | Pct(_) | Calc(..) | Expr(_));
    match size {
        TrackSize::Single(breadth) => fixed(breadth),
        TrackSize::MinMax(min, max) => fixed(min) || (!matches!(min, Fr(_)) && fixed(max)),
        TrackSize::FitContent(_) => false,
    }
}

#[derive(Default)]
struct NameSink {
    names: Vec<String>,
    slot: usize,
}

impl NameSink {
    fn boundary(&mut self, value: &mut Value<'_>) -> Option<()> {
        let mut parsed = String::new();
        if value.at_line_names() {
            parsed = value.parse_line_names(&["span", "auto"])?;
        }
        if self.names.is_empty() && parsed.is_empty() {
            self.slot += 1;
            return Some(());
        }
        if self.names.is_empty() {
            self.names.resize(self.slot, String::new());
        }
        self.names.push(parsed);
        Some(())
    }
}

#[inline(never)]
fn parse_repeat_tracks(
    inner: &mut Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
    sink: &mut NameSink,
) -> Option<Vec<TrackSize>> {
    let mut tracks: Vec<TrackSize> = Vec::with_capacity(4);
    loop {
        sink.boundary(inner)?;
        let save = inner.pos;
        let Some(size) = inner.parse_track_size(ctx, limits) else {
            inner.pos = save;
            break;
        };
        tracks.push(size);
    }
    (!tracks.is_empty()).then_some(tracks)
}

#[inline(never)]
fn parse_track_items(
    value: &mut Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
    sink: &mut NameSink,
) -> Option<GridTrackList> {
    let mut items: Vec<TrackListItem> = Vec::with_capacity(4);
    let (mut auto_repeat, mut not_fixed) = (false, false);
    loop {
        sink.boundary(value)?;
        if let Some(mut inner) = value.take_keyword_function("repeat") {
            let count = inner.parse_repeat_count(ctx, limits)?;
            inner.expect_comma()?;
            let tracks = parse_repeat_tracks(&mut inner, ctx, limits, sink)?;
            inner.done().then_some(())?;
            let intrinsic = tracks.iter().any(|size| !track_size_is_fixed(size));
            let auto = !matches!(count, TrackRepeatCount::Count(_));
            if auto {
                (!intrinsic && !auto_repeat && !not_fixed).then_some(())?;
                auto_repeat = true;
            } else if intrinsic {
                (!auto_repeat).then_some(())?;
                not_fixed = true;
            }
            items.push(TrackListItem::Repeat(count, tracks));
            continue;
        }
        let save = value.pos;
        let Some(size) = value.parse_track_size(ctx, limits) else {
            value.pos = save;
            break;
        };
        let fixed = track_size_is_fixed(&size);
        (fixed || !auto_repeat).then_some(())?;
        not_fixed |= !fixed;
        items.push(TrackListItem::Track(size));
    }
    (!items.is_empty()).then_some(GridTrackList::Tracks(items))
}

#[inline(never)]
fn parse_subgrid_names(
    value: &mut Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut auto_fill = false;
    loop {
        if value.at_line_names() {
            names.push(value.parse_line_names(&["span", "auto"])?);
            continue;
        }
        let Some(mut inner) = value.take_keyword_function("repeat") else {
            break;
        };
        let count = inner.parse_repeat_count(ctx, limits)?;
        let auto_fill_now = matches!(count, TrackRepeatCount::AutoFill);
        let ok = !matches!(count, TrackRepeatCount::AutoFit) && !(auto_fill && auto_fill_now);
        ok.then_some(())?;
        auto_fill |= auto_fill_now;
        inner.expect_comma()?;
        let mut entry = String::from("repeat(");
        match count {
            TrackRepeatCount::Count(n) => entry.push_str(&n.to_string()),
            TrackRepeatCount::AutoFill => entry.push_str("auto-fill"),
            TrackRepeatCount::AutoFit => return None,
        }
        entry.push_str(", ");
        let mut groups = 0;
        loop {
            if inner.done() {
                break;
            }
            matches!(inner.kind_at(inner.pos), Some(TokenKind::LBracket)).then_some(())?;
            let group = inner.parse_line_names(&["span", "auto"])?;
            if groups > 0 {
                entry.push(' ');
            }
            entry.push('[');
            entry.push_str(&group);
            entry.push(']');
            groups += 1;
        }
        (groups > 0).then_some(())?;
        entry.push(')');
        names.push(entry);
    }
    Some(names)
}

#[cold]
#[inline(never)]
pub fn parse_track_list(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<GridTrackList> {
    parse_track_named(input, ctx, limits).map(|(list, _)| list)
}

pub fn parse_track_named(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<(GridTrackList, Vec<String>)> {
    with_value(input, limits, |value| {
        let (list, names) = parse_track_run(value, ctx, limits)?;
        value.done().then_some((list, names))
    })
}

/// Parse a track list without requiring the cursor to be exhausted, so a shorthand can
/// parse one `/`-separated axis and stop at the slash.
#[inline(never)]
pub(crate) fn parse_track_run(
    value: &mut Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<(GridTrackList, Vec<String>)> {
    let mut sink = NameSink::default();
    value.skip_ws();
    (!value.done()).then_some(())?;
    if value.eat_keyword("none") {
        return Some((GridTrackList::None, Vec::new()));
    }
    if value.eat_keyword("subgrid") {
        let names = parse_subgrid_names(value, ctx, limits)?;
        return Some((GridTrackList::Subgrid, names));
    }
    let list = parse_track_items(value, ctx, limits, &mut sink)?;
    Some((list, sink.names))
}

/// Parse `grid-auto-columns` / `grid-auto-rows`: one or more track sizes.
#[cold]
#[inline(never)]
pub fn parse_implicit_tracks(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<Vec<TrackSize>> {
    with_value(input, limits, |value| {
        let tracks = parse_implicit_run(value, ctx, limits)?;
        value.done().then_some(tracks)
    })
}

#[inline(never)]
pub(crate) fn parse_implicit_run(
    value: &mut Value<'_>,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<Vec<TrackSize>> {
    let mut tracks: Vec<TrackSize> = Vec::new();
    loop {
        value.skip_ws();
        if value.done() || value.at_slash() {
            break;
        }
        tracks.push(value.parse_track_size(ctx, limits)?);
    }
    if tracks.as_slice() == [TrackSize::Single(Auto)] {
        return Some(Vec::new());
    }
    (!tracks.is_empty()).then_some(tracks)
}

/// Run `f` over the tokens of `input`.
pub(crate) fn with_value<R>(
    input: &str,
    limits: &StyleLimits,
    f: impl FnOnce(&mut Value<'_>) -> Option<R>,
) -> Option<R> {
    with_tokens(input, limits, |tokens| f(&mut Value::new(input, tokens)))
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
    let (mut is_span, mut val_before_span) = (false, false);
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
            let bad = val_before_span || number.is_some() || (parsed.1 && parsed.0 == 0);
            (!bad).then_some(())?;
            number = Some(parsed);
            continue;
        }
        value.pos = save;
        value.skip_ws();
        let Some(ident) = value.ident_at(value.pos) else {
            break;
        };
        let bad = val_before_span || name.is_some() || !is_custom_ident(&ident, &["auto"]);
        (!bad).then_some(())?;
        name = Some(ident);
        value.pos += 1;
    }
    (number.is_some() || name.is_some()).then_some(())?;
    value.done().then_some(())?;
    let name = name.map(Cow::into_owned);
    if is_span {
        let count = match number {
            None => 1,
            Some((num, true)) => (num >= 1).then_some(num)?,
            Some((num, _)) => num.max(1),
        };
        let count = u32::try_from(count.clamp(1, MAX_REPEAT as i32)).ok()?;
        return Some(match name {
            Some(name) => GridLine::SpanNamed(count, name),
            None => GridLine::Span(count),
        });
    }
    match (number, name) {
        (None, Some(name)) | (Some((0, _)), Some(name)) => Some(GridLine::Named(name, None)),
        (Some((0, _)), None) => Some(GridLine::Auto),
        (Some((num, _)), Some(name)) => Some(GridLine::Named(name, Some(num))),
        (Some((num, _)), None) => Some(GridLine::Number(num)),
        (None, None) => None,
    }
}

/// Parse one `<grid-line>` with the given evaluation context.
#[cold]
#[inline(never)]
pub fn parse_grid_line_with(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<GridLine> {
    with_value(input, limits, |value| {
        parse_grid_line_value(value, ctx, limits)
    })
}

#[cfg(test)]
fn parse_grid_line(input: &str) -> Option<GridLine> {
    parse_grid_line_with(input, &EvalContext::default(), &StyleLimits::default())
}

#[cold]
#[inline(never)]
pub fn parse_grid_auto_flow(input: &str) -> Option<GridAutoFlow> {
    let mut words = input.split_ascii_whitespace();
    let (first, second) = (words.next()?, words.next());
    if words.next().is_some() {
        return None;
    }
    let dense = |word: &str| eq_ci(word, "dense");
    let flow = match (first, second) {
        (word, None) if eq_ci(word, "row") => GridAutoFlow::Row,
        (word, None) if eq_ci(word, "column") => GridAutoFlow::Column,
        (word, None) if dense(word) => GridAutoFlow::RowDense,
        (a, Some(b)) if (eq_ci(a, "row") && dense(b)) || (dense(a) && eq_ci(b, "row")) => {
            GridAutoFlow::RowDense
        }
        (a, Some(b)) if (eq_ci(a, "column") && dense(b)) || (dense(a) && eq_ci(b, "column")) => {
            GridAutoFlow::ColumnDense
        }
        _ => return None,
    };
    Some(flow)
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
    let end = text.find(|c: char| !is_area_name_code_point(c));
    let end = end.unwrap_or(text.len());
    *rest = text.get(end..).unwrap_or("");
    AreaCell::Cell(text.get(..end))
}

struct Extent {
    name: String,
    r0: u32,
    c0: u32,
    r1: u32,
    c1: u32,
    cells: u32,
}

/// Build areas from decoded rows; None unless every row is the same width and each
/// name fills its bounding box.
#[inline(never)]
pub(crate) fn areas_from_rows(rows: &[String]) -> Option<(Vec<GridTemplateArea>, u32, u32)> {
    let mut extents: Vec<Extent> = Vec::new();
    let mut slots: TextMap<&str, usize> = TextMap::default();
    let mut width = 0usize;
    for (index, row) in rows.iter().enumerate() {
        let line = u32::try_from(index + 1).ok()?;
        let (mut rest, mut column) = (row.as_str(), 0u32);
        loop {
            let cell = match next_area_cell(&mut rest) {
                AreaCell::End => break,
                AreaCell::Invalid => return None,
                AreaCell::Cell(cell) => cell,
            };
            column = column.checked_add(1)?;
            let Some(name) = cell else { continue };
            let slot = match slots.get(name) {
                Some(&slot) => slot,
                None => {
                    let slot = extents.len();
                    extents.push(Extent {
                        name: name.to_owned(),
                        r0: line,
                        c0: column,
                        r1: line,
                        c1: column,
                        cells: 0,
                    });
                    slots.insert(name, slot);
                    slot
                }
            };
            let extent = extents.get_mut(slot)?;
            extent.r0 = extent.r0.min(line);
            extent.c0 = extent.c0.min(column);
            extent.r1 = extent.r1.max(line);
            extent.c1 = extent.c1.max(column);
            extent.cells = extent.cells.checked_add(1)?;
        }
        (column != 0).then_some(())?;
        let count = column as usize;
        if index == 0 {
            width = count;
        }
        (width == count).then_some(())?;
    }
    let mut areas = Vec::with_capacity(extents.len());
    for extent in &extents {
        let row_span = extent.r1 - extent.r0 + 1;
        let col_span = extent.c1 - extent.c0 + 1;
        (row_span.checked_mul(col_span)? == extent.cells).then_some(())?;
        let area = GridTemplateArea {
            name: extent.name.clone(),
            row_start: extent.r0,
            row_end: extent.r1.checked_add(1)?,
            col_start: extent.c0,
            col_end: extent.c1.checked_add(1)?,
        };
        areas.push(area);
    }
    Some((areas, rows.len() as u32, width as u32))
}

pub(crate) fn decode_string(raw: &str) -> Option<String> {
    let quote = *raw.as_bytes().first()?;
    let inner = raw
        .strip_prefix(quote as char)?
        .strip_suffix(quote as char)?;
    Some(unescape_css(inner).into_owned())
}

#[cold]
#[inline(never)]
pub fn parse_grid_template_areas(
    input: &str,
    limits: &StyleLimits,
) -> Option<(Vec<GridTemplateArea>, u32, u32)> {
    with_value(input, limits, |value| {
        if value.eat_keyword("none") {
            return value.done().then_some((Vec::new(), 0, 0));
        }
        let mut rows: Vec<String> = Vec::new();
        while !value.done() {
            let row = decode_string(value.take_string()?)?;
            rows.push(row);
        }
        (!rows.is_empty()).then_some(())?;
        areas_from_rows(&rows)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_grid_template_areas(input: &str) -> Option<Vec<GridTemplateArea>> {
        super::parse_grid_template_areas(input, &StyleLimits::default()).map(|(a, _, _)| a)
    }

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
    fn subgrid_keeps_line_names_and_repeat_counts() {
        let (c, l) = eval();
        let (list, names) = parse_track_named("subgrid [a] [] [b]", &c, &l).unwrap();
        assert_eq!(list, GridTrackList::Subgrid);
        assert_eq!(names, ["a", "", "b"].map(str::to_owned));
        let (list, names) = parse_track_named("subgrid repeat(3, [x])", &c, &l).unwrap();
        assert_eq!(list, GridTrackList::Subgrid);
        assert_eq!(names, ["repeat(3, [x])"].map(str::to_owned));
        let (list, names) = parse_track_named("subgrid repeat(auto-fill, [x])", &c, &l).unwrap();
        assert_eq!(list, GridTrackList::Subgrid);
        assert_eq!(names, ["repeat(auto-fill, [x])"].map(str::to_owned));
    }

    #[test]
    fn parses_fit_content_and_track_sizes() {
        let (c, l) = eval();
        let fit = parse_track_list("fit-content(50%)", &c, &l);
        let expected = GridTrackList::Tracks(vec![TrackListItem::Track(TrackSize::FitContent(
            TrackLength::Pct(50.0),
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
            vec![TrackListItem::Track(TrackSize::FitContent(
                TrackLength::Px(0.0)
            ))]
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
    fn repeat_count_bounds_and_bad_syntax() {
        let (c, l) = eval();
        assert_eq!(parse_track_list("repeat(0, 1fr)", &c, &l), None);
        let expected = GridTrackList::Tracks(vec![TrackListItem::Repeat(
            TrackRepeatCount::Count(10_000_000),
            vec![TrackSize::Single(GridTrackBreadth::Fr(1.0))],
        )]);
        assert_eq!(
            parse_track_list("repeat(10000000, 1fr)", &c, &l),
            Some(expected.clone())
        );
        assert_eq!(
            parse_track_list("repeat(20000000, 1fr)", &c, &l),
            Some(expected.clone())
        );
        assert_eq!(
            parse_track_list("repeat(9999999999, 1fr)", &c, &l),
            Some(expected)
        );
        assert_eq!(parse_track_list("repeat(2, repeat(2, 1fr))", &c, &l), None);
        assert_eq!(parse_track_list("repeat(auto-fill, 1fr", &c, &l), None);
    }

    #[test]
    fn grid_repeat_and_span_accept_values_above_u16_max() {
        let (c, l) = eval();
        assert!(parse_track_list("repeat(70000, 10px)", &c, &l).is_some());
        assert_eq!(parse_grid_line("span 70000"), Some(GridLine::Span(70000)));
        assert_eq!(
            parse_grid_line("span 9999999999"),
            Some(GridLine::Span(10_000_000))
        );
        assert_eq!(
            parse_grid_line("9999999999"),
            Some(GridLine::Number(10_000_000))
        );
        assert_eq!(
            parse_grid_line("-9999999999"),
            Some(GridLine::Number(-10_000_000))
        );
    }

    #[test]
    fn neg_zero_fr_accepted() {
        let (c, l) = eval();
        assert_eq!(
            parse_track_list("-0fr", &c, &l),
            Some(GridTrackList::Tracks(vec![TrackListItem::Track(
                TrackSize::Single(GridTrackBreadth::Fr(-0.0))
            )]))
        );
    }

    #[test]
    fn accepts_track_lists_over_the_old_cap() {
        let (c, l) = eval();
        let bomb = "repeat(10000, 1px) ".repeat(200);
        assert!(parse_track_list(&bomb, &c, &l).is_some());
        let many = vec!["1px"; 1025].join(" ");
        assert!(parse_track_list(&many, &c, &l).is_some());
        assert!(parse_track_list("repeat(1025, 1px)", &c, &l).is_some());
    }

    #[test]
    fn repeat_serializes_compact() {
        let (c, l) = eval();
        let list = parse_track_list("repeat(3, 10px 20px)", &c, &l).unwrap();
        let pool = crate::computed::StylePool::new();
        let text = crate::computed::serialize::fmt_grid_tracks(&pool, &list, &[]);
        assert_eq!(text, "repeat(3, 10px 20px)");
        let huge = GridTrackList::Tracks(vec![TrackListItem::Repeat(
            TrackRepeatCount::Count(10_000),
            vec![TrackSize::Single(GridTrackBreadth::Px(1.0))],
        )]);
        let expanded = crate::computed::serialize::fmt_grid_tracks(&pool, &huge, &[]);
        assert_eq!(expanded, "repeat(10000, 1px)");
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
        assert_eq!(parse_grid_line("revert-rule"), None);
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

    #[test]
    fn grid_template_areas_accept_line_numbers_above_u16_max() {
        let cols = 1025;
        let row = (0..cols)
            .map(|i| format!("a{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(parse_grid_template_areas(&format!("\"{row}\"")).is_some());
        let over = vec!["a"; usize::from(u16::MAX) + 1].join(" ");
        assert!(parse_grid_template_areas(&format!("\"{over}\"")).is_some());
        assert!(parse_grid_template_areas(&format!("\"{over}\" \"a\"")).is_none());
        let rows_at_cap = vec!["\"a\""; cols].join(" ");
        assert!(parse_grid_template_areas(&rows_at_cap).is_some());
        let rows_over = vec!["\"a\""; usize::from(u16::MAX) + 1].join(" ");
        assert!(parse_grid_template_areas(&rows_over).is_some());
    }

    #[test]
    fn implicit_tracks_keep_lists_over_the_old_cap() {
        let (ctx, limits) = eval();
        let many = vec!["1px"; 1025].join(" ");
        assert_eq!(
            parse_implicit_tracks(&many, &ctx, &limits).map(|v| v.len()),
            Some(1025)
        );
    }

    #[test]
    fn grid_template_areas_keeps_many_rows() {
        let limits = StyleLimits::default();
        let many_rows = vec!["\"a\""; 200].join(" ");
        assert_eq!(
            super::parse_grid_template_areas(&many_rows, &limits).map(|(areas, _, _)| areas.len()),
            Some(1)
        );
        assert!(
            super::parse_grid_template_areas("\"a a\" \"b c\"", &StyleLimits::default()).is_some()
        );
    }
}
