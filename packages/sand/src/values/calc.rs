// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS length units, length/percentage parsing, and calc()/min()/max()/clamp().

use std::hash::{Hash, Hasher};

use crate::limits::StyleLimits;
use smallvec::SmallVec;
use LengthUnit::*;

pub(crate) fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    s.get(prefix.len()..)
}

pub(crate) fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let start = s.len().checked_sub(suffix.len())?;
    let tail = s.get(start..)?;
    if !tail.eq_ignore_ascii_case(suffix) {
        return None;
    }
    s.get(..start)
}

/// CSS length units supported by the engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LengthUnit {
    Px,
    Em,
    Rem,
    Vw,
    Vh,
    Vmin,
    Vmax,
    Svw,
    Svh,
    Lvw,
    Lvh,
    Dvw,
    Dvh,
    Cm,
    Mm,
    Q,
    In,
    Pt,
    Pc,
    Ch,
    Ex,
    Ic,
    Cap,
    Lh,
    Rlh,
    Cqw,
    Cqh,
    Cqi,
    Cqb,
    Cqmin,
    Cqmax,
}

/// Metrics used to resolve relative lengths.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EvalContext {
    pub font_size: f32,
    pub root_font_size: f32,
    pub root_line_height: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub container_width: f32,
    pub container_height: f32,
    pub line_height: f32,
    pub sibling_index: u32,
    pub sibling_count: u32,
    pub ch_ratio: f32,
    pub ex_ratio: f32,
    pub ic_ratio: f32,
    pub cap_ratio: f32,
}

impl Default for EvalContext {
    fn default() -> Self {
        Self {
            font_size: 16.0,
            root_font_size: 16.0,
            root_line_height: 19.2,
            viewport_width: 1280.0,
            viewport_height: 720.0,
            container_width: 1280.0,
            container_height: 720.0,
            line_height: 19.2,
            sibling_index: 1,
            sibling_count: 1,
            ch_ratio: 0.5,
            ex_ratio: 0.5,
            ic_ratio: 1.0,
            cap_ratio: 0.7,
        }
    }
}

/// A length resolved to pixels, a percentage, or a px/pct linear combination.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ResolvedLengthPct {
    Px(f32),
    Pct(f32),
    Calc { px: f32, pct: f32 },
}

/// Which anchor positioning functions a property accepts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AnchorFunctions {
    pub anchor: bool,
    pub anchor_size: bool,
}

/// Keyword sides of the `anchor()` function.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AnchorSideKeyword {
    Inside,
    Outside,
    Top,
    Left,
    Right,
    Bottom,
    Start,
    End,
    SelfStart,
    SelfEnd,
    Center,
}

impl AnchorSideKeyword {
    fn parse(word: &str) -> Option<Self> {
        let keyword = match word {
            "inside" => Self::Inside,
            "outside" => Self::Outside,
            "top" => Self::Top,
            "left" => Self::Left,
            "right" => Self::Right,
            "bottom" => Self::Bottom,
            "start" => Self::Start,
            "end" => Self::End,
            "self-start" => Self::SelfStart,
            "self-end" => Self::SelfEnd,
            "center" => Self::Center,
            _ => return None,
        };
        Some(keyword)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inside => "inside",
            Self::Outside => "outside",
            Self::Top => "top",
            Self::Left => "left",
            Self::Right => "right",
            Self::Bottom => "bottom",
            Self::Start => "start",
            Self::End => "end",
            Self::SelfStart => "self-start",
            Self::SelfEnd => "self-end",
            Self::Center => "center",
        }
    }
}

/// Side of the anchor element selected by `anchor()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorSide {
    Keyword(AnchorSideKeyword),
    Percentage(f32),
}

impl AnchorSide {
    fn hash_calc<H: Hasher>(&self, state: &mut H) {
        match *self {
            Self::Keyword(keyword) => {
                0u8.hash(state);
                keyword.hash(state);
            }
            Self::Percentage(pct) => {
                1u8.hash(state);
                canon(pct).to_bits().hash(state);
            }
        }
    }
}

/// Parsed `anchor()` function.
#[derive(Clone, Debug, PartialEq)]
pub struct AnchorFunction {
    pub target: Option<Box<str>>,
    pub side: AnchorSide,
    pub fallback: Option<Box<CalcNode>>,
}

/// Size keywords of the `anchor-size()` function.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AnchorSizeKeyword {
    Width,
    Height,
    Block,
    Inline,
    SelfBlock,
    SelfInline,
}

impl AnchorSizeKeyword {
    fn parse(word: &str) -> Option<Self> {
        let keyword = match word {
            "width" => Self::Width,
            "height" => Self::Height,
            "block" => Self::Block,
            "inline" => Self::Inline,
            "self-block" => Self::SelfBlock,
            "self-inline" => Self::SelfInline,
            _ => return None,
        };
        Some(keyword)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Width => "width",
            Self::Height => "height",
            Self::Block => "block",
            Self::Inline => "inline",
            Self::SelfBlock => "self-block",
            Self::SelfInline => "self-inline",
        }
    }
}

/// Parsed `anchor-size()` function.
#[derive(Clone, Debug, PartialEq)]
pub struct AnchorSizeFunction {
    pub target: Option<Box<str>>,
    pub size: Option<AnchorSizeKeyword>,
    pub fallback: Option<Box<CalcNode>>,
}

/// A basis-dependent length expression for min()/max()/clamp() over px and percentages.
#[derive(Clone, Debug, PartialEq)]
pub enum CalcNode {
    Linear { px: f32, pct: f32 },
    Min(Vec<CalcNode>),
    Max(Vec<CalcNode>),
    Sum(Vec<CalcNode>),
    Scale { factor: f32, child: Box<CalcNode> },
    Anchor(Box<AnchorFunction>),
    AnchorSize(Box<AnchorSizeFunction>),
}

impl Eq for CalcNode {}

impl Hash for CalcNode {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Linear { px, pct } => {
                px.to_bits().hash(state);
                pct.to_bits().hash(state);
            }
            Self::Min(items) | Self::Max(items) | Self::Sum(items) => items.hash(state),
            Self::Scale { factor, child } => {
                factor.to_bits().hash(state);
                child.hash(state);
            }
            Self::Anchor(anchor) => {
                anchor.target.hash(state);
                anchor.side.hash_calc(state);
                anchor.fallback.hash(state);
            }
            Self::AnchorSize(anchor) => {
                anchor.target.hash(state);
                anchor.size.hash(state);
                anchor.fallback.hash(state);
            }
        }
    }
}

impl CalcNode {
    /// Resolve against a percentage basis in pixels.
    pub fn resolve(&self, basis_px: f32) -> f32 {
        match self {
            Self::Linear { px, pct } => px + pct * basis_px / 100.0,
            Self::Min(items) => items.iter().fold(f32::INFINITY, |best, child| {
                best.min(child.resolve(basis_px))
            }),
            Self::Max(items) => items.iter().fold(f32::NEG_INFINITY, |best, child| {
                best.max(child.resolve(basis_px))
            }),
            Self::Sum(items) => items.iter().map(|child| child.resolve(basis_px)).sum(),
            Self::Scale { factor, child } => factor * child.resolve(basis_px),
            Self::Anchor(anchor) => anchor
                .fallback
                .as_ref()
                .map_or(0.0, |fallback| fallback.resolve(basis_px)),
            Self::AnchorSize(anchor) => anchor
                .fallback
                .as_ref()
                .map_or(0.0, |fallback| fallback.resolve(basis_px)),
        }
    }

    /// Clamp to zero, for properties that do not allow negative values.
    pub(crate) fn non_negative(self) -> Self {
        let zero = Self::Linear { px: 0.0, pct: 0.0 };
        Self::Max(vec![zero, self])
    }

    fn node_count(&self) -> usize {
        match self {
            Self::Linear { .. } => 1,
            Self::Min(items) | Self::Max(items) | Self::Sum(items) => {
                1 + items.iter().map(Self::node_count).sum::<usize>()
            }
            Self::Scale { child, .. } => 1 + child.node_count(),
            Self::Anchor(anchor) => {
                1 + anchor
                    .fallback
                    .as_ref()
                    .map_or(0, |fallback| fallback.node_count())
            }
            Self::AnchorSize(anchor) => {
                1 + anchor
                    .fallback
                    .as_ref()
                    .map_or(0, |fallback| fallback.node_count())
            }
        }
    }

    fn fits(&self, max_nodes: usize, max_depth: usize) -> bool {
        fn walk(
            node: &CalcNode,
            depth: usize,
            max_nodes: usize,
            max_depth: usize,
            count: &mut usize,
        ) -> bool {
            if depth > max_depth {
                return false;
            }
            *count += 1;
            if *count > max_nodes {
                return false;
            }
            match node {
                CalcNode::Linear { .. } => true,
                CalcNode::Min(items) | CalcNode::Max(items) | CalcNode::Sum(items) => items
                    .iter()
                    .all(|child| walk(child, depth + 1, max_nodes, max_depth, count)),
                CalcNode::Scale { child, .. } => {
                    walk(child, depth + 1, max_nodes, max_depth, count)
                }
                CalcNode::Anchor(anchor) => anchor
                    .fallback
                    .as_ref()
                    .is_none_or(|child| walk(child, depth + 1, max_nodes, max_depth, count)),
                CalcNode::AnchorSize(anchor) => anchor
                    .fallback
                    .as_ref()
                    .is_none_or(|child| walk(child, depth + 1, max_nodes, max_depth, count)),
            }
        }
        let mut count = 0;
        walk(self, 1, max_nodes, max_depth, &mut count)
    }
}

/// Result of evaluating a length-percentage expression, including unresolved trees.
#[derive(Clone, Debug, PartialEq)]
pub enum CalcLength {
    Px(f32),
    Pct(f32),
    Calc { px: f32, pct: f32 },
    Expr(CalcNode),
}

impl CalcLength {
    fn into_resolved(self) -> Option<ResolvedLengthPct> {
        match self {
            Self::Px(px) => Some(ResolvedLengthPct::Px(px)),
            Self::Pct(pct) => Some(ResolvedLengthPct::Pct(pct)),
            Self::Calc { px, pct } => Some(ResolvedLengthPct::Calc { px, pct }),
            Self::Expr(_) => None,
        }
    }
}

/// Parse a length or percentage, delegating math functions to eval_calc.
pub fn parse_length_or_pct(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<ResolvedLengthPct> {
    parse_length_or_pct_tree(input, ctx, limits)?.into_resolved()
}

/// Evaluate calc(), min(), max(), or clamp() with a px/percentage basis.
pub fn eval_calc(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<ResolvedLengthPct> {
    eval_calc_tree(input, ctx, limits)?.into_resolved()
}

/// Parse a length or percentage, keeping undecided min()/max() as a tree.
pub fn parse_length_or_pct_tree(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<CalcLength> {
    parse_length_or_pct_tree_with(input, ctx, limits, AnchorFunctions::default())
}

/// Parse a length or percentage, allowing the requested anchor functions.
pub fn parse_length_or_pct_tree_with(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    anchors: AnchorFunctions,
) -> Option<CalcLength> {
    let trimmed = input.trim_ascii();
    let mut expr = trimmed;
    loop {
        if let Some(raw) = expr.strip_suffix('%') {
            if let Some(pct) = parse_css_number(raw.trim_ascii()) {
                let pct = pct as f32;
                if pct.is_finite() {
                    return Some(CalcLength::Pct(pct));
                }
            }
            break;
        }
        let is_calc = expr
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("calc("))
            && expr.ends_with(')');
        if !is_calc {
            break;
        }
        expr = expr[5..expr.len() - 1].trim_ascii();
    }
    eval_calc_tree_anchors(trimmed, ctx, limits, anchors)
}

/// Evaluate a math expression, keeping undecided min()/max() as a tree.
pub fn eval_calc_tree(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<CalcLength> {
    eval_calc_tree_anchors(input, ctx, limits, AnchorFunctions::default())
}

fn eval_calc_tree_anchors(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    anchors: AnchorFunctions,
) -> Option<CalcLength> {
    let trimmed = input.trim_ascii();
    let value = eval_quantity_with(trimmed, ctx, limits, anchors)?;
    let plain_calc = trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("calc("));
    if plain_calc && matches!(value, Quantity::Num(_)) {
        return None;
    }
    into_calc_length(value)
}

fn normalize_number(v: f64) -> f64 {
    let v = if v.is_nan() { 0.0 } else { v };
    v.clamp(f64::from(f32::MIN), f64::from(f32::MAX))
}
fn is_math_function(input: &str) -> bool {
    input
        .split_once('(')
        .is_some_and(|(name, _)| parse_func_name(name.trim_ascii()).is_some())
}

pub(crate) fn parse_css_number(text: &str) -> Option<f64> {
    let (num, after) = split_number_unit(text)?;
    (after.is_empty() && num.is_finite()).then_some(num)
}

/// Evaluate a math expression to a finite number, accepting plain numeric input.
/// Refuses any expression that carries a unit.
pub fn eval_number(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f64> {
    let trimmed = input.trim_ascii();
    if let Some(num) = parse_css_number(trimmed) {
        return Some(num);
    }
    if !is_math_function(trimmed) {
        return None;
    }
    match eval_quantity(trimmed, ctx, limits)? {
        Quantity::Num(n) => Some(normalize_number(n)),
        _ => None,
    }
}

pub fn eval_number_or_percentage(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f64> {
    let trimmed = input.trim_ascii();
    if let Some(raw) = trimmed.strip_suffix('%') {
        return parse_css_number(raw.trim_ascii()).map(|pct| normalize_number(pct / 100.0));
    }
    if let Some(num) = parse_css_number(trimmed) {
        return Some(num);
    }
    if !is_math_function(trimmed) {
        return None;
    }
    match eval_quantity(trimmed, ctx, limits)? {
        Quantity::Num(n) => Some(normalize_number(n)),
        Quantity::Len { px, pct } if px == 0.0 && !pct.is_nan() => {
            Some(normalize_number(pct / 100.0))
        }
        _ => None,
    }
}

/// Evaluate a <time> expression to seconds; refuses numbers and other units.
pub fn eval_time(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    match eval_quantity(input.trim_ascii(), ctx, limits)? {
        Quantity::Time(seconds) => Some(normalize_number(seconds) as f32),
        _ => None,
    }
}

pub(crate) fn eval_number_constant(input: &str, limits: &StyleLimits) -> Option<f64> {
    let trimmed = input.trim_ascii();
    if !is_math_function(trimmed) {
        return None;
    }
    let toks = lex(trimmed, limits)?;
    if toks.iter().any(|tok| {
        matches!(tok, Tok::Num(_, Some(_)) | Tok::Pct(_))
            || matches!(tok, Tok::Kw(name) if *name == "size")
    }) {
        return None;
    }
    eval_number(trimmed, &EvalContext::default(), limits)
}
fn parse_simple_token(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<Quantity> {
    if limits.max_calc_nodes == 0 || input.is_empty() {
        return None;
    }
    let (num, after) = split_number_unit(input)?;
    if after.is_empty() {
        return finite_num(num);
    }
    if after == "%" {
        return (num as f32)
            .is_finite()
            .then_some(Quantity::Len { px: 0.0, pct: num });
    }
    let unit = parse_unit(after)?;
    let px = num * unit_px(unit, ctx);
    (px as f32)
        .is_finite()
        .then_some(Quantity::Len { px, pct: 0.0 })
}

fn eval_quantity(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<Quantity> {
    eval_quantity_with(input, ctx, limits, AnchorFunctions::default())
}

fn eval_quantity_with(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    anchors: AnchorFunctions,
) -> Option<Quantity> {
    let trimmed = input.trim_ascii();
    if let Some(value) = parse_simple_token(trimmed, ctx, limits) {
        return Some(value);
    }
    let toks = lex(trimmed, limits)?;
    let max_nodes = limits.max_calc_nodes;
    let max_depth = (limits.max_nesting_depth as usize).min(max_nodes).min(128);
    let mut parser = Parser {
        input: trimmed,
        toks: toks.as_slice(),
        pos: 0,
        nodes: 0,
        max_nodes,
        max_depth,
        ctx,
        anchors,
        size_basis: None,
        calc_size_allowed: single_calc_size(&toks),
    };
    let value = parser.parse_bp(0, 0)?;
    (parser.pos == toks.len()).then_some(())?;
    if let Quantity::Expr(node) = &value {
        node.fits(max_nodes, max_depth).then_some(())?;
    }
    Some(value)
}

const UNIT_NAMES: [(&str, LengthUnit); 31] = [
    ("px", Px),
    ("em", Em),
    ("rem", Rem),
    ("vw", Vw),
    ("vh", Vh),
    ("vmin", Vmin),
    ("vmax", Vmax),
    ("svw", Svw),
    ("svh", Svh),
    ("lvw", Lvw),
    ("lvh", Lvh),
    ("dvw", Dvw),
    ("dvh", Dvh),
    ("cm", Cm),
    ("mm", Mm),
    ("q", Q),
    ("in", In),
    ("pt", Pt),
    ("pc", Pc),
    ("ch", Ch),
    ("ex", Ex),
    ("ic", Ic),
    ("cap", Cap),
    ("lh", Lh),
    ("rlh", Rlh),
    ("cqw", Cqw),
    ("cqh", Cqh),
    ("cqi", Cqi),
    ("cqb", Cqb),
    ("cqmin", Cqmin),
    ("cqmax", Cqmax),
];

fn parse_unit(unit: &str) -> Option<LengthUnit> {
    UNIT_NAMES
        .iter()
        .find_map(|&(name, value)| unit.eq_ignore_ascii_case(name).then_some(value))
}

fn unit_px(unit: LengthUnit, ctx: &EvalContext) -> f64 {
    let vw = f64::from(ctx.viewport_width) / 100.0;
    let vh = f64::from(ctx.viewport_height) / 100.0;
    let cqw = f64::from(ctx.container_width) / 100.0;
    let cqh = f64::from(ctx.container_height) / 100.0;
    let font = f64::from(ctx.font_size);
    match unit {
        Px => 1.0,
        Em => font,
        Rem => f64::from(ctx.root_font_size),
        Vw | Svw | Lvw | Dvw => vw,
        Vh | Svh | Lvh | Dvh => vh,
        Vmin => vw.min(vh),
        Vmax => vw.max(vh),
        Cm => 96.0 / 2.54,
        Mm => 96.0 / 25.4,
        Q => 96.0 / 101.6,
        In => 96.0,
        Pt => 96.0 / 72.0,
        Pc => 16.0,
        Ch => font * f64::from(ctx.ch_ratio),
        Ex => font * f64::from(ctx.ex_ratio),
        Ic => font * f64::from(ctx.ic_ratio),
        Cap => font * f64::from(ctx.cap_ratio),
        Lh => f64::from(ctx.line_height),
        Rlh => f64::from(ctx.root_line_height),
        Cqw | Cqi => cqw,
        Cqh | Cqb => cqh,
        Cqmin => cqw.min(cqh),
        Cqmax => cqw.max(cqh),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[rustfmt::skip]
enum FuncKind {
    Calc, Min, Max, Clamp, Round, Mod, Rem, Hypot, Log, Abs, Sign, CalcSize,
    Sin, Cos, Tan, Asin, Acos, Atan, Atan2, Pow, Sqrt, Exp, Anchor, AnchorSize,
    SiblingIndex, SiblingCount,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[rustfmt::skip]
enum Tok {
    Num(f64, Option<LengthUnit>), Angle(f64), Time(f64), Pct(f64),
    Func(FuncKind), Kw(&'static str), Sym(u8), Dashed(u32, u32),
}

#[rustfmt::skip]
const ANGLE_UNITS: [(&str, f64); 4] = [
    ("deg", 1.0), ("rad", 180.0 / std::f64::consts::PI),
    ("grad", 0.9), ("turn", 360.0),
];

fn parse_angle(unit: &str) -> Option<f64> {
    ANGLE_UNITS
        .iter()
        .find_map(|&(name, f)| unit.eq_ignore_ascii_case(name).then_some(f))
}

fn parse_time(unit: &str) -> Option<f64> {
    if unit.eq_ignore_ascii_case("s") {
        Some(1.0)
    } else if unit.eq_ignore_ascii_case("ms") {
        Some(0.001)
    } else {
        None
    }
}

#[rustfmt::skip]
const KEYWORDS: [(&str, Tok); 32] = [
    ("pi", Tok::Num(std::f64::consts::PI, None)), ("e", Tok::Num(std::f64::consts::E, None)),
    ("nan", Tok::Num(f64::NAN, None)), ("infinity", Tok::Num(f64::INFINITY, None)),
    ("nearest", Tok::Kw("nearest")), ("up", Tok::Kw("up")), ("down", Tok::Kw("down")),
    ("to-zero", Tok::Kw("to-zero")), ("auto", Tok::Kw("auto")), ("fit-content", Tok::Kw("fit-content")),
    ("min-content", Tok::Kw("min-content")), ("max-content", Tok::Kw("max-content")),
    ("size", Tok::Kw("size")), ("none", Tok::Kw("none")), ("stretch", Tok::Kw("stretch")),
    ("inside", Tok::Kw("inside")), ("outside", Tok::Kw("outside")), ("top", Tok::Kw("top")),
    ("left", Tok::Kw("left")), ("right", Tok::Kw("right")), ("bottom", Tok::Kw("bottom")),
    ("start", Tok::Kw("start")), ("end", Tok::Kw("end")), ("self-start", Tok::Kw("self-start")),
    ("self-end", Tok::Kw("self-end")), ("center", Tok::Kw("center")), ("width", Tok::Kw("width")),
    ("height", Tok::Kw("height")), ("block", Tok::Kw("block")), ("inline", Tok::Kw("inline")),
    ("self-block", Tok::Kw("self-block")), ("self-inline", Tok::Kw("self-inline")),
];

fn parse_keyword_tok(name: &str) -> Option<Tok> {
    KEYWORDS
        .iter()
        .find_map(|&(word, tok)| name.eq_ignore_ascii_case(word).then_some(tok))
}

#[rustfmt::skip]
const FUNC_NAMES: [(&str, FuncKind); 26] = [
    ("calc", FuncKind::Calc), ("min", FuncKind::Min), ("max", FuncKind::Max), ("clamp", FuncKind::Clamp),
    ("round", FuncKind::Round), ("mod", FuncKind::Mod), ("rem", FuncKind::Rem), ("sin", FuncKind::Sin),
    ("cos", FuncKind::Cos), ("tan", FuncKind::Tan), ("asin", FuncKind::Asin), ("acos", FuncKind::Acos),
    ("atan", FuncKind::Atan), ("atan2", FuncKind::Atan2), ("pow", FuncKind::Pow), ("sqrt", FuncKind::Sqrt),
    ("hypot", FuncKind::Hypot), ("log", FuncKind::Log), ("exp", FuncKind::Exp), ("abs", FuncKind::Abs),
    ("sign", FuncKind::Sign), ("calc-size", FuncKind::CalcSize), ("anchor", FuncKind::Anchor),
    ("anchor-size", FuncKind::AnchorSize), ("sibling-index", FuncKind::SiblingIndex),
    ("sibling-count", FuncKind::SiblingCount),
];

fn parse_func_name(name: &str) -> Option<FuncKind> {
    FUNC_NAMES
        .iter()
        .find_map(|&(word, kind)| name.eq_ignore_ascii_case(word).then_some(kind))
}

fn split_number_unit(s: &str) -> Option<(f64, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    if matches!(bytes.first().copied(), Some(b'+' | b'-')) {
        i += 1;
    }
    let mut digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
        if i == frac_start {
            return None;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let save = i;
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            i = save;
        }
    }
    let num = s.get(..i)?.parse::<f64>().ok()?;
    num.is_finite().then_some((num, s.get(i..)?))
}

#[rustfmt::skip]
fn lex(input: &str, limits: &StyleLimits) -> Option<SmallVec<[Tok; 8]>> {
    let bytes = input.as_bytes();
    let mut toks: SmallVec<[Tok; 8]> = SmallVec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let rest = input.get(i + 2..)?;
            i = rest.find("*/").map_or(bytes.len(), |end| i + 2 + end + 2);
            continue;
        }
        if toks.len() > limits.max_tokens {
            return None;
        }
        if c == b'-' && bytes.get(i + 1) == Some(&b'-') {
            let start = i;
            i += 2;
            let name_start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_'))
            {
                i += 1;
            }
            if i == name_start {
                return None;
            }
            toks.push(Tok::Dashed(start as u32, i as u32));
            continue;
        }
        if matches!(c, b'(' | b')' | b',' | b'+' | b'-' | b'*' | b'/') {
            toks.push(Tok::Sym(c));
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || c == b'.' {
            let rest = input.get(i..)?;
            let (num, after) = split_number_unit(rest)?;
            i += rest.len() - after.len();
            if after.starts_with('%') {
                toks.push(Tok::Pct(num));
                i += 1;
                continue;
            }
            let unit_len = after.bytes().take_while(u8::is_ascii_alphabetic).count();
            let unit_text = after.get(..unit_len)?;
            if let Some(factor) = parse_angle(unit_text) {
                toks.push(Tok::Angle(num * factor));
                i += unit_len;
                continue;
            }
            if let Some(factor) = parse_time(unit_text) {
                toks.push(Tok::Time(num * factor));
                i += unit_len;
                continue;
            }
            let unit = match unit_len {
                0 => None,
                _ => Some(parse_unit(unit_text)?),
            };
            toks.push(Tok::Num(num, unit));
            i += unit_len;
            continue;
        }
        if c.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            let name = input.get(start..i)?;
            if bytes.get(i) != Some(&b'(') {
                toks.push(parse_keyword_tok(name)?);
                continue;
            }
            i += 1;
            toks.push(Tok::Func(parse_func_name(name)?));
            continue;
        }
        return None;
    }
    Some(toks)
}

#[derive(Clone, Debug)]
enum Quantity {
    Num(f64),
    Angle(f64),
    Time(f64),
    Len { px: f64, pct: f64 },
    Expr(Box<CalcNode>),
}

impl Quantity {
    fn calc_node_count(&self) -> usize {
        match self {
            Self::Expr(node) => node.node_count(),
            Self::Num(_) | Self::Angle(_) | Self::Time(_) | Self::Len { .. } => 0,
        }
    }

    fn is_nan(&self) -> bool {
        match self {
            Self::Num(v) | Self::Angle(v) | Self::Time(v) => v.is_nan(),
            Self::Len { px, pct } => px.is_nan() || pct.is_nan(),
            Self::Expr(_) => false,
        }
    }
}

fn finite_num(v: f64) -> Option<Quantity> {
    Some(Quantity::Num(v))
}

fn finite_time(v: f64) -> Option<Quantity> {
    Some(Quantity::Time(v))
}

fn finite_len(px: f64, pct: f64) -> Option<Quantity> {
    Some(Quantity::Len { px, pct })
}

fn canon(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn clamp_f32(value: f64) -> f32 {
    let value = if value.is_nan() { 0.0 } else { value };
    canon(value.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32)
}

fn linear_node(px: f64, pct: f64) -> Option<CalcNode> {
    Some(CalcNode::Linear {
        px: clamp_f32(px),
        pct: clamp_f32(pct),
    })
}

fn to_node(q: Quantity) -> Option<CalcNode> {
    match q {
        Quantity::Len { px, pct } => linear_node(px, pct),
        Quantity::Expr(node) => Some(*node),
        Quantity::Num(_) | Quantity::Angle(_) | Quantity::Time(_) => None,
    }
}

fn quantity_from_node(node: CalcNode) -> Option<Quantity> {
    match node {
        CalcNode::Linear { px, pct } => finite_len(f64::from(px), f64::from(pct)),
        other => Some(Quantity::Expr(Box::new(other))),
    }
}

fn combine_minmax(a: CalcNode, b: CalcNode, want_min: bool) -> Option<Quantity> {
    if a == b {
        return quantity_from_node(a);
    }
    let mut items = Vec::new();
    for node in [a, b] {
        match (want_min, node) {
            (true, CalcNode::Min(mut inner)) => items.append(&mut inner),
            (false, CalcNode::Max(mut inner)) => items.append(&mut inner),
            (_, other) => items.push(other),
        }
    }
    let node = if want_min {
        CalcNode::Min(items)
    } else {
        CalcNode::Max(items)
    };
    Some(Quantity::Expr(Box::new(node)))
}

fn collect_sum(
    node: CalcNode,
    parts: &mut Vec<CalcNode>,
    px: &mut f64,
    pct: &mut f64,
    has_linear: &mut bool,
) -> Option<()> {
    match node {
        CalcNode::Sum(items) => {
            for item in items {
                collect_sum(item, parts, px, pct, has_linear)?;
            }
            Some(())
        }
        CalcNode::Linear { px: p, pct: q } => {
            *px += f64::from(p);
            *pct += f64::from(q);
            *has_linear = true;
            Some(())
        }
        other => {
            parts.push(other);
            Some(())
        }
    }
}

fn sum_nodes(a: CalcNode, b: CalcNode) -> Option<Quantity> {
    let mut parts = Vec::new();
    let (mut px, mut pct, mut has_linear) = (0.0, 0.0, false);
    collect_sum(a, &mut parts, &mut px, &mut pct, &mut has_linear)?;
    collect_sum(b, &mut parts, &mut px, &mut pct, &mut has_linear)?;
    if has_linear && (px != 0.0 || pct != 0.0) {
        parts.insert(0, linear_node(px, pct)?);
    }
    match parts.len() {
        0 => finite_len(0.0, 0.0),
        1 => quantity_from_node(parts.pop()?),
        _ => Some(Quantity::Expr(Box::new(CalcNode::Sum(parts)))),
    }
}

fn neg_node(node: CalcNode) -> Option<CalcNode> {
    match node {
        CalcNode::Linear { px, pct } => linear_node(-f64::from(px), -f64::from(pct)),
        CalcNode::Scale { factor, child } => Some(CalcNode::Scale {
            factor: canon(-factor),
            child,
        }),
        other => Some(CalcNode::Scale {
            factor: -1.0,
            child: Box::new(other),
        }),
    }
}

fn scale_node(node: CalcNode, factor: f64) -> Option<Quantity> {
    if factor == 0.0 {
        return finite_len(0.0, 0.0);
    }
    if factor == 1.0 {
        return quantity_from_node(node);
    }
    let factor_f32 = clamp_f32(factor);
    match node {
        CalcNode::Linear { px, pct } => finite_len(f64::from(px) * factor, f64::from(pct) * factor),
        CalcNode::Scale {
            factor: inner,
            child,
        } => scale_node(*child, f64::from(inner) * factor),
        other => Some(Quantity::Expr(Box::new(CalcNode::Scale {
            factor: factor_f32,
            child: Box::new(other),
        }))),
    }
}

fn neg(q: Quantity) -> Option<Quantity> {
    match q {
        Quantity::Num(v) => finite_num(-v),
        Quantity::Angle(v) => Some(Quantity::Angle(-v)),
        Quantity::Time(v) => finite_time(-v),
        Quantity::Len { px, pct } => finite_len(-px, -pct),
        Quantity::Expr(node) => quantity_from_node(neg_node(*node)?),
    }
}

fn apply(op: u8, a: Quantity, b: Quantity) -> Option<Quantity> {
    match (op, a, b) {
        (b'+', Quantity::Num(x), Quantity::Num(y)) => finite_num(x + y),
        (b'+', Quantity::Angle(x), Quantity::Angle(y)) => Some(Quantity::Angle(x + y)),
        (b'+', Quantity::Time(x), Quantity::Time(y)) => finite_time(x + y),
        (b'+', Quantity::Len { px: p1, pct: q1 }, Quantity::Len { px: p2, pct: q2 }) => {
            finite_len(p1 + p2, q1 + q2)
        }
        (b'-', Quantity::Num(x), Quantity::Num(y)) => finite_num(x - y),
        (b'-', Quantity::Angle(x), Quantity::Angle(y)) => Some(Quantity::Angle(x - y)),
        (b'-', Quantity::Time(x), Quantity::Time(y)) => finite_time(x - y),
        (b'-', Quantity::Len { px: p1, pct: q1 }, Quantity::Len { px: p2, pct: q2 }) => {
            finite_len(p1 - p2, q1 - q2)
        }
        (b'*', Quantity::Num(x), Quantity::Num(y)) => finite_num(x * y),
        (b'*', Quantity::Angle(a), Quantity::Num(n))
        | (b'*', Quantity::Num(n), Quantity::Angle(a)) => Some(Quantity::Angle(a * n)),
        (b'*', Quantity::Time(x), Quantity::Num(n))
        | (b'*', Quantity::Num(n), Quantity::Time(x)) => finite_time(x * n),
        (b'*', Quantity::Len { px, pct }, Quantity::Num(n))
        | (b'*', Quantity::Num(n), Quantity::Len { px, pct }) => {
            let scale = |v: f64| if v == 0.0 { 0.0 } else { v * n };
            finite_len(scale(px), scale(pct))
        }
        (b'/', Quantity::Num(x), Quantity::Num(y)) => finite_num(x / y),
        (b'/', Quantity::Angle(a), Quantity::Num(y)) => Some(Quantity::Angle(a / y)),
        (b'/', Quantity::Angle(a), Quantity::Angle(b)) => finite_num(a / b),
        (b'/', Quantity::Time(x), Quantity::Num(y)) => finite_time(x / y),
        (b'/', Quantity::Time(x), Quantity::Time(y)) => finite_num(x / y),
        (b'/', Quantity::Len { px, pct }, Quantity::Num(y)) => {
            let divide = |v: f64| if v == 0.0 { 0.0 } else { v / y };
            finite_len(divide(px), divide(pct))
        }
        (b'/', Quantity::Len { px: p1, pct: q1 }, Quantity::Len { px: p2, pct: q2 }) => {
            if q1 == 0.0 && q2 == 0.0 {
                finite_num(p1 / p2)
            } else if p1 == 0.0 && p2 == 0.0 {
                finite_num(q1 / q2)
            } else {
                None
            }
        }
        (b'+', Quantity::Expr(a), b) => sum_nodes(*a, to_node(b)?),
        (b'+', a, Quantity::Expr(b)) => sum_nodes(to_node(a)?, *b),
        (b'-', Quantity::Expr(a), b) => {
            let b = neg_node(to_node(b)?)?;
            sum_nodes(*a, b)
        }
        (b'-', a, Quantity::Expr(b)) => {
            let b = neg_node(*b)?;
            sum_nodes(to_node(a)?, b)
        }
        (b'*', Quantity::Expr(node), Quantity::Num(n))
        | (b'*', Quantity::Num(n), Quantity::Expr(node)) => scale_node(*node, n),
        (b'/', Quantity::Expr(node), Quantity::Num(y)) => scale_node(*node, 1.0 / y),
        _ => None,
    }
}

fn pick(a: f64, b: f64, want_min: bool) -> f64 {
    if (a <= b) == want_min {
        a
    } else {
        b
    }
}

fn compare_pick(a: Quantity, b: Quantity, want_min: bool) -> Option<Quantity> {
    if a.is_nan() || b.is_nan() {
        return match (a, b) {
            (Quantity::Num(_), Quantity::Num(_)) => finite_num(f64::NAN),
            (Quantity::Angle(_), Quantity::Angle(_)) => Some(Quantity::Angle(f64::NAN)),
            (Quantity::Len { .. }, Quantity::Len { .. }) => finite_len(f64::NAN, 0.0),
            _ => None,
        };
    }
    match (a, b) {
        (Quantity::Num(x), Quantity::Num(y)) => finite_num(pick(x, y, want_min)),
        (Quantity::Angle(x), Quantity::Angle(y)) => Some(Quantity::Angle(pick(x, y, want_min))),
        (Quantity::Time(x), Quantity::Time(y)) => finite_time(pick(x, y, want_min)),
        (Quantity::Num(_), _) | (_, Quantity::Num(_)) => None,
        (Quantity::Angle(_), _) | (_, Quantity::Angle(_)) => None,
        (Quantity::Time(_), _) | (_, Quantity::Time(_)) => None,
        (Quantity::Len { px: p1, pct: q1 }, Quantity::Len { px: p2, pct: q2 }) => {
            if q1 == 0.0 && q2 == 0.0 {
                return finite_len(pick(p1, p2, want_min), 0.0);
            }
            if p1 == 0.0 && p2 == 0.0 {
                return finite_len(0.0, pick(q1, q2, want_min));
            }
            combine_minmax(linear_node(p1, q1)?, linear_node(p2, q2)?, want_min)
        }
        (a, b) => combine_minmax(to_node(a)?, to_node(b)?, want_min),
    }
}

fn charge_nodes(nodes: &mut usize, max_nodes: usize, extra: usize) -> Option<()> {
    *nodes = nodes.saturating_add(extra);
    (*nodes <= max_nodes).then_some(())
}

fn clone_quantity(q: &Quantity, nodes: &mut usize, max_nodes: usize) -> Option<Quantity> {
    charge_nodes(nodes, max_nodes, q.calc_node_count())?;
    Some(q.clone())
}

fn minmax(
    args: &[Quantity],
    want_min: bool,
    nodes: &mut usize,
    max_nodes: usize,
) -> Option<Quantity> {
    let mut best = clone_quantity(args.first()?, nodes, max_nodes)?;
    for arg in args.get(1..)? {
        best = compare_pick(best, clone_quantity(arg, nodes, max_nodes)?, want_min)?;
    }
    Some(best)
}

fn clamp_args(args: &[Quantity], nodes: &mut usize, max_nodes: usize) -> Option<Quantity> {
    if args.len() != 3 {
        return None;
    }
    let upper = compare_pick(
        clone_quantity(args.get(1)?, nodes, max_nodes)?,
        clone_quantity(args.get(2)?, nodes, max_nodes)?,
        true,
    )?;
    compare_pick(
        clone_quantity(args.first()?, nodes, max_nodes)?,
        upper,
        false,
    )
}

fn num_arg(q: &Quantity) -> Option<f64> {
    match q {
        Quantity::Num(v) => Some(*v),
        _ => None,
    }
}

#[rustfmt::skip]
fn unary_num(args: &[Quantity], f: impl Fn(f64) -> f64) -> Option<Quantity> {
    let [q] = args else { return None; };
    finite_num(f(num_arg(q)?))
}

#[rustfmt::skip]
fn unary_angle_num(args: &[Quantity], f: impl Fn(f64) -> f64) -> Option<Quantity> {
    let [q] = args else { return None; };
    let radians = match q {
        Quantity::Num(v) => *v,
        Quantity::Angle(degrees) => degrees.to_radians(),
        _ => return None,
    };
    finite_num(f(radians))
}

#[rustfmt::skip]
fn binary_map(a: &Quantity, b: &Quantity, f: impl Fn(f64, f64) -> Option<f64>) -> Option<Quantity> {
    match (a, b) {
        (Quantity::Num(x), Quantity::Num(y)) => finite_num(f(*x, *y)?),
        (Quantity::Angle(x), Quantity::Angle(y)) => Some(Quantity::Angle(f(*x, *y)?)),
        (Quantity::Time(x), Quantity::Time(y)) => finite_time(f(*x, *y)?),
        (Quantity::Len { px: x, pct: p }, Quantity::Len { px: y, pct: q }) if *p == 0.0 && *q == 0.0 => finite_len(f(*x, *y)?, 0.0),
        _ => None,
    }
}

#[rustfmt::skip]
fn binary_quantity(args: &[Quantity], f: impl Fn(f64, f64) -> Option<f64>) -> Option<Quantity> {
    let [a, b] = args else { return None; };
    binary_map(a, b, f)
}

#[rustfmt::skip]
fn eval_call(
    kind: FuncKind,
    args: &[Quantity],
    nodes: &mut usize,
    max_nodes: usize,
) -> Option<Quantity> {
    match kind {
        FuncKind::Calc => match args {
            [q] => clone_quantity(q, nodes, max_nodes),
            _ => None,
        },
        FuncKind::Min => minmax(args, true, nodes, max_nodes),
        FuncKind::Max => minmax(args, false, nodes, max_nodes),
        FuncKind::Clamp => clamp_args(args, nodes, max_nodes),
        FuncKind::Round | FuncKind::CalcSize => None,
        FuncKind::Abs => match args {
            [Quantity::Num(v)] => finite_num(v.abs()),
            [Quantity::Angle(v)] => Some(Quantity::Angle(v.abs())),
            [Quantity::Time(v)] => finite_time(v.abs()),
            [Quantity::Len { px, pct }] if *pct == 0.0 => finite_len(px.abs(), 0.0),
            [Quantity::Len { px, pct }] if *px == 0.0 => finite_len(0.0, pct.abs()),
            [Quantity::Len { px, pct }] => {
                let node = linear_node(*px, *pct)?;
                charge_nodes(nodes, max_nodes, 1)?;
                let negated = neg_node(node.clone())?;
                Some(Quantity::Expr(Box::new(CalcNode::Max(vec![node, negated]))))
            }
            [Quantity::Expr(node)] => {
                let count = node.node_count();
                charge_nodes(nodes, max_nodes, count.saturating_mul(2))?;
                let value = node.as_ref().clone();
                let negated = neg_node(value.clone())?;
                Some(Quantity::Expr(Box::new(CalcNode::Max(vec![value, negated]))))
            }
            _ => None,
        },
        FuncKind::Sign => {
            let [q] = args else { return None; };
            let v = match q {
                Quantity::Num(v) | Quantity::Angle(v) | Quantity::Time(v) => *v,
                Quantity::Len { px, pct } if *pct == 0.0 => *px,
                Quantity::Len { px, pct } if *px == 0.0 => *pct,
                _ => return None,
            };
            if v.is_nan() {
                return finite_num(f64::NAN);
            }
            finite_num((v > 0.0) as u8 as f64 - (v < 0.0) as u8 as f64)
        }
        _ => eval_rare_call(kind, args),
    }
}

#[cold]
#[inline(never)]
#[rustfmt::skip]
fn eval_rare_call(kind: FuncKind, args: &[Quantity]) -> Option<Quantity> {
    match kind {
        FuncKind::Mod | FuncKind::Rem => binary_quantity(args, |x, y| {
            let v = if kind == FuncKind::Mod { x - y * (x / y).floor() } else { x % y };
            Some(v)
        }),
        FuncKind::Sin => unary_angle_num(args, f64::sin), FuncKind::Cos => unary_angle_num(args, f64::cos), FuncKind::Tan => unary_angle_num(args, f64::tan),
        FuncKind::Asin => unary_num(args, f64::asin), FuncKind::Acos => unary_num(args, f64::acos), FuncKind::Atan => unary_num(args, f64::atan),
        FuncKind::Atan2 => binary_quantity(args, |y, x| Some(y.atan2(x))),
        FuncKind::Pow => binary_quantity(args, |x, y| Some(x.powf(y))),
        FuncKind::Sqrt => unary_num(args, f64::sqrt), FuncKind::Exp => unary_num(args, f64::exp),
        FuncKind::Hypot => {
            let sum = args.iter().try_fold(0.0, |acc, q| Some(acc + num_arg(q)?.powi(2)))?;
            finite_num(sum.sqrt())
        }
        FuncKind::Log => match args {
            [Quantity::Num(x)] => finite_num(x.ln()),
            [Quantity::Num(x), Quantity::Num(b)] if *x > 0.0 && *b > 0.0 && *b != 1.0 => finite_num(x.log(*b)),
            _ => None,
        },
        _ => None,
    }
}

fn into_calc_length(value: Quantity) -> Option<CalcLength> {
    match value {
        Quantity::Num(n) => (n == 0.0).then_some(CalcLength::Px(0.0)),
        Quantity::Angle(_) | Quantity::Time(_) => None,
        Quantity::Len { px, pct } => {
            let (px_nan, pct_nan) = (px.is_nan(), pct.is_nan());
            if px_nan {
                return Some(CalcLength::Px(0.0));
            }
            let px = clamp_f32(px);
            let pct = if pct_nan { 0.0 } else { canon(pct as f32) };
            if pct_nan && px == 0.0 {
                return Some(CalcLength::Pct(0.0));
            }
            if pct == 0.0 {
                return Some(CalcLength::Px(px));
            }
            if px == 0.0 {
                return Some(CalcLength::Pct(pct));
            }
            Some(CalcLength::Calc { px, pct })
        }
        Quantity::Expr(node) => Some(CalcLength::Expr(*node)),
    }
}

pub fn eval_angle(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f64> {
    let trimmed = input.trim_ascii();
    let first = *trimmed.as_bytes().first()?;
    if !matches!(first, b'0'..=b'9' | b'.' | b'+' | b'-') && !is_math_function(trimmed) {
        return None;
    }
    match eval_quantity(trimmed, ctx, limits)? {
        Quantity::Angle(deg) => Some(normalize_number(deg)),
        _ => None,
    }
}

fn single_calc_size(toks: &[Tok]) -> bool {
    if !matches!(toks.first().copied(), Some(Tok::Func(FuncKind::CalcSize))) {
        return false;
    }
    let mut depth = 1usize;
    for (idx, tok) in toks.iter().enumerate().skip(1) {
        match tok {
            Tok::Func(_) | Tok::Sym(b'(') => depth += 1,
            Tok::Sym(b')') => {
                depth -= 1;
                if depth == 0 {
                    return idx + 1 == toks.len();
                }
            }
            _ => {}
        }
    }
    false
}

fn is_absolute_length(unit: LengthUnit) -> bool {
    matches!(unit, Px | Cm | Mm | Q | In | Pt | Pc)
}

fn valid_calc_size_sum(toks: &[Tok]) -> bool {
    let mut i = 0;
    let mut first = true;
    while i < toks.len() {
        if !first {
            if !matches!(toks.get(i), Some(Tok::Sym(b'+' | b'-'))) {
                return false;
            }
            i += 1;
        }
        match toks.get(i) {
            Some(Tok::Kw(name)) if *name == "size" => {}
            Some(Tok::Num(n, Some(unit)))
                if is_absolute_length(*unit) && *n >= 0.0 && n.is_finite() => {}
            Some(Tok::Num(n, None)) if *n == 0.0 => {}
            Some(Tok::Pct(n)) if *n >= 0.0 && n.is_finite() => {}
            _ => return false,
        }
        i += 1;
        while matches!(toks.get(i), Some(Tok::Sym(b'*' | b'/'))) {
            i += 1;
            match toks.get(i) {
                Some(Tok::Num(n, None)) if *n >= 0.0 && n.is_finite() => i += 1,
                _ => return false,
            }
        }
        first = false;
    }
    !first
}

struct Parser<'a> {
    input: &'a str,
    toks: &'a [Tok],
    pos: usize,
    nodes: usize,
    max_nodes: usize,
    max_depth: usize,
    ctx: &'a EvalContext,
    anchors: AnchorFunctions,
    size_basis: Option<Quantity>,
    calc_size_allowed: bool,
}

impl Parser<'_> {
    fn peek(&self) -> Option<Tok> {
        self.toks.get(self.pos).copied()
    }

    fn count(&mut self) -> Option<()> {
        self.nodes += 1;
        (self.nodes <= self.max_nodes).then_some(())
    }

    fn eat(&mut self, sym: u8) -> Option<()> {
        if matches!(self.peek(), Some(Tok::Sym(c)) if c == sym) {
            self.pos += 1;
            return Some(());
        }
        None
    }

    fn parse_bp(&mut self, min_bp: u8, depth: usize) -> Option<Quantity> {
        if depth > self.max_depth {
            return None;
        }
        let mut left = self.prefix(depth)?;
        while let Some(tok) = self.peek() {
            let (op, bp) = match tok {
                Tok::Sym(op @ (b'+' | b'-')) => (op, 1u8),
                Tok::Sym(op @ (b'*' | b'/')) => (op, 2u8),
                _ => break,
            };
            if bp < min_bp {
                break;
            }
            self.pos += 1;
            self.count()?;
            let right = self.parse_bp(bp + 1, depth)?;
            left = apply(op, left, right)?;
        }
        Some(left)
    }

    fn prefix(&mut self, depth: usize) -> Option<Quantity> {
        match self.peek()? {
            Tok::Sym(b'+') => {
                self.pos += 1;
                self.count()?;
                self.prefix(depth + 1)
            }
            Tok::Sym(b'-') => {
                self.pos += 1;
                self.count()?;
                neg(self.prefix(depth + 1)?)
            }
            Tok::Sym(b'(') => {
                self.pos += 1;
                self.count()?;
                let value = self.parse_bp(0, depth + 1)?;
                self.eat(b')')?;
                Some(value)
            }
            Tok::Func(kind) => {
                self.pos += 1;
                self.count()?;
                self.call(kind, depth)
            }
            Tok::Num(n, unit) => {
                self.pos += 1;
                self.count()?;
                match unit {
                    Some(u) => finite_len(n * unit_px(u, self.ctx), 0.0),
                    None => finite_num(n),
                }
            }
            Tok::Angle(deg) => {
                self.pos += 1;
                self.count()?;
                Some(Quantity::Angle(deg))
            }
            Tok::Time(v) => {
                self.pos += 1;
                self.count()?;
                finite_time(v)
            }
            Tok::Pct(n) => {
                self.pos += 1;
                self.count()?;
                Some(Quantity::Len { px: 0.0, pct: n })
            }
            Tok::Kw("size") => {
                self.pos += 1;
                self.count()?;
                let extra = self.size_basis.as_ref()?.calc_node_count();
                self.nodes = self.nodes.saturating_add(extra);
                if self.nodes > self.max_nodes {
                    return None;
                }
                self.size_basis.clone()
            }
            _ => None,
        }
    }

    fn parse_args(&mut self, depth: usize) -> Option<SmallVec<[Quantity; 4]>> {
        let mut args: SmallVec<[Quantity; 4]> = SmallVec::new();
        loop {
            args.push(self.parse_bp(0, depth + 1)?);
            if matches!(self.peek(), Some(Tok::Sym(b','))) {
                self.pos += 1;
                continue;
            }
            self.eat(b')')?;
            return Some(args);
        }
    }

    fn parse_dashed(&mut self) -> Option<Box<str>> {
        let Tok::Dashed(start, end) = self.peek()? else {
            return None;
        };
        self.pos += 1;
        self.count()?;
        let name = self.input.get(start as usize..end as usize)?;
        Some(name.into())
    }

    fn parse_anchor_side(&mut self, depth: usize) -> Option<AnchorSide> {
        if let Some(Tok::Kw(word)) = self.peek() {
            let keyword = AnchorSideKeyword::parse(word)?;
            self.pos += 1;
            self.count()?;
            return Some(AnchorSide::Keyword(keyword));
        }
        let allowed = match self.peek()? {
            Tok::Pct(_) => true,
            Tok::Func(kind) => matches!(
                kind,
                FuncKind::Calc | FuncKind::Min | FuncKind::Max | FuncKind::Clamp
            ),
            _ => false,
        };
        if !allowed {
            return None;
        }
        match self.prefix(depth + 1)? {
            Quantity::Len { px, pct } if px == 0.0 && pct.is_finite() => {
                Some(AnchorSide::Percentage(canon(pct as f32)))
            }
            _ => None,
        }
    }

    fn parse_anchor_fallback(&mut self, depth: usize) -> Option<Box<CalcNode>> {
        let value = self.parse_bp(0, depth + 1)?;
        let node = match value {
            Quantity::Num(0.0) => CalcNode::Linear { px: 0.0, pct: 0.0 },
            Quantity::Num(_) | Quantity::Angle(_) | Quantity::Time(_) => return None,
            Quantity::Len { px, pct } => linear_node(px, pct)?,
            Quantity::Expr(node) => *node,
        };
        Some(Box::new(node))
    }

    fn call_anchor(&mut self, depth: usize) -> Option<Quantity> {
        let mut target = self.parse_dashed();
        let side = self.parse_anchor_side(depth)?;
        if target.is_none() {
            target = self.parse_dashed();
        }
        let fallback = if matches!(self.peek(), Some(Tok::Sym(b','))) {
            self.pos += 1;
            self.count()?;
            Some(self.parse_anchor_fallback(depth)?)
        } else {
            None
        };
        self.eat(b')')?;
        Some(Quantity::Expr(Box::new(CalcNode::Anchor(Box::new(
            AnchorFunction {
                target,
                side,
                fallback,
            },
        )))))
    }

    fn parse_anchor_size_keyword(&mut self) -> Option<AnchorSizeKeyword> {
        let Tok::Kw(word) = self.peek()? else {
            return None;
        };
        let keyword = AnchorSizeKeyword::parse(word)?;
        self.pos += 1;
        self.count()?;
        Some(keyword)
    }

    fn call_anchor_size(&mut self, depth: usize) -> Option<Quantity> {
        let mut target = self.parse_dashed();
        let size = self.parse_anchor_size_keyword();
        if target.is_none() {
            target = self.parse_dashed();
        }
        let has_header = target.is_some() || size.is_some();
        let fallback = if !has_header {
            if matches!(self.peek(), Some(Tok::Sym(b','))) {
                return None;
            }
            if matches!(self.peek(), Some(Tok::Sym(b')'))) {
                None
            } else {
                Some(self.parse_anchor_fallback(depth)?)
            }
        } else if matches!(self.peek(), Some(Tok::Sym(b','))) {
            self.pos += 1;
            self.count()?;
            Some(self.parse_anchor_fallback(depth)?)
        } else {
            None
        };
        self.eat(b')')?;
        Some(Quantity::Expr(Box::new(CalcNode::AnchorSize(Box::new(
            AnchorSizeFunction {
                target,
                size,
                fallback,
            },
        )))))
    }

    fn call(&mut self, kind: FuncKind, depth: usize) -> Option<Quantity> {
        if kind == FuncKind::Anchor {
            if !self.anchors.anchor {
                return None;
            }
            return self.call_anchor(depth);
        }
        if kind == FuncKind::AnchorSize {
            if !self.anchors.anchor_size {
                return None;
            }
            return self.call_anchor_size(depth);
        }
        if kind == FuncKind::SiblingIndex {
            self.eat(b')')?;
            return Some(Quantity::Num(f64::from(self.ctx.sibling_index)));
        }
        if kind == FuncKind::SiblingCount {
            self.eat(b')')?;
            return Some(Quantity::Num(f64::from(self.ctx.sibling_count)));
        }
        if kind == FuncKind::CalcSize {
            if !self.calc_size_allowed {
                return None;
            }
            self.calc_size_allowed = false;
            return self.call_calc_size(depth);
        }
        if kind == FuncKind::Clamp {
            return self.call_clamp(depth);
        }
        if kind == FuncKind::Round {
            return self.call_round(depth);
        }
        let mut args = self.parse_args(depth)?;
        if kind == FuncKind::Calc {
            return if args.len() == 1 { args.pop() } else { None };
        }
        eval_call(kind, &args, &mut self.nodes, self.max_nodes)
    }

    fn call_clamp(&mut self, depth: usize) -> Option<Quantity> {
        let parse_optional = |p: &mut Self| -> Option<Option<Quantity>> {
            if !matches!(p.peek(), Some(Tok::Kw("none"))) {
                return Some(Some(p.parse_bp(0, depth + 1)?));
            }
            p.pos += 1;
            p.count()?;
            Some(None)
        };
        let min = parse_optional(self)?;
        self.eat(b',')?;
        let center = self.parse_bp(0, depth + 1)?;
        self.eat(b',')?;
        let max = parse_optional(self)?;
        self.eat(b')')?;
        match (min, max) {
            (None, None) => Some(center),
            (None, Some(max)) => compare_pick(center, max, true),
            (Some(min), None) => compare_pick(min, center, false),
            (Some(min), Some(max)) => {
                let upper = compare_pick(center, max, true)?;
                compare_pick(min, upper, false)
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[rustfmt::skip]
    fn call_round(&mut self, depth: usize) -> Option<Quantity> {
        let kw = match self.peek()? {
            Tok::Kw(k @ ("nearest" | "up" | "down" | "to-zero")) => { self.pos += 1; self.count()?; self.eat(b',')?; k }
            _ => "nearest",
        };
        let args = self.parse_args(depth)?;
        if args.is_empty() || args.len() > 2 { return None; }
        let step = args.get(1).cloned().unwrap_or(Quantity::Num(1.0));
        binary_map(args.first()?, &step, |x, y| {
            if y == 0.0 { return Some(f64::NAN); }
            let q = x / y;
            let r = match kw { "up" => q.ceil(), "down" => q.floor(), "to-zero" => q.trunc(), _ => q.round() };
            Some(r * y)
        })
    }

    #[rustfmt::skip]
    fn call_calc_size(&mut self, depth: usize) -> Option<Quantity> {
        let basis = match self.peek()? {
            Tok::Kw("auto" | "fit-content" | "min-content" | "max-content") => {
                self.pos += 1;
                self.count()?;
                Quantity::Len { px: 0.0, pct: 0.0 }
            }
            _ => self.parse_bp(0, depth + 1)?,
        };
        let basis_ok = match &basis {
            Quantity::Num(v) => *v == 0.0,
            Quantity::Len { px, pct } => *px >= 0.0 && *pct >= 0.0,
            Quantity::Expr(_) => true,
            _ => false,
        };
        if !basis_ok {
            return None;
        }
        self.eat(b',')?;
        let mut end = self.pos;
        let mut depth_count = 0usize;
        while let Some(tok) = self.toks.get(end) {
            match tok {
                Tok::Func(_) | Tok::Sym(b'(') => depth_count += 1,
                Tok::Sym(b')') if depth_count == 0 => break,
                Tok::Sym(b')') => depth_count -= 1,
                _ => {}
            }
            end += 1;
        }
        if end >= self.toks.len() || !valid_calc_size_sum(self.toks.get(self.pos..end)?) {
            return None;
        }
        let previous = self.size_basis.replace(basis);
        let args = self.parse_args(depth);
        self.size_basis = previous;
        let mut args = args?;
        if args.len() != 1 {
            return None;
        }
        args.pop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(v: f32) -> Option<ResolvedLengthPct> {
        Some(ResolvedLengthPct::Px(v))
    }

    fn pct(v: f32) -> Option<ResolvedLengthPct> {
        Some(ResolvedLengthPct::Pct(v))
    }

    fn calc(px: f32, pct: f32) -> Option<ResolvedLengthPct> {
        Some(ResolvedLengthPct::Calc { px, pct })
    }

    #[test]
    fn lengths_and_percentages() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(parse_length_or_pct("10px", &c, &l), px(10.0));
        assert_eq!(parse_length_or_pct("2em", &c, &l), px(32.0));
        assert_eq!(parse_length_or_pct("1in", &c, &l), px(96.0));
        assert_eq!(parse_length_or_pct("50%", &c, &l), pct(50.0));
        assert_eq!(parse_length_or_pct("0", &c, &l), px(0.0));
        assert_eq!(parse_length_or_pct("10", &c, &l), None);
        assert_eq!(parse_length_or_pct("10nope", &c, &l), None);
    }

    #[test]
    fn calc_min_max_clamp() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(eval_calc("calc(10px + 5%)", &c, &l), calc(10.0, 5.0));
        assert_eq!(eval_calc("calc(2 * (10px + 5%))", &c, &l), calc(20.0, 10.0));
        assert_eq!(eval_calc("min(10px, 20px)", &c, &l), px(10.0));
        assert_eq!(eval_calc("max(10px, 20px)", &c, &l), px(20.0));
        assert_eq!(eval_calc("clamp(5px, 100px, 50px)", &c, &l), px(50.0));
        assert_eq!(eval_calc("calc(1px / 0)", &c, &l), px(f32::MAX));
        assert_eq!(eval_calc("calc(1px * 1px)", &c, &l), None);
        assert_eq!(eval_calc("calc(10px + 5)", &c, &l), None);
    }

    fn sample(expr: &str, basis: f32) -> f32 {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        match eval_calc_tree(expr, &c, &l).expect("expression") {
            CalcLength::Expr(node) => node.resolve(basis),
            _ => panic!("not an expression: {expr}"),
        }
    }

    #[test]
    fn undecided_min_max_builds_expression_tree() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert!(matches!(
            eval_calc_tree("min(10px, 50%)", &c, &l),
            Some(CalcLength::Expr(_))
        ));
        assert!(matches!(
            eval_calc_tree("max(10px, 50%)", &c, &l),
            Some(CalcLength::Expr(_))
        ));
        assert_eq!(
            eval_calc_tree("min(10px, 20px)", &c, &l),
            Some(CalcLength::Px(10.0))
        );
        assert_eq!(eval_calc("min(10px, 50%)", &c, &l), None);
        assert_eq!(eval_calc_tree("min(10px, 5)", &c, &l), None);
        assert_eq!(eval_calc_tree("calc(0 - min(10px, 50%))", &c, &l), None);
        assert_eq!(sample("calc(0px - min(10px, 50%))", 100.0), -10.0);
        assert_eq!(sample("min(10px, 50%)", 0.0), 0.0);
        assert_eq!(sample("min(10px, 50%)", 10.0), 5.0);
        assert_eq!(sample("min(10px, 50%)", 100.0), 10.0);
        assert_eq!(sample("max(10px, 50%)", 100.0), 50.0);
        assert_eq!(sample("clamp(100px, 50%, 300px)", 0.0), 100.0);
        assert_eq!(sample("clamp(100px, 50%, 300px)", 1000.0), 300.0);
    }

    #[test]
    fn nested_sum_and_em_inside_expression() {
        assert_eq!(sample("calc(10px + min(5%, 20px))", 100.0), 15.0);
        assert_eq!(sample("calc(10px + min(5%, 20px))", 1000.0), 30.0);
        assert_eq!(sample("min(1em, 50%)", 0.0), 0.0);
        assert_eq!(sample("min(1em, 50%)", 100.0), 16.0);
        assert_eq!(sample("max(1em, 50%)", 1000.0), 500.0);
    }

    #[test]
    fn adversarial_nesting_is_rejected() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let small = StyleLimits {
            max_calc_nodes: 8,
            ..StyleLimits::default()
        };
        assert_eq!(eval_calc("calc((((((((((1px))))))))))", &c, &small), None);
        let deep = format!("calc({}1px{})", "(".repeat(500), ")".repeat(501));
        assert_eq!(eval_calc(&deep, &c, &l), None);
    }

    #[test]
    fn negatives_abs_and_overflow_are_checked() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(eval_calc("calc(0 - 10px)", &c, &l), None);
        assert_eq!(eval_calc("calc(0px - 10px)", &c, &l), px(-10.0));
        assert_eq!(eval_calc("abs(100% - 20px)", &c, &l), None);
        assert_eq!(sample("abs(100% - 20px)", 100.0), 80.0);
        assert_eq!(sample("abs(20px - 100%)", 100.0), 80.0);
        assert_eq!(eval_calc("abs(-10px)", &c, &l), px(10.0));
        assert_eq!(eval_calc("1e40px", &c, &l), px(f32::MAX));
        assert_eq!(eval_calc("1e40%", &c, &l), pct(f32::INFINITY));
        assert_eq!(eval_calc("calc(10px + 5px)", &c, &l), px(15.0));
    }

    #[test]
    fn nested_abs_charges_cloned_nodes_before_copying() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let mut expr = String::from("10% - 5px");
        for _ in 0..20 {
            expr = format!("abs({expr})");
        }
        assert_eq!(eval_calc_tree(&expr, &c, &l), None);
        let small = StyleLimits {
            max_calc_nodes: 8,
            ..StyleLimits::default()
        };
        assert!(matches!(
            eval_calc_tree("abs(10% - 5px)", &c, &small),
            Some(CalcLength::Expr(_))
        ));
        assert_eq!(eval_calc_tree("abs(abs(10% - 5px))", &c, &small), None);
    }

    #[test]
    fn calc_size_cloning_respects_the_node_budget() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let mut expr = String::from("min(10px, 50%)");
        for _ in 0..12 {
            expr = format!("calc-size({expr}, size + size + size + size)");
        }
        assert_eq!(eval_calc(&expr, &c, &l), None);
        assert_eq!(eval_calc("calc-size(10px, size + size)", &c, &l), px(20.0));
    }

    #[test]
    fn math_functions_and_constants() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(eval_calc("calc(100px * sin(30deg))", &c, &l), px(50.0));
        assert_eq!(eval_calc("calc(100px * cos(60deg))", &c, &l), px(50.0));
        assert_eq!(eval_calc("calc(100px * tan(45deg))", &c, &l), px(100.0));
        assert_eq!(eval_calc("calc(100px * sin(pi / 2))", &c, &l), px(100.0));
        assert_eq!(eval_calc("calc(100px * cos(acos(0.5)))", &c, &l), px(50.0));
        assert_eq!(eval_calc("calc(100px * tan(atan(1)))", &c, &l), px(100.0));
        assert_eq!(eval_calc("atan2(0, 1)", &c, &l), px(0.0));
        assert_eq!(eval_calc("calc(100px * pow(2, 3))", &c, &l), px(800.0));
        assert_eq!(eval_calc("calc(10px * sqrt(9))", &c, &l), px(30.0));
        assert_eq!(eval_calc("calc(10px * hypot(3, 4))", &c, &l), px(50.0));
        assert_eq!(eval_calc("calc(10px * log(100, 10))", &c, &l), px(20.0));
        assert_eq!(eval_calc("calc(10px * exp(0))", &c, &l), px(10.0));
        assert_eq!(eval_calc("calc(100px * sin(0.25turn))", &c, &l), px(100.0));
        assert_eq!(eval_calc("calc(10px * sqrt(-1))", &c, &l), px(0.0));
        assert_eq!(eval_calc("calc(10px * log(0))", &c, &l), px(f32::MIN));
    }

    #[test]
    fn round_mod_rem_abs_sign_and_calc_size() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(eval_calc("round(10px, 3px)", &c, &l), px(9.0));
        assert_eq!(eval_calc("round(up, 10px, 3px)", &c, &l), px(12.0));
        assert_eq!(eval_calc("round(down, 10px, 3px)", &c, &l), px(9.0));
        assert_eq!(eval_calc("round(to-zero, -10px, 3px)", &c, &l), px(-9.0));
        assert_eq!(eval_calc("mod(10px, 3px)", &c, &l), px(1.0));
        assert_eq!(eval_calc("mod(-1px, 3px)", &c, &l), px(2.0));
        assert_eq!(eval_calc("rem(-1px, 3px)", &c, &l), px(-1.0));
        assert_eq!(eval_calc("calc(10px + abs(-5px))", &c, &l), px(15.0));
        assert_eq!(eval_calc("calc(100px * sign(-0.25))", &c, &l), px(-100.0));
        assert_eq!(eval_calc("calc(10px * sign(0))", &c, &l), px(0.0));
        assert_eq!(eval_calc("calc-size(auto, 10px + 5px)", &c, &l), px(15.0));
        assert_eq!(eval_calc("calc-size(10px, size * 2)", &c, &l), px(20.0));
        assert_eq!(eval_calc("calc-size(fit-content, size)", &c, &l), px(0.0));
        assert_eq!(eval_calc("round(10px, 0px)", &c, &l), px(0.0));
    }

    #[test]
    fn eval_number_calc_and_units() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(eval_number("calc(2 + 23)", &c, &l), Some(25.0));
        assert_eq!(eval_number("calc(10px + 2)", &c, &l), None);
        // Stylo typed calc: values/specified/angle.rs and time.rs.
        assert_eq!(eval_number("calc(10deg)", &c, &l), None);
        assert_eq!(eval_angle("calc(5)", &c, &l), None);
        assert_eq!(eval_angle("calc(45deg + 45deg)", &c, &l), Some(90.0));
        assert_eq!(eval_angle("min(10deg, 20deg)", &c, &l), Some(10.0));
        assert_eq!(eval_time("calc(500ms + 1s)", &c, &l), Some(1.5));
        assert_eq!(eval_time("calc(1s * 2)", &c, &l), Some(2.0));
        assert_eq!(eval_time("5", &c, &l), None);
        assert_eq!(parse_css_number("1."), None);
        assert_eq!(parse_css_number("nan"), None);
        assert_eq!(eval_number("nan", &c, &l), None);
        assert_eq!(eval_number("calc(1em / 1px)", &c, &l), Some(16.0));
        let wide = EvalContext {
            font_size: 100.0,
            ..c
        };
        assert_eq!(eval_number("calc(1em / 1px)", &wide, &l), Some(100.0));
    }

    #[test]
    fn comments_clamp_none_and_container_units() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        // WPT css-values/clamp-length-serialize.html expects 30px.
        assert_eq!(
            eval_calc("clamp(10px, 35px /*foo*/, 30px)", &c, &l),
            px(30.0)
        );
        assert_eq!(eval_calc("calc(clamp(none, 33px, 30px))", &c, &l), px(30.0));
        assert_eq!(eval_calc("calc(clamp(33px, 30px, none))", &c, &l), px(33.0));
        // WPT css-fonts/parsing/font-weight-valid.html: 20cqw falls back to viewport width.
        assert_eq!(
            eval_number("calc(100 + (sign(20cqw - 10px) * 5))", &c, &l),
            Some(105.0)
        );
        let container = EvalContext {
            container_width: 10.0,
            ..c
        };
        assert_eq!(
            eval_number("calc(100 + (sign(20cqw - 10px) * 5))", &container, &l),
            Some(95.0)
        );
    }

    #[test]
    fn nan_and_percentage_number_contexts() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        // WPT css-values/calc-infinity-nan-computed.html expects 0px and 0%.
        assert_eq!(eval_calc("calc(NaN * 1px)", &c, &l), px(0.0));
        assert_eq!(eval_calc("calc(NaN * 1%)", &c, &l), pct(0.0));
        assert_eq!(eval_calc("min(50%, NaN * 1px)", &c, &l), px(0.0));
        // WPT css-color/parsing/opacity-computed.html expects 0.5 and 0.6.
        assert_eq!(
            eval_number_or_percentage("calc(25% * 2)", &c, &l),
            Some(0.5)
        );
        assert_eq!(
            eval_number_or_percentage("clamp(50%, 60%, 70%)", &c, &l),
            Some(0.6)
        );
        // WPT css-values/minmax-number-invalid.html rejects angle arguments.
        assert_eq!(eval_number_or_percentage("min(0deg)", &c, &l), None);
    }

    #[test]
    fn calc_size_refusals() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        // WPT css-values/calc-size/calc-size-parsing.html rejects these forms.
        assert_eq!(eval_calc("calc(calc-size(auto, size))", &c, &l), None);
        assert_eq!(eval_calc("calc-size(30px, 25em)", &c, &l), None);
        assert_eq!(
            eval_calc("calc-size(10px, sign(size) * size)", &c, &l),
            None
        );
        assert_eq!(
            eval_calc("calc-size(calc-size(2in, 30px), 25em)", &c, &l),
            None
        );
    }

    fn anchor_flags() -> AnchorFunctions {
        AnchorFunctions {
            anchor: true,
            anchor_size: true,
        }
    }

    fn anchor_node(input: &str, anchors: AnchorFunctions) -> Option<CalcNode> {
        let c = EvalContext::default();
        let l = StyleLimits::default();
        match parse_length_or_pct_tree_with(input, &c, &l, anchors)? {
            CalcLength::Expr(node) => Some(node),
            _ => None,
        }
    }

    #[test]
    fn anchor_functions_parse_and_gate_by_property() {
        let both = anchor_flags();
        // WPT css-anchor-position/anchor-parse-valid.html canonicalizes ident order.
        assert_eq!(
            anchor_node("anchor(min(50%, 100%) --foo)", both),
            Some(CalcNode::Anchor(Box::new(AnchorFunction {
                target: Some("--foo".into()),
                side: AnchorSide::Percentage(50.0),
                fallback: None,
            })))
        );
        // WPT css-anchor-position/anchor-parse-valid.html accepts unitless zero.
        assert_eq!(
            anchor_node("anchor(--foo left, 0)", both),
            Some(CalcNode::Anchor(Box::new(AnchorFunction {
                target: Some("--foo".into()),
                side: AnchorSide::Keyword(AnchorSideKeyword::Left),
                fallback: Some(Box::new(CalcNode::Linear { px: 0.0, pct: 0.0 })),
            })))
        );
        // WPT css-anchor-position/anchor-parse-valid.html nested fallbacks.
        assert!(anchor_node(
            "anchor(--foo left, anchor(--bar left, anchor(--baz right)))",
            both
        )
        .is_some());
        // WPT css-anchor-position/anchor-size-parse-valid.html implicit forms.
        assert_eq!(
            anchor_node("anchor-size()", both),
            Some(CalcNode::AnchorSize(Box::new(AnchorSizeFunction {
                target: None,
                size: None,
                fallback: None,
            })))
        );
        assert_eq!(
            anchor_node("anchor-size(width --foo)", both),
            Some(CalcNode::AnchorSize(Box::new(AnchorSizeFunction {
                target: Some("--foo".into()),
                size: Some(AnchorSizeKeyword::Width),
                fallback: None,
            })))
        );
        // WPT css-anchor-position/anchor-parse-valid.html anchor() in calc().
        assert!(matches!(
            anchor_node("calc(anchor(--a1 left)*4)", both),
            Some(CalcNode::Scale { .. })
        ));
        assert_eq!(
            anchor_node("calc(anchor(--foo left, 1px) + 10%)", both),
            Some(CalcNode::Sum(vec![
                CalcNode::Linear { px: 0.0, pct: 10.0 },
                CalcNode::Anchor(Box::new(AnchorFunction {
                    target: Some("--foo".into()),
                    side: AnchorSide::Keyword(AnchorSideKeyword::Left),
                    fallback: Some(Box::new(CalcNode::Linear { px: 1.0, pct: 0.0 })),
                })),
            ]))
        );
        // WPT css-anchor-position/anchor-parse-invalid.html property gating.
        let inset_only = AnchorFunctions {
            anchor: true,
            anchor_size: false,
        };
        assert!(anchor_node("anchor(--foo top)", inset_only).is_some());
        assert!(anchor_node("anchor-size(--foo)", inset_only).is_none());
        let size_only = AnchorFunctions {
            anchor: false,
            anchor_size: true,
        };
        assert!(anchor_node("anchor-size(--foo width)", size_only).is_some());
        assert!(anchor_node("anchor(--foo top)", size_only).is_none());
        let none = AnchorFunctions::default();
        assert!(anchor_node("anchor(--foo top)", none).is_none());
        assert!(anchor_node("anchor-size(--foo width)", none).is_none());
    }

    #[test]
    fn anchor_functions_reject_invalid_syntax() {
        let both = anchor_flags();
        // WPT css-anchor-position/anchor-parse-invalid.html.
        for input in [
            "anchor()",
            "anchor(--foo, top)",
            "anchor(--foo top,)",
            "anchor(--foo top bottom)",
            "anchor(2 * 20%)",
            "anchor((2 * 20%))",
            "anchor(foo top)",
            "anchor(top foo)",
            "anchor(--foo height)",
            "anchor(--foo 10em)",
            "anchor(--foo top, 1)",
            "anchor(--foo top, bottom)",
            "anchor(--foo top, anchor(bar top))",
        ] {
            assert_eq!(anchor_node(input, both), None, "{input}");
        }
        // WPT css-anchor-position/anchor-size-parse-invalid.html.
        for input in [
            "anchor-size(--foo, width)",
            "anchor-size(--foo width,)",
            "anchor-size(--foo width height)",
            "anchor-size(--foo width, 10px 20%)",
            "anchor-size(--foo width, 10px, 20%)",
            "anchor-size(--foo,)",
            "anchor-size(, 10px)",
            "anchor-size(foo width)",
            "anchor-size(--foo top)",
            "anchor-size(--foo width, 1)",
            "anchor-size(--foo width, height)",
        ] {
            assert_eq!(anchor_node(input, both), None, "{input}");
        }
        let size_only = AnchorFunctions {
            anchor: false,
            anchor_size: true,
        };
        assert_eq!(
            anchor_node("anchor-size(--foo width, anchor(--bar top))", size_only),
            None
        );
    }
}
