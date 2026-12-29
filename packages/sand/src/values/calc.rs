// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS length units, length/percentage parsing, and calc()/min()/max()/clamp().

use std::hash::{Hash, Hasher};

use crate::computed::types::{canon_f32, clamp_length_px};
use crate::computed::{ColorRef, WritingMode};
use crate::inline_vec::InlineVec;
use crate::limits::StyleLimits;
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

const fn pack_ci_u64(bytes: &[u8]) -> u64 {
    let len = bytes.len();
    if len == 0 || len > 8 {
        return 0;
    }
    let mut out = 0u64;
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if b == 0 {
            return 0;
        }
        let lower = if b.is_ascii_uppercase() { b + 32 } else { b };
        out |= (lower as u64) << (i * 8);
        i += 1;
    }
    out
}

fn ci_eq_any<'a>(name: &str, names: &[&'a str]) -> Option<&'a str> {
    names.iter().copied().find(|n| name.eq_ignore_ascii_case(n))
}

macro_rules! ci_lookup {
    ($(#[$attr:meta])* $name:ident, $cases:ident -> $ret:ty, [$($c:ident = $lit:literal => $val:expr),* $(,)?] $(; $fallback:expr)?) => {
        $(#[$attr])*
        fn $name(s: &str) -> Option<$ret> {
            $(const $c: u64 = pack_ci_u64($lit.as_bytes());)*
            match pack_ci_u64(s.as_bytes()) {
                $($c => Some($val),)*
                $(0 => $fallback(s),)?
                _ => None,
            }
        }
        #[cfg(test)]
        fn $cases() -> &'static [(&'static str, $ret)] {
            &[$(($lit, $val)),*]
        }
    };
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
    Vi,
    Vb,
    Svi,
    Svb,
    Lvi,
    Lvb,
    Dvi,
    Dvb,
    Svmin,
    Svmax,
    Lvmin,
    Lvmax,
    Dvmin,
    Dvmax,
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
    Rex,
    Rch,
    Ric,
    Rcap,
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
    pub writing_mode: WritingMode,
    pub line_height: f32,
    pub sibling_index: u32,
    pub sibling_count: u32,
    pub element_id: u32,
    pub random_property: u32,
    pub ch_ratio: f32,
    pub ex_ratio: f32,
    pub ic_ratio: f32,
    pub cap_ratio: f32,
    /// Effective zoom of the element whose lengths are being resolved.
    pub zoom: f32,
    /// The element's own `color`, for nested `currentcolor` expressions.
    pub current_color: ColorRef,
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
            writing_mode: WritingMode::HorizontalTb,
            line_height: 19.2,
            sibling_index: 1,
            sibling_count: 1,
            element_id: 0,
            random_property: 0,
            ch_ratio: 0.5,
            ex_ratio: 0.5,
            ic_ratio: 1.0,
            cap_ratio: 0.7,
            zoom: 1.0,
            current_color: ColorRef::BLACK,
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
    ci_lookup!(
        #[inline(never)]
        parse,
        anchor_side_keyword_cases -> Self,
        [
            INSIDE = "inside" => Self::Inside,
            OUTSIDE = "outside" => Self::Outside,
            TOP = "top" => Self::Top,
            LEFT = "left" => Self::Left,
            RIGHT = "right" => Self::Right,
            BOTTOM = "bottom" => Self::Bottom,
            START = "start" => Self::Start,
            END = "end" => Self::End,
            SELF_END = "self-end" => Self::SelfEnd,
            CENTER = "center" => Self::Center,
        ];
        |name| ci_eq_any(name, &["self-start"]).map(|_| Self::SelfStart)
    );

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
#[derive(Clone, Copy, Debug)]
pub enum AnchorSide {
    Keyword(AnchorSideKeyword),
    Percentage(f32),
}

impl PartialEq for AnchorSide {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Keyword(a), Self::Keyword(b)) => a == b,
            (Self::Percentage(a), Self::Percentage(b)) => {
                canon_f32(*a).to_bits() == canon_f32(*b).to_bits()
            }
            _ => false,
        }
    }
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
                canon_f32(pct).to_bits().hash(state);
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
    ci_lookup!(
        #[inline(never)]
        parse,
        anchor_size_keyword_cases -> Self,
        [
            WIDTH = "width" => Self::Width,
            HEIGHT = "height" => Self::Height,
            BLOCK = "block" => Self::Block,
            INLINE = "inline" => Self::Inline,
        ];
        |name| match ci_eq_any(name, &["self-block", "self-inline"]) {
            Some("self-block") => Some(Self::SelfBlock),
            Some("self-inline") => Some(Self::SelfInline),
            _ => None,
        }
    );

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

/// The basis of a `calc-size()` expression that cannot be folded into a length.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum CalcSizeBasis {
    Keyword(&'static str),
    Node(Box<CalcNode>),
}

/// A math function kept until its operands resolve against the percentage basis.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CalcCall {
    Sign,
    Mod,
    Rem,
    Hypot,
    Mul,
    Random,
}

/// A basis-dependent length expression for min()/max()/clamp() over px and percentages.
#[derive(Clone, Debug)]
pub enum CalcNode {
    Linear {
        px: f32,
        pct: f32,
    },
    Min(Vec<CalcNode>),
    Max(Vec<CalcNode>),
    Sum(Vec<CalcNode>),
    Scale {
        factor: f32,
        child: Box<CalcNode>,
    },
    NonNegative(Box<CalcNode>),
    Abs(Box<CalcNode>),
    Anchor(Box<AnchorFunction>),
    AnchorSize(Box<AnchorSizeFunction>),
    /// The `size` keyword inside a `calc-size()` sum.
    Size,
    /// A whole `calc-size(<basis>, <expr>)` with an intrinsic keyword basis.
    CalcSize {
        basis: CalcSizeBasis,
        expr: Box<CalcNode>,
    },
    /// A function applied to operands that are only known against the percentage basis.
    Call {
        kind: CalcCall,
        operands: Vec<CalcNode>,
    },
}

impl PartialEq for CalcNode {
    fn eq(&self, other: &Self) -> bool {
        let bits = |v: f32| canon_f32(v).to_bits();
        match (self, other) {
            (Self::Linear { px: ap, pct: aq }, Self::Linear { px: bp, pct: bq }) => {
                bits(*ap) == bits(*bp) && bits(*aq) == bits(*bq)
            }
            (Self::Min(a), Self::Min(b))
            | (Self::Max(a), Self::Max(b))
            | (Self::Sum(a), Self::Sum(b)) => a == b,
            (
                Self::Scale {
                    factor: af,
                    child: ac,
                },
                Self::Scale {
                    factor: bf,
                    child: bc,
                },
            ) => bits(*af) == bits(*bf) && ac == bc,
            (Self::NonNegative(a), Self::NonNegative(b)) | (Self::Abs(a), Self::Abs(b)) => a == b,
            (Self::Anchor(a), Self::Anchor(b)) => a == b,
            (Self::AnchorSize(a), Self::AnchorSize(b)) => a == b,
            (Self::Size, Self::Size) => true,
            (
                Self::CalcSize {
                    basis: ab,
                    expr: ae,
                },
                Self::CalcSize {
                    basis: bb,
                    expr: be,
                },
            ) => ab == bb && ae == be,
            (
                Self::Call {
                    kind: ak,
                    operands: ao,
                },
                Self::Call {
                    kind: bk,
                    operands: bo,
                },
            ) => ak == bk && ao == bo,
            _ => false,
        }
    }
}

impl Eq for CalcNode {}

impl Hash for CalcNode {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Linear { px, pct } => {
                canon_f32(*px).to_bits().hash(state);
                canon_f32(*pct).to_bits().hash(state);
            }
            Self::Min(items) | Self::Max(items) | Self::Sum(items) => items.hash(state),
            Self::Scale { factor, child } => {
                state.write_usize(1);
                canon_f32(*factor).to_bits().hash(state);
                child.hash(state);
            }
            Self::NonNegative(child) | Self::Abs(child) => {
                state.write_usize(1);
                child.hash(state);
            }
            Self::Anchor(anchor) => {
                state.write_usize(1);
                anchor.target.hash(state);
                anchor.side.hash_calc(state);
                if anchor.fallback.is_some() {
                    state.write_usize(1);
                }
                anchor.fallback.hash(state);
            }
            Self::AnchorSize(anchor) => {
                state.write_usize(1);
                anchor.target.hash(state);
                anchor.size.hash(state);
                if anchor.fallback.is_some() {
                    state.write_usize(1);
                }
                anchor.fallback.hash(state);
            }
            Self::Size => {}
            Self::CalcSize { basis, expr } => {
                state.write_usize(1);
                if matches!(basis, CalcSizeBasis::Node(_)) {
                    state.write_usize(1);
                }
                basis.hash(state);
                expr.hash(state);
            }
            Self::Call { kind, operands } => {
                state.write_usize(1);
                kind.hash(state);
                operands.hash(state);
            }
        }
    }
}

impl CalcNode {
    /// Resolve against a percentage basis and the explicit `size` basis in pixels.
    #[inline(never)]
    pub fn resolve(&self, basis_px: f32, size_px: f32) -> f32 {
        clamp_length_px(self.resolve_raw(basis_px, size_px))
    }

    fn resolve_raw(&self, basis_px: f32, size_px: f32) -> f32 {
        match self {
            Self::Linear { px, pct } => px + pct * basis_px / 100.0,
            Self::Min(items) => items.iter().fold(f32::INFINITY, |best, child| {
                best.min(child.resolve_raw(basis_px, size_px))
            }),
            Self::Max(items) => items.iter().fold(f32::NEG_INFINITY, |best, child| {
                best.max(child.resolve_raw(basis_px, size_px))
            }),
            Self::Sum(items) => items
                .iter()
                .map(|child| child.resolve_raw(basis_px, size_px))
                .sum(),
            Self::Scale { factor, child } => factor * child.resolve_raw(basis_px, size_px),
            Self::NonNegative(child) => child.resolve_raw(basis_px, size_px).max(0.0),
            Self::Abs(child) => child.resolve_raw(basis_px, size_px).abs(),
            Self::Size => size_px,
            Self::CalcSize { basis, expr } => {
                let size = match basis {
                    CalcSizeBasis::Keyword(_) => size_px,
                    CalcSizeBasis::Node(node) if matches!(node.as_ref(), Self::CalcSize { .. }) => {
                        size_px
                    }
                    CalcSizeBasis::Node(node) => node.resolve_raw(basis_px, size_px),
                };
                expr.resolve_raw(basis_px, size)
            }
            Self::Call { kind, operands } => resolve_call(*kind, operands, basis_px, size_px),
            Self::Anchor(a) => a
                .fallback
                .as_ref()
                .map_or(0.0, |f| f.resolve_raw(basis_px, size_px)),
            Self::AnchorSize(a) => a
                .fallback
                .as_ref()
                .map_or(0.0, |f| f.resolve_raw(basis_px, size_px)),
        }
    }

    fn is_number_expr(&self) -> bool {
        match self {
            Self::Call {
                kind: CalcCall::Sign,
                ..
            } => true,
            _ => false,
        }
    }

    /// Clamp to zero, for properties that do not allow negative values.
    pub(crate) fn non_negative(self) -> Self {
        if matches!(self, Self::NonNegative(_)) {
            return self;
        }
        Self::NonNegative(Box::new(self))
    }

    /// True when no branch of the tree reaches below `max_depth`. One function adds a few levels.
    fn fits(&self, max_depth: usize) -> bool {
        #[inline(never)]
        fn walk(node: &CalcNode, depth: usize, max_depth: usize) -> bool {
            if depth > max_depth {
                return false;
            }
            match node {
                CalcNode::Linear { .. } | CalcNode::Size => true,
                CalcNode::Min(items) | CalcNode::Max(items) | CalcNode::Sum(items) => {
                    items.iter().all(|child| walk(child, depth + 1, max_depth))
                }
                CalcNode::Call { operands, .. } => operands
                    .iter()
                    .all(|child| walk(child, depth + 1, max_depth)),
                CalcNode::Scale { child, .. } => walk(child, depth + 1, max_depth),
                CalcNode::CalcSize {
                    basis: CalcSizeBasis::Keyword(_),
                    expr,
                } => walk(expr, depth + 1, max_depth),
                CalcNode::CalcSize {
                    basis: CalcSizeBasis::Node(basis),
                    expr,
                } => walk(basis, depth + 1, max_depth) && walk(expr, depth + 1, max_depth),
                CalcNode::NonNegative(child) | CalcNode::Abs(child) => {
                    walk(child, depth + 1, max_depth)
                }
                CalcNode::Anchor(anchor) => anchor
                    .fallback
                    .as_ref()
                    .is_none_or(|child| walk(child, depth + 1, max_depth)),
                CalcNode::AnchorSize(anchor) => anchor
                    .fallback
                    .as_ref()
                    .is_none_or(|child| walk(child, depth + 1, max_depth)),
            }
        }
        walk(self, 1, max_depth)
    }

    /// Deepest node count on any path from here, counting this node.
    fn height(&self) -> usize {
        match self {
            Self::Linear { .. } | Self::Size => 1,
            Self::Min(items) | Self::Max(items) | Self::Sum(items) => {
                1 + items.iter().map(Self::height).max().unwrap_or(0)
            }
            Self::Call { operands, .. } => 1 + operands.iter().map(Self::height).max().unwrap_or(0),
            Self::Scale { child, .. } | Self::NonNegative(child) | Self::Abs(child) => {
                1 + child.height()
            }
            Self::Anchor(anchor) => 1 + anchor.fallback.as_deref().map_or(0, Self::height),
            Self::AnchorSize(anchor) => 1 + anchor.fallback.as_deref().map_or(0, Self::height),
            Self::CalcSize { basis, expr } => {
                let basis = match basis {
                    CalcSizeBasis::Keyword(_) => 0,
                    CalcSizeBasis::Node(node) => node.height(),
                };
                1 + basis.max(expr.height())
            }
        }
    }
}

fn resolve_call(kind: CalcCall, operands: &[CalcNode], basis_px: f32, size_px: f32) -> f32 {
    let at = |i: usize| {
        operands
            .get(i)
            .map_or(f32::NAN, |node| node.resolve_raw(basis_px, size_px))
    };
    match kind {
        CalcCall::Sign => css_sign(f64::from(at(0))) as f32,
        CalcCall::Mod => css_mod(f64::from(at(0)), f64::from(at(1))) as f32,
        CalcCall::Rem => css_rem(f64::from(at(0)), f64::from(at(1))) as f32,
        CalcCall::Hypot => {
            let sum = operands.iter().fold(0.0, |acc, node| {
                let value = f64::from(node.resolve_raw(basis_px, size_px));
                acc + value * value
            });
            sum.sqrt() as f32
        }
        CalcCall::Mul => at(0) * at(1),
        CalcCall::Random => {
            let base = f64::from(at(0));
            let min = f64::from(at(1));
            let max = f64::from(at(2));
            let step = (operands.len() > 3).then(|| f64::from(at(3)));
            random_value(base, min, max, step) as f32
        }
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

/// Convert a parsed calc length to a stored length-percentage, interning trees.
pub(crate) fn calc_length_to_length_pct(
    value: CalcLength,
    pool: &mut crate::computed::StylePool,
    non_negative: bool,
) -> Option<crate::computed::LengthPct> {
    use crate::computed::LengthPct;
    Some(match value {
        CalcLength::Px(px) if px.is_finite() => LengthPct::Px(px),
        CalcLength::Pct(pct) if pct.is_finite() => LengthPct::Pct(pct),
        CalcLength::Calc { px, pct } if px.is_finite() && pct.is_finite() => {
            LengthPct::Calc { px, pct }
        }
        CalcLength::Expr(node) => {
            let node = if non_negative {
                node.non_negative()
            } else {
                node
            };
            LengthPct::Expr(pool.intern_calc_expr(node))
        }
        _ => return None,
    })
}

/// Parse a length or percentage, delegating math functions to eval_calc.
pub fn parse_length_or_pct(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<ResolvedLengthPct> {
    parse_length_or_pct_tree(input, ctx, limits)?.into_resolved()
}

/// Parse a length or percentage with an existing nesting depth from the caller.
pub(crate) fn parse_length_or_pct_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    depth: usize,
) -> Option<ResolvedLengthPct> {
    parse_length_or_pct_tree_at_depth(input, ctx, limits, AnchorFunctions::default(), depth)?
        .into_resolved()
}

/// Parse a length, rejecting percentages even inside math functions.
pub fn parse_length_no_pct(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    let trimmed = input.trim_ascii();
    let value = eval_quantity_with(
        trimmed,
        ctx,
        limits,
        AnchorFunctions::default(),
        false,
        false,
        0,
    )?;
    if is_math_function(trimmed) && matches!(value, Quantity::Scalar(Dim::Num, _)) {
        return None;
    }
    match into_calc_length(value)? {
        CalcLength::Px(px) => Some(px),
        _ => None,
    }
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
    parse_length_or_pct_tree_at_depth(input, ctx, limits, anchors, 0)
}

/// Parse a length or percentage at a caller depth, keeping undecided trees.
pub(crate) fn parse_length_or_pct_tree_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    depth: usize,
) -> Option<CalcLength> {
    parse_length_or_pct_tree_at_depth(input, ctx, limits, AnchorFunctions::default(), depth)
}

fn parse_length_or_pct_tree_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    anchors: AnchorFunctions,
    depth: usize,
) -> Option<CalcLength> {
    let trimmed = input.trim_ascii();
    let max_depth = (limits.max_nesting_depth as usize).min(128);
    let mut expr = trimmed;
    let mut nesting = depth;
    loop {
        if let Some(raw) = expr.strip_suffix('%') {
            if let Some(pct) = parse_css_number(raw) {
                if pct.is_finite() && nesting <= max_depth {
                    let limit = f64::from(f32::MAX);
                    return Some(CalcLength::Pct(pct.clamp(-limit, limit) as f32));
                }
            }
            break;
        }
        if !has_calc_prefix(expr) || !expr.ends_with(')') {
            break;
        }
        nesting += 1;
        if nesting > max_depth {
            return None;
        }
        expr = expr.get(5..expr.len() - 1)?.trim_ascii();
    }
    eval_calc_tree_anchors_at_depth(trimmed, ctx, limits, anchors, depth)
}

/// Evaluate a math expression, keeping undecided min()/max() as a tree.
pub fn eval_calc_tree(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<CalcLength> {
    eval_calc_tree_anchors_at_depth(input, ctx, limits, AnchorFunctions::default(), 0)
}

fn eval_calc_tree_anchors_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    anchors: AnchorFunctions,
    depth: usize,
) -> Option<CalcLength> {
    let trimmed = input.trim_ascii();
    let value = eval_quantity_with(trimmed, ctx, limits, anchors, true, false, depth)?;
    if is_math_function(trimmed) && matches!(value, Quantity::Scalar(Dim::Num, _)) {
        return None;
    }
    into_calc_length(value)
}

pub(crate) fn normalize_number(v: f64) -> f64 {
    let v = if v.is_nan() { 0.0 } else { v };
    v.clamp(f64::from(f32::MIN), f64::from(f32::MAX))
}
pub(crate) fn is_math_function(input: &str) -> bool {
    input
        .split_once('(')
        .is_some_and(|(name, _)| parse_func_name(name.trim_ascii()).is_some())
}

fn has_calc_prefix(s: &str) -> bool {
    s.get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("calc("))
}

pub(crate) fn parse_css_number(text: &str) -> Option<f64> {
    let (num, after) = split_number_unit(text)?;
    (after.is_empty() && num.is_finite()).then_some(num)
}

/// Evaluate a math expression to a finite number, accepting plain numeric input.
/// Refuses any expression that carries a unit.
pub fn eval_number(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f64> {
    eval_number_at_depth(input, ctx, limits, 0)
}

pub(crate) fn eval_number_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    depth: usize,
) -> Option<f64> {
    let trimmed = input.trim_ascii();
    if let Some(num) = parse_css_number(trimmed) {
        return Some(num);
    }
    eval_math_number_at_depth(trimmed, ctx, limits, depth).map(normalize_number)
}

/// Value of a math function that yields a number, before NaN becomes 0 and range clamping.
pub(crate) fn eval_math_number(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f64> {
    eval_math_number_at_depth(input, ctx, limits, 0)
}

fn eval_math_number_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    depth: usize,
) -> Option<f64> {
    if !is_math_function(input) {
        return None;
    }
    match eval_quantity_at_depth(input, ctx, limits, false, depth)? {
        Quantity::Scalar(Dim::Num, n) => Some(n),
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
        return parse_css_number(raw).map(|pct| normalize_number(pct / 100.0));
    }
    if let Some(num) = parse_css_number(trimmed) {
        return Some(num);
    }
    if !is_math_function(trimmed) {
        return None;
    }
    match eval_quantity(trimmed, ctx, limits, true)? {
        Quantity::Scalar(Dim::Num, n) => Some(normalize_number(n)),
        Quantity::Len { px, pct, prov } if !prov.has_len() && px == 0.0 && !pct.is_nan() => {
            Some(normalize_number(pct / 100.0))
        }
        _ => None,
    }
}

/// Evaluate a <time> expression to seconds; refuses numbers and other units.
pub fn eval_time(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f32> {
    match eval_quantity(input.trim_ascii(), ctx, limits, false)? {
        Quantity::Scalar(Dim::Time, seconds) => Some(normalize_number(seconds) as f32),
        _ => None,
    }
}

pub(crate) fn eval_number_constant(input: &str, limits: &StyleLimits) -> Option<f64> {
    let trimmed = input.trim_ascii();
    if !is_math_function(trimmed) {
        return None;
    }
    if has_unit_or_size_token(trimmed)? || needs_element_context(trimmed) {
        return None;
    }
    eval_number(trimmed, &EvalContext::default(), limits)
}
#[inline(never)]
fn parse_simple_token(input: &str, ctx: &EvalContext, pct_allowed: bool) -> Option<Quantity> {
    if input.is_empty() {
        return None;
    }
    let (num, after) = split_number_unit(input)?;
    if after.is_empty() {
        return finite_num(num);
    }
    if after == "%" {
        if !pct_allowed {
            return None;
        }
        return (num as f32).is_finite().then_some(Quantity::Len {
            px: 0.0,
            pct: num,
            prov: Provenance::PCT,
        });
    }
    let unit = parse_unit(after)?;
    let px = num * unit_px(unit, ctx);
    (px as f32).is_finite().then_some(Quantity::Len {
        px,
        pct: 0.0,
        prov: Provenance::LEN,
    })
}

fn eval_quantity(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pct_allowed: bool,
) -> Option<Quantity> {
    eval_quantity_at_depth(input, ctx, limits, pct_allowed, 0)
}

fn eval_quantity_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    pct_allowed: bool,
    depth: usize,
) -> Option<Quantity> {
    eval_quantity_with(
        input,
        ctx,
        limits,
        AnchorFunctions::default(),
        pct_allowed,
        false,
        depth,
    )
}

/// Parse a whole `calc-size()` that cannot fold into a plain length or percentage.
pub fn parse_calc_size_keyword(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<CalcNode> {
    match eval_quantity_with(
        input,
        ctx,
        limits,
        AnchorFunctions::default(),
        true,
        true,
        0,
    )? {
        Quantity::Expr(node) if matches!(node.as_ref(), CalcNode::CalcSize { .. }) => Some(*node),
        _ => None,
    }
}

fn eval_quantity_with(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    anchors: AnchorFunctions,
    pct_allowed: bool,
    keyword_basis_allowed: bool,
    depth: usize,
) -> Option<Quantity> {
    let trimmed = input.trim_ascii();
    if let Some(value) = parse_simple_token(trimmed, ctx, pct_allowed) {
        return Some(value);
    }
    let max_depth = (limits.max_nesting_depth as usize).min(128);
    let mut cursor = LexerCursor::new(trimmed, 0);
    let calc_size_allowed =
        matches!(cursor.peek(), Some(Tok::Func(FuncKind::CalcSize))) && cursor.calc_size_is_whole();
    let mut parser = Parser {
        input: trimmed,
        cursor,
        max_depth,
        ctx,
        anchors,
        size_basis: None,
        calc_size_allowed,
        keyword_basis_allowed,
        pct_allowed,
        in_math: false,
    };
    let value = parser.parse_bp(0, depth)?;
    if parser.cursor.failed || parser.cursor.peek().is_some() {
        return None;
    }
    if let Quantity::Expr(node) = &value {
        node.fits(max_depth * 4).then_some(())?;
    }
    Some(value)
}

ci_lookup!(
    #[inline(never)]
    parse_unit,
    unit_cases -> LengthUnit,
    [
        PX = "px" => Px,
        EM = "em" => Em,
        REM = "rem" => Rem,
        VW = "vw" => Vw,
        VH = "vh" => Vh,
        VMIN = "vmin" => Vmin,
        VMAX = "vmax" => Vmax,
        SVW = "svw" => Svw,
        SVH = "svh" => Svh,
        LVW = "lvw" => Lvw,
        LVH = "lvh" => Lvh,
        DVW = "dvw" => Dvw,
        DVH = "dvh" => Dvh,
        VI = "vi" => Vi,
        VB = "vb" => Vb,
        SVI = "svi" => Svi,
        SVB = "svb" => Svb,
        LVI = "lvi" => Lvi,
        LVB = "lvb" => Lvb,
        DVI = "dvi" => Dvi,
        DVB = "dvb" => Dvb,
        SVMIN = "svmin" => Svmin,
        SVMAX = "svmax" => Svmax,
        LVMIN = "lvmin" => Lvmin,
        LVMAX = "lvmax" => Lvmax,
        DVMIN = "dvmin" => Dvmin,
        DVMAX = "dvmax" => Dvmax,
        CM = "cm" => Cm,
        MM = "mm" => Mm,
        Q_UNIT = "q" => Q,
        IN = "in" => In,
        PT = "pt" => Pt,
        PC = "pc" => Pc,
        CH = "ch" => Ch,
        EX = "ex" => Ex,
        IC = "ic" => Ic,
        CAP = "cap" => Cap,
        REX = "rex" => Rex,
        RCH = "rch" => Rch,
        RIC = "ric" => Ric,
        RCAP = "rcap" => Rcap,
        LH = "lh" => Lh,
        RLH = "rlh" => Rlh,
        CQW = "cqw" => Cqw,
        CQH = "cqh" => Cqh,
        CQI = "cqi" => Cqi,
        CQB = "cqb" => Cqb,
        CQMIN = "cqmin" => Cqmin,
        CQMAX = "cqmax" => Cqmax,
    ]
);

/// True for a length unit accepted by `attr()`.
pub(crate) fn is_length_unit(s: &str) -> bool {
    parse_unit(s).is_some()
}

#[inline]
fn zoom_value(value: f64, ctx: &EvalContext) -> f64 {
    if ctx.zoom == 1.0 {
        value
    } else {
        value * f64::from(ctx.zoom)
    }
}

#[inline]
fn root_ratio(ratio: f32, ctx: &EvalContext) -> f64 {
    zoom_value(f64::from(ctx.root_font_size) * f64::from(ratio), ctx)
}

#[inline]
fn unit_px(unit: LengthUnit, ctx: &EvalContext) -> f64 {
    let base = match unit {
        Px => 1.0,
        Cm => 96.0 / 2.54,
        Mm => 96.0 / 25.4,
        Q => 96.0 / 101.6,
        In => 96.0,
        Pt => 96.0 / 72.0,
        Pc => 16.0,
        _ => return unit_px_relative(unit, ctx),
    };
    zoom_value(base, ctx)
}

#[inline(never)]
fn unit_px_relative(unit: LengthUnit, ctx: &EvalContext) -> f64 {
    let vw = zoom_value(f64::from(ctx.viewport_width) / 100.0, ctx);
    let vh = zoom_value(f64::from(ctx.viewport_height) / 100.0, ctx);
    let cqw = zoom_value(f64::from(ctx.container_width) / 100.0, ctx);
    let cqh = zoom_value(f64::from(ctx.container_height) / 100.0, ctx);
    let font = f64::from(ctx.font_size);
    let horizontal = matches!(ctx.writing_mode, WritingMode::HorizontalTb);
    let (vi, vb) = if horizontal { (vw, vh) } else { (vh, vw) };
    let (cqi, cqb) = if horizontal { (cqw, cqh) } else { (cqh, cqw) };
    match unit {
        Px | Cm | Mm | Q | In | Pt | Pc => unit_px(unit, ctx),
        Em => font,
        Rem => zoom_value(f64::from(ctx.root_font_size), ctx),
        Vw | Svw | Lvw | Dvw => vw,
        Vh | Svh | Lvh | Dvh => vh,
        Vi | Svi | Lvi | Dvi => vi,
        Vb | Svb | Lvb | Dvb => vb,
        Vmin | Svmin | Lvmin | Dvmin => vw.min(vh),
        Vmax | Svmax | Lvmax | Dvmax => vw.max(vh),
        Ch => font * f64::from(ctx.ch_ratio),
        Ex => font * f64::from(ctx.ex_ratio),
        Ic => font * f64::from(ctx.ic_ratio),
        Cap => font * f64::from(ctx.cap_ratio),
        Rex => root_ratio(ctx.ex_ratio, ctx),
        Rch => root_ratio(ctx.ch_ratio, ctx),
        Ric => root_ratio(ctx.ic_ratio, ctx),
        Rcap => root_ratio(ctx.cap_ratio, ctx),
        Lh => f64::from(ctx.line_height),
        Rlh => zoom_value(f64::from(ctx.root_line_height), ctx),
        Cqw => cqw,
        Cqh => cqh,
        Cqi => cqi,
        Cqb => cqb,
        Cqmin => cqw.min(cqh),
        Cqmax => cqw.max(cqh),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum FuncKind {
    Calc,
    Min,
    Max,
    Clamp,
    Round,
    Mod,
    Rem,
    Hypot,
    Log,
    Abs,
    Sign,
    Progress,
    Random,
    CalcSize,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Pow,
    Sqrt,
    Exp,
    Anchor,
    AnchorSize,
    SiblingIndex,
    SiblingCount,
}

fn is_math_func(kind: FuncKind) -> bool {
    !matches!(
        kind,
        FuncKind::Anchor | FuncKind::AnchorSize | FuncKind::SiblingIndex | FuncKind::SiblingCount
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok {
    Num(f64, Option<LengthUnit>),
    Angle(f64),
    Time(f64),
    Pct(f64),
    Func(FuncKind),
    Kw(&'static str),
    Sym(u8),
    Dashed(u32, u32),
}

ci_lookup!(
    parse_angle,
    angle_cases -> f64,
    [
        DEG = "deg" => 1.0,
        RAD = "rad" => 180.0 / std::f64::consts::PI,
        GRAD = "grad" => 0.9,
        TURN = "turn" => 360.0,
    ]
);

ci_lookup!(
    parse_time,
    time_cases -> f64,
    [
        S = "s" => 1.0,
        MS = "ms" => 0.001,
    ]
);

ci_lookup!(
    #[inline(never)]
    parse_keyword_tok,
    keyword_cases -> Tok,
    [
        PI = "pi" => Tok::Num(std::f64::consts::PI, None),
        E = "e" => Tok::Num(std::f64::consts::E, None),
        NAN = "nan" => Tok::Num(f64::NAN, None),
        INFINITY = "infinity" => Tok::Num(f64::INFINITY, None),
        NEAREST = "nearest" => Tok::Kw("nearest"),
        UP = "up" => Tok::Kw("up"),
        DOWN = "down" => Tok::Kw("down"),
        TO_ZERO = "to-zero" => Tok::Kw("to-zero"),
        AUTO = "auto" => Tok::Kw("auto"),
        FIXED = "fixed" => Tok::Kw("fixed"),
        ANY = "any" => Tok::Kw("any"),
        SIZE = "size" => Tok::Kw("size"),
        CONTENT = "content" => Tok::Kw("content"),
        NONE = "none" => Tok::Kw("none"),
        STRETCH = "stretch" => Tok::Kw("stretch"),
        INSIDE = "inside" => Tok::Kw("inside"),
        OUTSIDE = "outside" => Tok::Kw("outside"),
        TOP = "top" => Tok::Kw("top"),
        LEFT = "left" => Tok::Kw("left"),
        RIGHT = "right" => Tok::Kw("right"),
        BOTTOM = "bottom" => Tok::Kw("bottom"),
        START = "start" => Tok::Kw("start"),
        END = "end" => Tok::Kw("end"),
        SELF_END = "self-end" => Tok::Kw("self-end"),
        CENTER = "center" => Tok::Kw("center"),
        WIDTH = "width" => Tok::Kw("width"),
        HEIGHT = "height" => Tok::Kw("height"),
        BLOCK = "block" => Tok::Kw("block"),
        INLINE = "inline" => Tok::Kw("inline"),
    ];
    |name| {
        ci_eq_any(
            name,
            &[
                "fit-content",
                "min-content",
                "max-content",
                "self-start",
                "self-block",
                "self-inline",
                "element-scoped",
            ],
        )
        .map(Tok::Kw)
    }
);

ci_lookup!(
    #[inline(never)]
    parse_func_name,
    func_cases -> FuncKind,
    [
        CALC = "calc" => FuncKind::Calc,
        MIN = "min" => FuncKind::Min,
        MAX = "max" => FuncKind::Max,
        CLAMP = "clamp" => FuncKind::Clamp,
        ROUND = "round" => FuncKind::Round,
        MOD = "mod" => FuncKind::Mod,
        REM = "rem" => FuncKind::Rem,
        SIN = "sin" => FuncKind::Sin,
        COS = "cos" => FuncKind::Cos,
        TAN = "tan" => FuncKind::Tan,
        ASIN = "asin" => FuncKind::Asin,
        ACOS = "acos" => FuncKind::Acos,
        ATAN = "atan" => FuncKind::Atan,
        ATAN2 = "atan2" => FuncKind::Atan2,
        POW = "pow" => FuncKind::Pow,
        SQRT = "sqrt" => FuncKind::Sqrt,
        HYPOT = "hypot" => FuncKind::Hypot,
        LOG = "log" => FuncKind::Log,
        EXP = "exp" => FuncKind::Exp,
        ABS = "abs" => FuncKind::Abs,
        SIGN = "sign" => FuncKind::Sign,
        PROGRESS = "progress" => FuncKind::Progress,
        RANDOM = "random" => FuncKind::Random,
        ANCHOR = "anchor" => FuncKind::Anchor,
    ];
    |name| match ci_eq_any(
        name,
        &[
            "calc-size",
            "anchor-size",
            "sibling-index",
            "sibling-count",
            "-webkit-calc",
        ],
    ) {
        Some("calc-size") => Some(FuncKind::CalcSize),
        Some("anchor-size") => Some(FuncKind::AnchorSize),
        Some("sibling-index") => Some(FuncKind::SiblingIndex),
        Some("sibling-count") => Some(FuncKind::SiblingCount),
        Some("-webkit-calc") => Some(FuncKind::Calc),
        _ => None,
    }
);

const POW10: [u64; 16] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
    10_000_000_000,
    100_000_000_000,
    1_000_000_000_000,
    10_000_000_000_000,
    100_000_000_000_000,
    1_000_000_000_000_000,
];

pub(crate) fn split_number_unit(s: &str) -> Option<(f64, &str)> {
    let mut rest = s.as_bytes();
    let mut consumed = 0usize;
    let mut neg = false;
    if rest.first() == Some(&b'-') {
        neg = true;
        rest = rest.get(1..).unwrap_or(&[]);
        consumed += 1;
    } else if rest.first() == Some(&b'+') {
        rest = rest.get(1..).unwrap_or(&[]);
        consumed += 1;
    }
    let mut digits = 0usize;
    let mut frac_digits = 0usize;
    let mut val = 0u64;
    while let Some((&b, tail)) = rest.split_first() {
        if !b.is_ascii_digit() {
            break;
        }
        val = val.wrapping_mul(10).wrapping_add((b - b'0') as u64);
        digits += 1;
        rest = tail;
        consumed += 1;
    }
    if rest.first() == Some(&b'.') {
        rest = rest.get(1..).unwrap_or(&[]);
        consumed += 1;
        let frac_start = digits;
        while let Some((&b, tail)) = rest.split_first() {
            if !b.is_ascii_digit() {
                break;
            }
            val = val.wrapping_mul(10).wrapping_add((b - b'0') as u64);
            digits += 1;
            frac_digits += 1;
            rest = tail;
            consumed += 1;
        }
        if digits == frac_start {
            return None;
        }
    }
    if digits == 0 {
        return None;
    }
    let mut has_exp = false;
    if rest.first().is_some_and(|&b| matches!(b, b'e' | b'E')) {
        let mut exp_rest = rest.get(1..).unwrap_or(&[]);
        let mut exp_consumed = consumed + 1;
        if exp_rest.first().is_some_and(|&b| matches!(b, b'+' | b'-')) {
            exp_rest = exp_rest.get(1..).unwrap_or(&[]);
            exp_consumed += 1;
        }
        let exp_start = exp_consumed;
        while let Some((&db, exp_tail)) = exp_rest.split_first() {
            if !db.is_ascii_digit() {
                break;
            }
            exp_rest = exp_tail;
            exp_consumed += 1;
        }
        if exp_consumed > exp_start {
            consumed = exp_consumed;
            has_exp = true;
        }
    }
    let num = if !has_exp && digits <= 15 {
        let mag = if frac_digits == 0 {
            val as f64
        } else {
            (val as f64) / (POW10[frac_digits] as f64)
        };
        if neg {
            -mag
        } else {
            mag
        }
    } else {
        crate::ascii::parse_css_f64(s.get(..consumed)?)?
    };
    if num.is_finite() {
        return Some((num, s.get(consumed..)?));
    }
    if num.is_nan() {
        return None;
    }
    let clamped = if num < 0.0 { f64::MIN } else { f64::MAX };
    Some((clamped, s.get(consumed..)?))
}

#[inline(never)]
fn lex_dashed(rest: &[u8], start: usize) -> Option<(Tok, usize)> {
    let name = rest.get(2..)?;
    let count = name
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        .count();
    if count == 0 {
        return None;
    }
    let end = start + 2 + count;
    Some((Tok::Dashed(start as u32, end as u32), end))
}

#[inline(never)]
fn lex_number(input: &str, start: usize) -> Option<(Tok, usize)> {
    let rest = input.get(start..)?;
    let (num, after) = split_number_unit(rest)?;
    let i = start + (rest.len() - after.len());
    if after.starts_with('%') {
        return Some((Tok::Pct(num), i + 1));
    }
    let unit_len = after.bytes().take_while(u8::is_ascii_alphabetic).count();
    let unit_text = after.get(..unit_len)?;
    if let Some(factor) = parse_angle(unit_text) {
        return Some((Tok::Angle(num * factor), i + unit_len));
    }
    if let Some(factor) = parse_time(unit_text) {
        return Some((Tok::Time(num * factor), i + unit_len));
    }
    let unit = if unit_len == 0 {
        None
    } else {
        Some(parse_unit(unit_text)?)
    };
    Some((Tok::Num(num, unit), i + unit_len))
}

#[inline(never)]
fn lex_ident(input: &str, start: usize) -> Option<(Tok, usize)> {
    let rest = input.as_bytes().get(start..)?;
    let name_len = rest
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'-')
        .count();
    let i = start + name_len;
    let name = input.get(start..i)?;
    if rest.get(name_len) != Some(&b'(') {
        return Some((parse_keyword_tok(name)?, i));
    }
    Some((Tok::Func(parse_func_name(name)?), i + 1))
}

fn lex_at(input: &str, rest: &[u8], start: usize) -> Option<(Tok, usize)> {
    let (&c, tail) = rest.split_first()?;
    if c == b'-' && matches!(tail.first(), Some(b'w' | b'W')) {
        return lex_ident(input, start);
    }
    if c == b'-' && tail.first() == Some(&b'-') {
        return lex_dashed(rest, start);
    }
    if matches!(c, b'(' | b')' | b',' | b'+' | b'-' | b'*' | b'/') {
        return Some((Tok::Sym(c), start + 1));
    }
    match c {
        b'0'..=b'9' | b'.' => lex_number(input, start),
        b'a'..=b'z' | b'A'..=b'Z' => lex_ident(input, start),
        _ => None,
    }
}

/// Streaming token source: lexes one token on demand instead of buffering.
struct LexerCursor<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    peeked: Option<Tok>,
    failed: bool,
    space_before: bool,
}

impl<'a> LexerCursor<'a> {
    fn new(input: &'a str, pos: usize) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos,
            peeked: None,
            failed: false,
            space_before: false,
        }
    }

    #[inline]
    fn peek(&mut self) -> Option<Tok> {
        match self.peeked {
            Some(tok) => Some(tok),
            None => self.fill(),
        }
    }

    #[inline]
    fn advance(&mut self) {
        self.peeked = None;
    }

    #[inline(never)]
    fn fill(&mut self) -> Option<Tok> {
        let tok = self.pull()?;
        self.peeked = Some(tok);
        Some(tok)
    }

    fn pull(&mut self) -> Option<Tok> {
        let bytes = self.bytes;
        let mut rest = bytes.get(self.pos..)?;
        let mut spaced = false;
        while let Some((&c, tail)) = rest.split_first() {
            if c.is_ascii_whitespace() {
                spaced = true;
                rest = tail;
                continue;
            }
            let i = bytes.len() - rest.len();
            if c == b'/' && tail.first() == Some(&b'*') {
                let Some(next) = skip_comment(self.input, bytes, i) else {
                    return self.fail();
                };
                rest = bytes.get(next..).unwrap_or(&[]);
                continue;
            }
            let Some((tok, next)) = lex_at(self.input, rest, i) else {
                return self.fail();
            };
            self.pos = next;
            self.space_before = spaced;
            return Some(tok);
        }
        self.pos = bytes.len() - rest.len();
        self.space_before = false;
        None
    }

    #[cold]
    #[inline(never)]
    fn fail(&mut self) -> Option<Tok> {
        self.failed = true;
        None
    }

    /// True when the already-peeked calc-size( closes on the last token.
    #[cold]
    #[inline(never)]
    fn calc_size_is_whole(&self) -> bool {
        let mut cursor = LexerCursor::new(self.input, self.pos);
        let mut depth = 0usize;
        loop {
            match cursor.peek() {
                Some(Tok::Func(_)) | Some(Tok::Sym(b'(')) => depth += 1,
                Some(Tok::Sym(b')')) if depth == 0 => {
                    cursor.advance();
                    return !cursor.failed && cursor.peek().is_none();
                }
                Some(Tok::Sym(b')')) => depth -= 1,
                Some(_) => {}
                None => return false,
            }
            cursor.advance();
        }
    }
}

fn has_unit_or_size_token(input: &str) -> Option<bool> {
    let mut cursor = LexerCursor::new(input, 0);
    loop {
        match cursor.peek() {
            Some(tok) => {
                if matches!(tok, Tok::Num(_, Some(_)) | Tok::Pct(_))
                    || matches!(tok, Tok::Kw(name) if name == "size")
                {
                    return Some(true);
                }
                cursor.advance();
            }
            None => return (!cursor.failed).then_some(false),
        }
    }
}

/// True when a value uses a relative length unit or an element-dependent function,
/// so it can only be resolved per element.
pub(crate) fn needs_element_context(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphabetic()).any(|word| {
        crate::ascii::eq_ci(word, "sibling")
            || crate::ascii::eq_ci(word, "anchor")
            || crate::ascii::eq_ci(word, "random")
            || matches!(parse_unit(word), Some(unit) if !is_fixed_unit(unit))
    })
}

fn is_fixed_unit(unit: LengthUnit) -> bool {
    matches!(unit, Px | Cm | Mm | Q | In | Pt | Pc)
}

#[inline(never)]
fn skip_comment(input: &str, bytes: &[u8], start: usize) -> Option<usize> {
    let rest = input.get(start + 2..)?;
    Some(
        rest.find("*/")
            .map_or(bytes.len(), |end| start + 2 + end + 2),
    )
}

/// Scalar dimension of a `Quantity::Scalar`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dim {
    Num,
    Angle,
    Time,
}

/// Provenance of a `Quantity::Len`: which kinds of terms contributed to it.
#[derive(Clone, Copy, Debug)]
struct Provenance(u8);

impl Provenance {
    const LEN: Self = Self(1);
    const PCT: Self = Self(2);

    fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn has_len(self) -> bool {
        self.0 & Self::LEN.0 != 0
    }

    fn has_pct(self) -> bool {
        self.0 & Self::PCT.0 != 0
    }
}

#[derive(Clone, Debug)]
enum Quantity {
    Scalar(Dim, f64),
    Len { px: f64, pct: f64, prov: Provenance },
    Expr(Box<CalcNode>),
}

impl Quantity {
    fn is_nan(&self) -> bool {
        match self {
            Self::Scalar(_, v) => v.is_nan(),
            Self::Len { px, pct, .. } => px.is_nan() || pct.is_nan(),
            Self::Expr(_) => false,
        }
    }
}
fn scalar(dim: Dim, v: f64) -> Option<Quantity> {
    Some(Quantity::Scalar(dim, v))
}

fn finite_num(v: f64) -> Option<Quantity> {
    scalar(Dim::Num, v)
}

fn len_with(px: f64, pct: f64, prov: Provenance) -> Option<Quantity> {
    Some(Quantity::Len { px, pct, prov })
}

fn finite_len(px: f64, pct: f64) -> Option<Quantity> {
    len_with(px, pct, Provenance::LEN)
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
        px: clamp_length_px(clamp_f32(px)),
        pct: clamp_f32(pct),
    })
}

fn to_node(q: Quantity) -> Option<CalcNode> {
    match q {
        Quantity::Len { px, pct, .. } => linear_node(px, pct),
        Quantity::Expr(node) => {
            if node.is_number_expr() {
                None
            } else {
                Some(*node)
            }
        }
        Quantity::Scalar(..) => None,
    }
}

fn node_provenance(pct: f32) -> Provenance {
    if pct != 0.0 {
        Provenance::LEN.union(Provenance::PCT)
    } else {
        Provenance::LEN
    }
}

fn quantity_from_node(node: CalcNode) -> Option<Quantity> {
    match node {
        CalcNode::Linear { px, pct } => {
            len_with(f64::from(px), f64::from(pct), node_provenance(pct))
        }
        other => Some(Quantity::Expr(Box::new(other))),
    }
}

#[cfg(test)]
std::thread_local! { static FLATTEN_MOVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[cfg(test)]
std::thread_local! { static SUM_MOVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn flatten_into(items: &mut Vec<CalcNode>, mut inner: Vec<CalcNode>) {
    #[cfg(test)]
    FLATTEN_MOVES.set(FLATTEN_MOVES.get() + inner.len());
    items.append(&mut inner);
}

fn combine_minmax(a: CalcNode, b: CalcNode, want_min: bool) -> Option<Quantity> {
    if a == b {
        return quantity_from_node(a);
    }
    let mut items = Vec::new();
    for node in [a, b] {
        match (want_min, node) {
            (true, CalcNode::Min(inner)) => flatten_into(&mut items, inner),
            (false, CalcNode::Max(inner)) => flatten_into(&mut items, inner),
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

#[inline(never)]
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
            #[cfg(test)]
            SUM_MOVES.set(SUM_MOVES.get() + 1);
            parts.push(other);
            Some(())
        }
    }
}

#[derive(Default)]
struct ExprSum {
    items: Vec<CalcNode>,
    px: f64,
    pct: f64,
    has_linear: bool,
}

impl ExprSum {
    fn collect(&mut self, node: CalcNode) -> Option<()> {
        collect_sum(
            node,
            &mut self.items,
            &mut self.px,
            &mut self.pct,
            &mut self.has_linear,
        )
    }

    fn finish(mut self) -> Option<Quantity> {
        if self.has_linear && (self.px != 0.0 || self.pct != 0.0) {
            self.items.insert(0, linear_node(self.px, self.pct)?);
        }
        match self.items.len() {
            0 => finite_len(0.0, 0.0),
            1 => quantity_from_node(self.items.pop()?),
            _ => Some(Quantity::Expr(Box::new(CalcNode::Sum(self.items)))),
        }
    }
}

/// Fold a `+`/`-` chain containing an expression in one pass into one `Sum`.
fn sum_terms(first: Quantity, rest: InlineVec<Quantity, 4>) -> Option<Quantity> {
    let mut sum = ExprSum::default();
    let mut linear_len: Option<(f64, f64)> = None;
    for term in std::iter::once(first).chain(rest) {
        match term {
            Quantity::Len { px, pct, .. } => {
                if px.is_nan() || pct.is_nan() {
                    return finite_len(f64::NAN, 0.0);
                }
                if let Some((lp, lq)) = linear_len.as_mut() {
                    *lp += px;
                    *lq += pct;
                } else {
                    sum.collect(linear_node(px, pct)?)?;
                }
            }
            Quantity::Expr(node) => {
                if let Some((px, pct)) = linear_len.take() {
                    sum.collect(linear_node(px, pct)?)?;
                }
                sum.collect(*node)?;
            }
            Quantity::Scalar(..) => return None,
        }
    }
    if let Some((px, pct)) = linear_len {
        return len_with(px, pct, node_provenance(clamp_f32(pct)));
    }
    sum.finish()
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

#[inline(never)]
fn scale_node(node: CalcNode, factor: f64) -> Option<Quantity> {
    if factor == 0.0 {
        return finite_len(0.0, 0.0);
    }
    if factor == 1.0 {
        return quantity_from_node(node);
    }
    let factor_f32 = clamp_f32(factor);
    match node {
        CalcNode::Linear { px, pct } => len_with(
            f64::from(px) * factor,
            f64::from(pct) * factor,
            node_provenance(pct),
        ),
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

#[inline(never)]
fn neg(q: Quantity) -> Option<Quantity> {
    match q {
        Quantity::Scalar(dim, v) => scalar(dim, -v),
        Quantity::Len { px, pct, prov } => len_with(-px, -pct, prov),
        Quantity::Expr(node) => quantity_from_node(neg_node(*node)?),
    }
}

#[inline(never)]
fn apply(op: u8, a: Quantity, b: Quantity) -> Option<Quantity> {
    match (op, a, b) {
        (b'+', Quantity::Scalar(d1, x), Quantity::Scalar(d2, y)) if d1 == d2 => scalar(d1, x + y),
        (b'-', Quantity::Scalar(d1, x), Quantity::Scalar(d2, y)) if d1 == d2 => scalar(d1, x - y),
        (
            b'+',
            Quantity::Len {
                px: p1,
                pct: q1,
                prov: v1,
            },
            Quantity::Len {
                px: p2,
                pct: q2,
                prov: v2,
            },
        ) => len_with(p1 + p2, q1 + q2, v1.union(v2)),
        (
            b'-',
            Quantity::Len {
                px: p1,
                pct: q1,
                prov: v1,
            },
            Quantity::Len {
                px: p2,
                pct: q2,
                prov: v2,
            },
        ) => len_with(p1 - p2, q1 - q2, v1.union(v2)),
        (b'*', Quantity::Scalar(Dim::Num, n), Quantity::Scalar(d, v))
        | (b'*', Quantity::Scalar(d, v), Quantity::Scalar(Dim::Num, n)) => scalar(d, v * n),
        (b'*', Quantity::Len { px, pct, prov }, Quantity::Scalar(Dim::Num, n))
        | (b'*', Quantity::Scalar(Dim::Num, n), Quantity::Len { px, pct, prov }) => {
            let scale = |v: f64, present: bool| if present { v * n } else { 0.0 };
            len_with(scale(px, prov.has_len()), scale(pct, prov.has_pct()), prov)
        }
        (b'/', Quantity::Scalar(d, x), Quantity::Scalar(Dim::Num, y)) => scalar(d, x / y),
        (b'/', Quantity::Scalar(d1, x), Quantity::Scalar(d2, y)) if d1 == d2 => finite_num(x / y),
        (b'/', Quantity::Len { px, pct, prov }, Quantity::Scalar(Dim::Num, y)) => {
            let divide = |v: f64, present: bool| if present { v / y } else { 0.0 };
            len_with(
                divide(px, prov.has_len()),
                divide(pct, prov.has_pct()),
                prov,
            )
        }
        (
            b'/',
            Quantity::Len {
                px: p1, pct: q1, ..
            },
            Quantity::Len {
                px: p2, pct: q2, ..
            },
        ) => {
            if q1 == 0.0 && q2 == 0.0 {
                finite_num(p1 / p2)
            } else if p1 == 0.0 && p2 == 0.0 {
                finite_num(q1 / q2)
            } else {
                None
            }
        }
        (b'*', Quantity::Expr(node), Quantity::Scalar(Dim::Num, n))
        | (b'*', Quantity::Scalar(Dim::Num, n), Quantity::Expr(node)) => scale_node(*node, n),
        (b'/', Quantity::Expr(node), Quantity::Scalar(Dim::Num, y)) => scale_node(*node, 1.0 / y),
        (b'*', Quantity::Len { px, pct, .. }, Quantity::Expr(node))
        | (b'*', Quantity::Expr(node), Quantity::Len { px, pct, .. })
            if node.is_number_expr() =>
        {
            let len = linear_node(px, pct)?;
            let operands = vec![len, *node];
            Some(Quantity::Expr(Box::new(CalcNode::Call {
                kind: CalcCall::Mul,
                operands,
            })))
        }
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

#[inline(never)]
fn compare_pick(a: Quantity, b: Quantity, want_min: bool) -> Option<Quantity> {
    if a.is_nan() || b.is_nan() {
        return match (a, b) {
            (Quantity::Scalar(d1, _), Quantity::Scalar(d2, _)) if d1 == d2 => {
                (d1 != Dim::Time).then_some(Quantity::Scalar(d1, f64::NAN))
            }
            (Quantity::Len { .. }, Quantity::Len { .. })
            | (Quantity::Len { .. }, Quantity::Expr(_))
            | (Quantity::Expr(_), Quantity::Len { .. }) => finite_len(f64::NAN, 0.0),
            _ => None,
        };
    }
    match (a, b) {
        (Quantity::Scalar(d1, x), Quantity::Scalar(d2, y)) if d1 == d2 => {
            scalar(d1, pick(x, y, want_min))
        }
        (
            Quantity::Len {
                px: p1,
                pct: q1,
                prov: v1,
            },
            Quantity::Len {
                px: p2,
                pct: q2,
                prov: v2,
            },
        ) => {
            if q1 == 0.0 && q2 == 0.0 {
                return len_with(pick(p1, p2, want_min), 0.0, v1.union(v2));
            }
            if p1 == 0.0 && p2 == 0.0 {
                return len_with(0.0, pick(q1, q2, want_min), v1.union(v2));
            }
            combine_minmax(linear_node(p1, q1)?, linear_node(p2, q2)?, want_min)
        }
        (a, b) => combine_minmax(to_node(a)?, to_node(b)?, want_min),
    }
}

fn minmax(args: &[Quantity], want_min: bool) -> Option<Quantity> {
    #[cfg(test)]
    crate::test_support::bump_work(args.len());
    let mut best = Some(args.first()?.clone());
    let mut flat: Option<Vec<CalcNode>> = None;
    for arg in args.get(1..)? {
        let arg = arg.clone();
        if let Some(items) = flat.as_mut() {
            if arg.is_nan() {
                return finite_len(f64::NAN, 0.0);
            }
            let node = to_node(arg)?;
            match (want_min, node) {
                (true, CalcNode::Min(inner)) | (false, CalcNode::Max(inner)) => {
                    if items.as_slice() == inner.as_slice() {
                        continue;
                    }
                    flatten_into(items, inner);
                }
                (_, other) => items.push(other),
            }
            continue;
        }
        let next = compare_pick(best.take()?, arg, want_min)?;
        best = match (want_min, next) {
            (true, Quantity::Expr(node)) => match *node {
                CalcNode::Min(items) => {
                    flat = Some(items);
                    None
                }
                node => Some(Quantity::Expr(Box::new(node))),
            },
            (false, Quantity::Expr(node)) => match *node {
                CalcNode::Max(items) => {
                    flat = Some(items);
                    None
                }
                node => Some(Quantity::Expr(Box::new(node))),
            },
            (_, other) => Some(other),
        };
    }
    if let Some(items) = flat {
        let node = if want_min {
            CalcNode::Min(items)
        } else {
            CalcNode::Max(items)
        };
        return Some(Quantity::Expr(Box::new(node)));
    }
    best
}

fn num_arg(q: &Quantity) -> Option<f64> {
    match q {
        Quantity::Scalar(Dim::Num, v) => Some(*v),
        _ => None,
    }
}

fn unary_num(args: &[Quantity], f: fn(f64) -> f64) -> Option<Quantity> {
    let [q] = args else {
        return None;
    };
    finite_num(f(num_arg(q)?))
}

fn unary_angle_num(args: &[Quantity], f: fn(f64) -> f64) -> Option<Quantity> {
    let [q] = args else {
        return None;
    };
    let radians = match q {
        Quantity::Scalar(Dim::Num, v) => *v,
        Quantity::Scalar(Dim::Angle, degrees) => degrees.to_radians(),
        _ => return None,
    };
    finite_num(f(radians))
}

fn unary_inverse_angle(args: &[Quantity], f: fn(f64) -> f64) -> Option<Quantity> {
    let [q] = args else {
        return None;
    };
    scalar(Dim::Angle, f(num_arg(q)?).to_degrees())
}

fn atan2_quantity(args: &[Quantity]) -> Option<Quantity> {
    let [a, b] = args else {
        return None;
    };
    let (y, x) = match (a, b) {
        (Quantity::Scalar(d1, y), Quantity::Scalar(d2, x)) if d1 == d2 => (*y, *x),
        (Quantity::Len { px: y, pct: p1, .. }, Quantity::Len { px: x, pct: p2, .. })
            if *p1 == 0.0 && *p2 == 0.0 =>
        {
            (*y, *x)
        }
        (Quantity::Len { px: y, pct: p1, .. }, Quantity::Len { px: x, pct: p2, .. })
            if *y == 0.0 && *x == 0.0 =>
        {
            (*p1, *p2)
        }
        _ => return None,
    };
    scalar(Dim::Angle, y.atan2(x).to_degrees())
}

fn binary_map(a: &Quantity, b: &Quantity, f: impl Fn(f64, f64) -> Option<f64>) -> Option<Quantity> {
    match (a, b) {
        (Quantity::Scalar(d1, x), Quantity::Scalar(d2, y)) if d1 == d2 => scalar(*d1, f(*x, *y)?),
        (
            Quantity::Len {
                px: x,
                pct: p,
                prov: v1,
            },
            Quantity::Len {
                px: y,
                pct: q,
                prov: v2,
            },
        ) => {
            let prov = v1.union(*v2);
            if *p == 0.0 && *q == 0.0 {
                len_with(f(*x, *y)?, 0.0, prov)
            } else if *x == 0.0 && *y == 0.0 {
                len_with(0.0, f(*p, *q)?, prov)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn is_length_like(q: &Quantity) -> bool {
    match q {
        Quantity::Len { .. } => true,
        Quantity::Expr(node) => !node.is_number_expr(),
        _ => false,
    }
}

fn deferred_call(kind: FuncKind, a: Quantity, b: Quantity) -> Option<Quantity> {
    let kind = match kind {
        FuncKind::Mod => CalcCall::Mod,
        FuncKind::Rem => CalcCall::Rem,
        _ => return None,
    };
    for q in [&a, &b] {
        if let Quantity::Len { px, pct, .. } = q {
            if px.is_nan() || pct.is_nan() {
                return finite_len(f64::NAN, 0.0);
            }
        }
    }
    let operands = vec![to_node(a)?, to_node(b)?];
    Some(Quantity::Expr(Box::new(CalcNode::Call { kind, operands })))
}

fn binary_quantity(
    args: Vec<Quantity>,
    kind: FuncKind,
    f: fn(f64, f64) -> Option<f64>,
) -> Option<Quantity> {
    let [a, b]: [Quantity; 2] = args.try_into().ok()?;
    if let Some(value) = binary_map(&a, &b, f) {
        return Some(value);
    }
    if is_length_like(&a) && is_length_like(&b) {
        return deferred_call(kind, a, b);
    }
    None
}

fn hypot_quantity(args: Vec<Quantity>) -> Option<Quantity> {
    if let Some(Quantity::Scalar(dim, _)) = args.first() {
        let dim = *dim;
        let sum = args.iter().try_fold(0.0, |acc, q| match q {
            Quantity::Scalar(other, v) if *other == dim => Some(acc + v * v),
            _ => None,
        })?;
        return scalar(dim, sum.sqrt());
    }
    if args.is_empty() || !args.iter().all(is_length_like) {
        return None;
    }
    let all_px = args
        .iter()
        .all(|q| matches!(q, Quantity::Len { pct: 0.0, .. }));
    let all_pct = args
        .iter()
        .all(|q| matches!(q, Quantity::Len { px: 0.0, .. }));
    if all_px || all_pct {
        let mut prov = Provenance(0);
        let sum = args.iter().try_fold(0.0, |acc, q| match q {
            Quantity::Len { px, pct, prov: p } => {
                let value = if all_px { *px } else { *pct };
                prov = prov.union(*p);
                Some(acc + value * value)
            }
            _ => None,
        })?;
        return if all_px {
            len_with(sum.sqrt(), 0.0, prov)
        } else {
            len_with(0.0, sum.sqrt(), prov)
        };
    }
    let mut operands = Vec::with_capacity(args.len());
    for q in args {
        if let Quantity::Len { px, pct, .. } = &q {
            if px.is_nan() || pct.is_nan() {
                return finite_len(f64::NAN, 0.0);
            }
        }
        operands.push(to_node(q)?);
    }
    Some(Quantity::Expr(Box::new(CalcNode::Call {
        kind: CalcCall::Hypot,
        operands,
    })))
}

fn eval_abs(args: Vec<Quantity>) -> Option<Quantity> {
    let mut args = args.into_iter();
    let q = args.next()?;
    if args.next().is_some() {
        return None;
    }
    match q {
        Quantity::Scalar(dim, v) => scalar(dim, v.abs()),
        Quantity::Len { px, pct, prov } if pct == 0.0 => len_with(px.abs(), 0.0, prov),
        Quantity::Len { px, pct, prov } if px == 0.0 => len_with(0.0, pct.abs(), prov),
        Quantity::Len { px, pct, .. } if px.is_nan() || pct.is_nan() => finite_len(f64::NAN, 0.0),
        Quantity::Len { px, pct, .. } => {
            let node = linear_node(px, pct)?;
            Some(Quantity::Expr(Box::new(CalcNode::Abs(Box::new(node)))))
        }
        Quantity::Expr(node) => {
            if node.is_number_expr() {
                return None;
            }
            #[cfg(test)]
            crate::test_support::bump_work(1);
            Some(Quantity::Expr(Box::new(CalcNode::Abs(node))))
        }
    }
}

fn eval_sign(args: Vec<Quantity>) -> Option<Quantity> {
    let mut args = args.into_iter();
    let q = args.next()?;
    if args.next().is_some() {
        return None;
    }
    match q {
        Quantity::Scalar(_, v) => finite_num(css_sign(v)),
        Quantity::Len { px, pct, .. } if pct == 0.0 => finite_num(css_sign(px)),
        Quantity::Len { px, pct, .. } if px == 0.0 => finite_num(css_sign(pct)),
        Quantity::Len { px, pct, .. } if px.is_nan() || pct.is_nan() => finite_num(f64::NAN),
        Quantity::Len { px, pct, .. } => {
            let node = linear_node(px, pct)?;
            Some(Quantity::Expr(Box::new(CalcNode::Call {
                kind: CalcCall::Sign,
                operands: vec![node],
            })))
        }
        Quantity::Expr(node) => {
            if node.is_number_expr() {
                return None;
            }
            Some(Quantity::Expr(Box::new(CalcNode::Call {
                kind: CalcCall::Sign,
                operands: vec![*node],
            })))
        }
    }
}

enum RandomKey {
    Default,
    Named(Box<str>),
    Fixed(f64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RandomKind {
    Num,
    Angle,
    Time,
    Len,
}

fn hash_u64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn random_base(ctx: &EvalContext, key: &RandomKey) -> f64 {
    match key {
        RandomKey::Fixed(value) => {
            let value = value.clamp(0.0, 1.0);
            if value == 1.0 {
                f64::from(f32::from_bits(1.0f32.to_bits() - 1))
            } else {
                value
            }
        }
        RandomKey::Default | RandomKey::Named(_) => {
            let seed = (u64::from(ctx.element_id) << 32) | u64::from(ctx.random_property);
            let hash = match key {
                RandomKey::Named(name) => {
                    let mut h = seed;
                    for &byte in name.as_bytes() {
                        h = (h ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3);
                    }
                    hash_u64(h)
                }
                _ => hash_u64(seed),
            };
            (hash >> 11) as f64 / (1u64 << 53) as f64
        }
    }
}

fn random_value(base: f64, min: f64, max: f64, step: Option<f64>) -> f64 {
    if !(max > min) {
        return min;
    }
    let mut value = min + base * (max - min);
    if let Some(step) = step {
        if step > 0.0 {
            value = min + ((value - min) / step).round() * step;
        }
    }
    value
}

fn random_kind(q: &Quantity) -> Option<RandomKind> {
    match q {
        Quantity::Scalar(Dim::Num, _) => Some(RandomKind::Num),
        Quantity::Scalar(Dim::Angle, _) => Some(RandomKind::Angle),
        Quantity::Scalar(Dim::Time, _) => Some(RandomKind::Time),
        Quantity::Len { .. } => Some(RandomKind::Len),
        Quantity::Expr(node) if !node.is_number_expr() => Some(RandomKind::Len),
        _ => None,
    }
}

fn eval_random(ctx: &EvalContext, key: RandomKey, args: Vec<Quantity>) -> Option<Quantity> {
    if args.len() < 2 || args.len() > 3 {
        return None;
    }
    let kind = random_kind(args.first()?)?;
    if !args.iter().all(|q| random_kind(q) == Some(kind)) {
        return None;
    }
    let base = random_base(ctx, &key);
    if kind == RandomKind::Len {
        let all_px = args
            .iter()
            .all(|q| matches!(q, Quantity::Len { pct: 0.0, .. }));
        let all_pct = args
            .iter()
            .all(|q| matches!(q, Quantity::Len { px: 0.0, .. }));
        if all_px || all_pct {
            let mut prov = Provenance(0);
            let mut values = [0.0; 3];
            for (i, q) in args.iter().enumerate() {
                let Quantity::Len { px, pct, prov: p } = q else {
                    return None;
                };
                values[i] = if all_px { *px } else { *pct };
                prov = prov.union(*p);
            }
            let step = (args.len() == 3).then_some(values[2]);
            let result = random_value(base, values[0], values[1], step);
            return if all_px {
                len_with(result, 0.0, prov)
            } else {
                len_with(0.0, result, prov)
            };
        }
        let mut operands = Vec::with_capacity(args.len() + 1);
        operands.push(linear_node(base, 0.0)?);
        for q in args {
            operands.push(to_node(q)?);
        }
        return Some(Quantity::Expr(Box::new(CalcNode::Call {
            kind: CalcCall::Random,
            operands,
        })));
    }
    let mut values = [0.0; 3];
    for (i, q) in args.iter().enumerate() {
        let Quantity::Scalar(_, v) = q else {
            return None;
        };
        values[i] = *v;
    }
    let step = (args.len() == 3).then_some(values[2]);
    let result = random_value(base, values[0], values[1], step);
    let dim = match kind {
        RandomKind::Num => Dim::Num,
        RandomKind::Angle => Dim::Angle,
        _ => Dim::Time,
    };
    scalar(dim, result)
}

fn progress_quantity(args: &[Quantity]) -> Option<Quantity> {
    let [a, b, c] = args else {
        return None;
    };
    let (value, from, to) = match (a, b, c) {
        (Quantity::Scalar(d1, x), Quantity::Scalar(d2, y), Quantity::Scalar(d3, z))
            if d1 == d2 && d2 == d3 =>
        {
            (*x, *y, *z)
        }
        (
            Quantity::Len { px: x, pct: p1, .. },
            Quantity::Len { px: y, pct: p2, .. },
            Quantity::Len { px: z, pct: p3, .. },
        ) if *p1 == 0.0 && *p2 == 0.0 && *p3 == 0.0 => (*x, *y, *z),
        (
            Quantity::Len { px: x, pct: p1, .. },
            Quantity::Len { px: y, pct: p2, .. },
            Quantity::Len { px: z, pct: p3, .. },
        ) if *x == 0.0 && *y == 0.0 && *z == 0.0 => (*p1, *p2, *p3),
        _ => return None,
    };
    finite_num(((value - from) / (to - from)).clamp(0.0, 1.0))
}

#[inline(never)]
fn eval_call(kind: FuncKind, args: Vec<Quantity>) -> Option<Quantity> {
    match kind {
        FuncKind::Min => minmax(&args, true),
        FuncKind::Max => minmax(&args, false),
        FuncKind::Abs => eval_abs(args),
        FuncKind::Sign => eval_sign(args),
        FuncKind::Progress => progress_quantity(&args),
        FuncKind::Atan2 => atan2_quantity(&args),
        _ => eval_rare_call(kind, args),
    }
}

const PI_OVER_2_HI: f64 = f64::from_bits(0x3ff9_21fb_5440_0000);
const PI_OVER_2_LO: f64 = f64::from_bits(0x3dd0_b461_1a62_6331);
const TAU: f64 = std::f64::consts::TAU;
const FRAC_2_PI: f64 = std::f64::consts::FRAC_2_PI;
const SIN_TERMS: [f64; 6] = [
    -1.0 / 6.0,
    1.0 / 120.0,
    -1.0 / 5040.0,
    1.0 / 362880.0,
    -1.0 / 39916800.0,
    1.0 / 6227020800.0,
];
const COS_TERMS: [f64; 7] = [
    -1.0 / 2.0,
    1.0 / 24.0,
    -1.0 / 720.0,
    1.0 / 40320.0,
    -1.0 / 3628800.0,
    1.0 / 479001600.0,
    -1.0 / 87178291200.0,
];

/// Cody-Waite reduction of `x` to `[-pi/4, pi/4]` plus quadrant bits.
fn reduce_quadrant(x: f64) -> (f64, i32) {
    let r = if x.abs() < 1e9 { x } else { x.rem_euclid(TAU) };
    let k = (r * FRAC_2_PI + 0.5).floor();
    let reduced = (r - k * PI_OVER_2_HI) - k * PI_OVER_2_LO;
    (reduced, (k as i32) & 3)
}

fn eval_terms(r2: f64, terms: &[f64]) -> f64 {
    let mut acc = 0.0;
    for &c in terms.iter().rev() {
        acc = c + r2 * acc;
    }
    acc
}

fn sin_cos_poly(r: f64) -> (f64, f64) {
    let r2 = r * r;
    let s = r * (1.0 + r2 * eval_terms(r2, &SIN_TERMS));
    let c = 1.0 + r2 * eval_terms(r2, &COS_TERMS);
    (s, c)
}

fn css_sin(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let (r, q) = reduce_quadrant(x);
    let (s, c) = sin_cos_poly(r);
    match q {
        0 => s,
        1 => c,
        2 => -s,
        _ => -c,
    }
}

fn css_cos(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let (r, q) = reduce_quadrant(x);
    let (s, c) = sin_cos_poly(r);
    match q {
        0 => c,
        1 => -s,
        2 => -c,
        _ => s,
    }
}

fn css_tan(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let (r, q) = reduce_quadrant(x);
    let (s, c) = sin_cos_poly(r);
    if q & 1 == 0 {
        s / c
    } else {
        -c / s
    }
}

#[derive(Clone, Copy)]
enum MathOp {
    Unary(fn(f64) -> f64),
    Inverse(fn(f64) -> f64),
    Angle(fn(f64) -> f64),
    Binary(fn(f64, f64) -> Option<f64>),
    BinaryNum(fn(f64, f64) -> Option<f64>),
    Hypot,
    Log,
}
fn css_mod(x: f64, y: f64) -> f64 {
    x - y * (x / y).floor()
}

fn css_rem(x: f64, y: f64) -> f64 {
    x % y
}

fn css_sign(v: f64) -> f64 {
    if v.is_nan() {
        return f64::NAN;
    }
    (v > 0.0) as u8 as f64 - (v < 0.0) as u8 as f64
}

type MathFnSpec = (FuncKind, MathOp);
const MATH_FNS: &[MathFnSpec] = &[
    (FuncKind::Mod, MathOp::Binary(|x, y| Some(css_mod(x, y)))),
    (FuncKind::Rem, MathOp::Binary(|x, y| Some(css_rem(x, y)))),
    (FuncKind::Sin, MathOp::Angle(css_sin)),
    (FuncKind::Cos, MathOp::Angle(css_cos)),
    (FuncKind::Tan, MathOp::Angle(css_tan)),
    (FuncKind::Asin, MathOp::Inverse(f64::asin)),
    (FuncKind::Acos, MathOp::Inverse(f64::acos)),
    (FuncKind::Atan, MathOp::Inverse(f64::atan)),
    (FuncKind::Pow, MathOp::BinaryNum(|x, y| Some(x.powf(y)))),
    (FuncKind::Sqrt, MathOp::Unary(f64::sqrt)),
    (FuncKind::Exp, MathOp::Unary(f64::exp)),
    (FuncKind::Hypot, MathOp::Hypot),
    (FuncKind::Log, MathOp::Log),
];
#[cold]
#[inline(never)]
fn eval_rare_call(kind: FuncKind, args: Vec<Quantity>) -> Option<Quantity> {
    let op = MATH_FNS.iter().find(|(k, _)| *k == kind)?.1;
    match op {
        MathOp::Unary(f) => unary_num(&args, f),
        MathOp::Inverse(f) => unary_inverse_angle(&args, f),
        MathOp::Angle(f) => unary_angle_num(&args, f),
        MathOp::Binary(f) => binary_quantity(args, kind, f),
        MathOp::BinaryNum(f) => {
            let [a, b] = args.as_slice() else {
                return None;
            };
            finite_num(f(num_arg(a)?, num_arg(b)?)?)
        }
        MathOp::Hypot => hypot_quantity(args),
        MathOp::Log => match args.as_slice() {
            [Quantity::Scalar(Dim::Num, x)] => finite_num(x.ln()),
            [Quantity::Scalar(Dim::Num, x), Quantity::Scalar(Dim::Num, b)] => finite_num(x.log(*b)),
            _ => None,
        },
    }
}

fn into_calc_length(value: Quantity) -> Option<CalcLength> {
    match value {
        Quantity::Scalar(Dim::Num, n) => (n == 0.0).then_some(CalcLength::Px(0.0)),
        Quantity::Scalar(..) => None,
        Quantity::Len { px, pct, prov } => {
            let (px_nan, pct_nan) = (px.is_nan(), pct.is_nan());
            if px_nan {
                return Some(CalcLength::Px(0.0));
            }
            let px = clamp_length_px(px as f32);
            if pct_nan && px != 0.0 {
                return Some(CalcLength::Px(0.0));
            }
            let pct = clamp_f32(pct);
            if pct_nan {
                return Some(CalcLength::Pct(0.0));
            }
            if pct == 0.0 {
                if !prov.has_pct() {
                    return Some(CalcLength::Px(px));
                }
                if px == 0.0 {
                    return Some(CalcLength::Pct(0.0));
                }
                return Some(CalcLength::Calc { px, pct: 0.0 });
            }
            if px == 0.0 {
                return Some(CalcLength::Pct(pct));
            }
            Some(CalcLength::Calc { px, pct })
        }
        Quantity::Expr(node) => {
            if node.is_number_expr() {
                None
            } else {
                Some(CalcLength::Expr(*node))
            }
        }
    }
}

pub fn eval_angle(input: &str, ctx: &EvalContext, limits: &StyleLimits) -> Option<f64> {
    eval_angle_at_depth(input, ctx, limits, 0)
}

pub(crate) fn eval_angle_at_depth(
    input: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
    depth: usize,
) -> Option<f64> {
    let trimmed = input.trim_ascii();
    match eval_quantity_at_depth(trimmed, ctx, limits, false, depth)? {
        Quantity::Scalar(Dim::Angle, deg) => Some(normalize_number(deg)),
        _ => None,
    }
}

enum ParsedBasis {
    Foldable(Quantity),
    Stored(CalcSizeBasis, Option<Quantity>),
}

struct Parser<'a> {
    input: &'a str,
    cursor: LexerCursor<'a>,
    max_depth: usize,
    ctx: &'a EvalContext,
    anchors: AnchorFunctions,
    size_basis: Option<Quantity>,
    calc_size_allowed: bool,
    keyword_basis_allowed: bool,
    pct_allowed: bool,
    in_math: bool,
}

impl Parser<'_> {
    #[inline]
    fn peek(&mut self) -> Option<Tok> {
        self.cursor.peek()
    }

    fn sign_adjacent(&self) -> bool {
        let bytes = self.input.as_bytes();
        let Some(&next) = bytes.get(self.cursor.pos) else {
            return false;
        };
        if next.is_ascii_whitespace() || next == b'(' {
            return false;
        }
        if next == b'/' && bytes.get(self.cursor.pos + 1) == Some(&b'*') {
            return false;
        }
        if !next.is_ascii_alphabetic() {
            return true;
        }
        let rest = self.input.get(self.cursor.pos..).unwrap_or("");
        let name_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
            .count();
        rest.as_bytes().get(name_len) != Some(&b'(')
    }

    #[inline]
    fn op_spaced(&self) -> bool {
        self.cursor.space_before
            && self
                .input
                .as_bytes()
                .get(self.cursor.pos)
                .is_some_and(|b| b.is_ascii_whitespace())
    }

    #[inline]
    fn eat(&mut self, sym: u8) -> Option<()> {
        if matches!(self.peek(), Some(Tok::Sym(c)) if c == sym) {
            self.cursor.advance();
            return Some(());
        }
        None
    }

    #[inline]
    fn bump(&mut self) -> Option<()> {
        self.cursor.advance();
        Some(())
    }

    #[inline(never)]
    fn parse_bp(&mut self, min_bp: u8, depth: usize) -> Option<Quantity> {
        #[cfg(test)]
        crate::test_support::bump_work(1);
        if depth > self.max_depth {
            return None;
        }
        let mut left = self.prefix(depth)?;
        let mut rest: InlineVec<Quantity, 4> = InlineVec::new();
        while let Some(tok) = self.peek() {
            let (op, bp) = match tok {
                Tok::Sym(op @ (b'+' | b'-')) if self.in_math && self.op_spaced() => (op, 1u8),
                Tok::Sym(op @ (b'*' | b'/')) if self.in_math => (op, 2u8),
                _ => break,
            };
            if bp < min_bp {
                break;
            }
            if bp == 1 {
                self.bump()?;
                let right = self.parse_bp(bp + 1, depth)?;
                let expr = matches!(left, Quantity::Expr(_)) || matches!(right, Quantity::Expr(_));
                if !expr && rest.is_empty() {
                    left = apply(op, left, right)?;
                    continue;
                }
                let term = if op == b'-' { neg(right)? } else { right };
                rest.push(term);
                continue;
            }
            self.bump()?;
            let right = self.parse_bp(bp + 1, depth)?;
            left = apply(op, left, right)?;
        }
        if rest.is_empty() {
            Some(left)
        } else {
            sum_terms(left, rest)
        }
    }

    #[inline(never)]
    fn prefix(&mut self, depth: usize) -> Option<Quantity> {
        if depth > self.max_depth {
            return None;
        }
        match self.peek()? {
            Tok::Sym(b'+') => {
                self.bump()?;
                if !self.sign_adjacent() {
                    return None;
                }
                self.prefix(depth + 1)
            }
            Tok::Sym(b'-') => {
                self.bump()?;
                if !self.sign_adjacent() {
                    return None;
                }
                neg(self.prefix(depth + 1)?)
            }
            Tok::Sym(b'(') if self.in_math => {
                self.bump()?;
                let value = self.parse_bp(0, depth + 1)?;
                self.eat(b')')?;
                Some(value)
            }
            Tok::Func(kind) => {
                self.bump()?;
                let previous = self.in_math;
                self.in_math = previous || is_math_func(kind);
                let value = self.call(kind, depth);
                self.in_math = previous;
                value
            }
            Tok::Num(n, unit) => {
                self.bump()?;
                match unit {
                    Some(u) => finite_len(n * unit_px(u, self.ctx), 0.0),
                    None => finite_num(n),
                }
            }
            Tok::Angle(deg) => self.bump().map(|_| Quantity::Scalar(Dim::Angle, deg)),
            Tok::Time(v) => self.bump().map(|_| Quantity::Scalar(Dim::Time, v)),
            Tok::Pct(n) => {
                if !self.pct_allowed {
                    return None;
                }
                self.bump().map(|_| Quantity::Len {
                    px: 0.0,
                    pct: n,
                    prov: Provenance::PCT,
                })
            }
            Tok::Kw("size") => {
                self.bump()?;
                #[cfg(test)]
                crate::test_support::bump_work(1);
                self.size_basis.clone()
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn parse_args(&mut self, depth: usize, args: &mut Vec<Quantity>) -> Option<()> {
        loop {
            args.push(self.parse_bp(0, depth + 1)?);
            if matches!(self.peek(), Some(Tok::Sym(b','))) {
                self.cursor.advance();
                continue;
            }
            self.eat(b')')?;
            return Some(());
        }
    }

    fn parse_dashed(&mut self) -> Option<Box<str>> {
        let Tok::Dashed(start, end) = self.peek()? else {
            return None;
        };
        self.bump()?;
        let name = self.input.get(start as usize..end as usize)?;
        Some(name.into())
    }

    fn parse_anchor_side(&mut self, depth: usize) -> Option<AnchorSide> {
        if let Some(Tok::Kw(word)) = self.peek() {
            let keyword = AnchorSideKeyword::parse(word)?;
            self.bump()?;
            return Some(AnchorSide::Keyword(keyword));
        }
        let allowed = match self.peek()? {
            Tok::Pct(_) => self.pct_allowed,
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
            Quantity::Len { px, pct, .. } if px == 0.0 && pct.is_finite() => {
                Some(AnchorSide::Percentage(clamp_f32(pct)))
            }
            _ => None,
        }
    }

    fn parse_anchor_fallback(&mut self, depth: usize) -> Option<Box<CalcNode>> {
        let start = self.cursor.pos;
        let value = self.parse_bp(0, depth + 1)?;
        // The cursor may already have read the `)` after the value.
        let text = self.input.get(start..self.cursor.pos)?;
        let text = text.trim_ascii_end().trim_end_matches(')').trim_ascii();
        let node = match value {
            Quantity::Scalar(Dim::Num, 0.0) if parse_css_number(text) == Some(0.0) => {
                CalcNode::Linear { px: 0.0, pct: 0.0 }
            }
            Quantity::Scalar(..) => return None,
            Quantity::Len { px, pct, .. } => linear_node(px, pct)?,
            Quantity::Expr(node) => *node,
        };
        Some(Box::new(node))
    }

    fn parse_anchor_tail(&mut self, depth: usize) -> Option<Option<Box<CalcNode>>> {
        if !matches!(self.peek(), Some(Tok::Sym(b','))) {
            return Some(None);
        }
        self.bump()?;
        Some(Some(self.parse_anchor_fallback(depth)?))
    }

    #[cold]
    #[inline(never)]
    fn call_anchor(&mut self, depth: usize) -> Option<Quantity> {
        let mut target = self.parse_dashed();
        let side = self.parse_anchor_side(depth)?;
        if target.is_none() {
            target = self.parse_dashed();
        }
        let fallback = self.parse_anchor_tail(depth)?;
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
        self.bump()?;
        Some(keyword)
    }

    #[cold]
    #[inline(never)]
    fn call_anchor_size(&mut self, depth: usize) -> Option<Quantity> {
        let mut target = self.parse_dashed();
        let size = self.parse_anchor_size_keyword();
        if target.is_none() {
            target = self.parse_dashed();
        }
        let has_header = target.is_some() || size.is_some();
        let fallback = if has_header {
            self.parse_anchor_tail(depth)?
        } else if matches!(self.peek(), Some(Tok::Sym(b')'))) {
            None
        } else if matches!(self.peek(), Some(Tok::Sym(b','))) {
            return None;
        } else {
            Some(self.parse_anchor_fallback(depth)?)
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

    #[inline(never)]
    fn call_random(&mut self, depth: usize) -> Option<Quantity> {
        let key = match self.peek()? {
            Tok::Kw("fixed") | Tok::Kw("auto") | Tok::Kw("element-scoped") | Tok::Dashed(..) => {
                let key = self.parse_random_key()?;
                self.eat(b',')?;
                key
            }
            _ => RandomKey::Default,
        };
        let mut args = Vec::new();
        self.parse_args(depth, &mut args)?;
        eval_random(self.ctx, key, args)
    }

    fn parse_random_key(&mut self) -> Option<RandomKey> {
        match self.peek()? {
            Tok::Kw("fixed") => {
                self.bump()?;
                let Tok::Num(value, None) = self.peek()? else {
                    return None;
                };
                if !(0.0..=1.0).contains(&value) {
                    return None;
                }
                self.bump()?;
                Some(RandomKey::Fixed(value))
            }
            Tok::Kw("auto") | Tok::Kw("element-scoped") => {
                self.bump()?;
                Some(RandomKey::Default)
            }
            Tok::Dashed(start, end) => {
                self.bump()?;
                let name = self.input.get(start as usize..end as usize)?;
                if matches!(self.peek(), Some(Tok::Kw("element-scoped"))) {
                    self.bump()?;
                }
                Some(RandomKey::Named(name.into()))
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn call(&mut self, kind: FuncKind, depth: usize) -> Option<Quantity> {
        match kind {
            FuncKind::Random => self.call_random(depth),
            FuncKind::Anchor if self.anchors.anchor => self.call_anchor(depth),
            FuncKind::AnchorSize if self.anchors.anchor_size => self.call_anchor_size(depth),
            FuncKind::Anchor | FuncKind::AnchorSize => None,
            FuncKind::SiblingIndex | FuncKind::SiblingCount => {
                self.eat(b')')?;
                let index = if kind == FuncKind::SiblingIndex {
                    self.ctx.sibling_index
                } else {
                    self.ctx.sibling_count
                };
                Some(Quantity::Scalar(Dim::Num, f64::from(index)))
            }
            FuncKind::CalcSize if self.calc_size_allowed => {
                self.calc_size_allowed = false;
                self.call_calc_size(depth, false)
            }
            FuncKind::CalcSize => None,
            FuncKind::Clamp => self.call_clamp(depth),
            FuncKind::Round => self.call_round(depth),
            FuncKind::Calc => {
                let value = self.parse_bp(0, depth + 1)?;
                self.eat(b')')?;
                Some(value)
            }
            FuncKind::Atan2 => {
                let pct_allowed = self.pct_allowed;
                self.pct_allowed = true;
                let mut args: Vec<Quantity> = Vec::new();
                let parsed = self.parse_args(depth, &mut args);
                self.pct_allowed = pct_allowed;
                parsed?;
                eval_call(kind, args)
            }
            _ => {
                let mut args: Vec<Quantity> = Vec::new();
                self.parse_args(depth, &mut args)?;
                eval_call(kind, args)
            }
        }
    }

    #[inline(never)]
    fn call_clamp(&mut self, depth: usize) -> Option<Quantity> {
        let parse_optional = |p: &mut Self| -> Option<Option<Quantity>> {
            if !matches!(p.peek(), Some(Tok::Kw("none"))) {
                return Some(Some(p.parse_bp(0, depth + 1)?));
            }
            p.bump()?;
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
    fn call_round(&mut self, depth: usize) -> Option<Quantity> {
        let kw = match self.peek()? {
            Tok::Kw(k @ ("nearest" | "up" | "down" | "to-zero")) => {
                self.bump()?;
                self.eat(b',')?;
                k
            }
            _ => "nearest",
        };
        let first = self.parse_bp(0, depth + 1)?;
        let step = if matches!(self.peek(), Some(Tok::Sym(b','))) {
            self.cursor.advance();
            self.parse_bp(0, depth + 1)?
        } else {
            Quantity::Scalar(Dim::Num, 1.0)
        };
        self.eat(b')')?;
        binary_map(&first, &step, |x, y| {
            let step = y.abs();
            if step == 0.0 {
                return Some(f64::NAN);
            }
            let q = x / step;
            let r = match kw {
                "up" => q.ceil(),
                "down" => q.floor(),
                "to-zero" => q.trunc(),
                _ => (q + 0.5).floor(),
            };
            Some(r * step)
        })
    }

    #[cold]
    #[inline(never)]
    fn call_calc_size(&mut self, depth: usize, preserve: bool) -> Option<Quantity> {
        if depth > self.max_depth {
            return None;
        }
        let basis = match self.peek()? {
            Tok::Kw(
                name @ ("any" | "auto" | "fit-content" | "min-content" | "max-content" | "stretch"
                | "content"),
            ) if self.keyword_basis_allowed => {
                self.bump()?;
                let size = if name == "any" {
                    None
                } else {
                    Some(Quantity::Expr(Box::new(CalcNode::Size)))
                };
                ParsedBasis::Stored(CalcSizeBasis::Keyword(name), size)
            }
            Tok::Func(FuncKind::CalcSize) if self.keyword_basis_allowed => {
                self.bump()?;
                let Quantity::Expr(node) = self.call_calc_size(depth + 1, true)? else {
                    return None;
                };
                if !matches!(node.as_ref(), CalcNode::CalcSize { .. }) {
                    return None;
                }
                let size = Some(Quantity::Expr(Box::new(CalcNode::Size)));
                ParsedBasis::Stored(CalcSizeBasis::Node(node), size)
            }
            _ => match self.parse_bp(0, depth + 1)? {
                Quantity::Len { px, pct, prov } => {
                    ParsedBasis::Foldable(Quantity::Len { px, pct, prov })
                }
                Quantity::Expr(node) => ParsedBasis::Stored(
                    CalcSizeBasis::Node(node),
                    Some(Quantity::Expr(Box::new(CalcNode::Size))),
                ),
                _ => return None,
            },
        };
        self.eat(b',')?;
        let limit = self.max_depth * 4;
        let basis_height = match &basis {
            ParsedBasis::Stored(CalcSizeBasis::Node(node), _) => node.height(),
            _ => 0,
        };
        if basis_height >= limit {
            return None;
        }
        #[cfg(test)]
        crate::test_support::bump_work(1);
        let size_basis = match &basis {
            ParsedBasis::Foldable(q) => Some(q.clone()),
            ParsedBasis::Stored(_, size) => size.clone(),
        };
        let previous = std::mem::replace(&mut self.size_basis, size_basis);
        let previous_max = self.max_depth;
        self.max_depth = previous_max.min((limit - basis_height) / 4);
        let parsed = self.parse_bp(0, depth + 1).and_then(|value| {
            self.eat(b')')?;
            Some(value)
        });
        self.max_depth = previous_max;
        self.size_basis = previous;
        let value = parsed?;
        let basis = match basis {
            ParsedBasis::Foldable(_) if !preserve => {
                return match value {
                    Quantity::Scalar(..) => None,
                    other => Some(other),
                };
            }
            ParsedBasis::Foldable(q) => CalcSizeBasis::Node(Box::new(to_node(q)?)),
            ParsedBasis::Stored(basis, _) => basis,
        };
        let node = to_node(value)?;
        Some(Quantity::Expr(Box::new(CalcNode::CalcSize {
            basis,
            expr: Box::new(node),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computed::types::MAX_LENGTH_PX;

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
    fn math_operators_need_a_math_function_and_spaces() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(parse_length_or_pct("-1%-1%", &c, &l), None);
        assert_eq!(parse_length_or_pct("+3ex+3ex", &c, &l), None);
        assert_eq!(eval_number("hypot(1, -1-1)", &c, &l), None);
        assert_eq!(eval_number("hypot(calc(.5 - 0), -1-1)", &c, &l), None);
        assert_eq!(parse_length_or_pct("calc(1px - 1px)", &c, &l), px(0.0));
        assert_eq!(eval_number("hypot(1, -1 - 1)", &c, &l), Some(5.0f64.sqrt()));
    }

    #[test]
    fn calc_unary_prefix_depth_limit() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let deep = format!("calc({}1px)", "+".repeat(200));
        assert_eq!(eval_calc(&deep, &c, &l), None);
        let deep_neg = format!("calc({}1px)", "-".repeat(200));
        assert_eq!(eval_calc(&deep_neg, &c, &l), None);
        assert_eq!(eval_calc("calc(-10px + +5px)", &c, &l), px(-5.0));
        assert_eq!(eval_calc("calc(+++1px)", &c, &l), px(1.0));
    }

    #[test]
    fn calc_min_max_clamp() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(eval_calc("calc(10px + 5%)", &c, &l), calc(10.0, 5.0));
        assert_eq!(eval_calc("calc(2 * (10px + 5%))", &c, &l), calc(20.0, 10.0));
        assert_eq!(eval_calc("min(10px, 20px)", &c, &l), px(10.0));
        assert_eq!(eval_calc("max(10px, 20px)", &c, &l), px(20.0));
        assert_eq!(eval_calc("clamp(5px, 100px, 50px)", &c, &l), px(50.0));
        assert_eq!(eval_calc("calc(1px / 0)", &c, &l), px(MAX_LENGTH_PX));
        assert_eq!(eval_calc("calc(1px * 1px)", &c, &l), None);
        assert_eq!(eval_calc("calc(10px + 5)", &c, &l), None);
        assert_eq!(eval_calc("20px * 2", &c, &l), None);
        assert_eq!(eval_calc("100px / 2", &c, &l), None);
        assert_eq!(eval_calc("(10px)", &c, &l), None);
    }

    fn sample(expr: &str, basis: f32) -> f32 {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        match eval_calc_tree(expr, &c, &l).expect("expression") {
            CalcLength::Expr(node) => node.resolve(basis, 0.0),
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
    fn mixed_math_functions_keep_their_own_nodes() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let fmt = |input: &str| match parse_length_or_pct_tree(input, &c, &l) {
            Some(CalcLength::Expr(node)) => crate::computed::serialize::fmt_calc(&node),
            _ => panic!("not an expression: {input}"),
        };
        assert_eq!(fmt("abs(50% - 10px)"), "abs(50% - 10px)");
        assert_eq!(fmt("mod(50%, 10px)"), "mod(50%, 10px)");
        assert_eq!(fmt("rem(50%, 10px)"), "rem(50%, 10px)");
        assert_eq!(fmt("hypot(3px, 4%)"), "hypot(3px, 4%)");
        assert_eq!(
            fmt("calc(1px * sign(50% - 10px))"),
            "calc(1px * sign(50% - 10px))"
        );
        assert_eq!(sample("abs(50% - 10px)", 784.0), 382.0);
        assert_eq!(sample("mod(50%, 10px)", 784.0), 2.0);
        assert_eq!(sample("rem(50%, 10px)", 784.0), 2.0);
        assert_eq!(sample("calc(1px * sign(50% - 10px))", 784.0), 1.0);
        assert_eq!(parse_length_or_pct("sign(50% - 10px)", &c, &l), None);
    }

    #[test]
    fn random_matches_bounds_steps_and_element_seeds() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        for (input, expected) in [
            ("random(fixed 0.5, 10px, 20px)", px(15.0)),
            ("random(fixed 0, 1px, 2px)", px(1.0)),
            ("random(fixed 1, 1px, 2px)", px(2.0)),
            ("random(fixed 0.5, 1px, 10px, 4px)", px(5.0)),
            ("random(fixed 0.5, 1px, 10px, 5px)", px(6.0)),
            ("random()", None),
            ("random(1)", None),
            ("random(1px, 10)", None),
            ("random(1, 10, 2px)", None),
            ("random(element-shared, 1px, 2px)", None),
        ] {
            assert_eq!(eval_calc(input, &c, &l), expected, "{input}");
        }
        let first = EvalContext {
            element_id: 1,
            random_property: 1,
            ..c
        };
        let second = EvalContext {
            element_id: 2,
            random_property: 1,
            ..c
        };
        let one = eval_calc("random(1px, 100px)", &first, &l);
        assert_eq!(eval_calc("random(1px, 100px)", &first, &l), one);
        assert_ne!(eval_calc("random(1px, 100px)", &second, &l), one);
        assert!(matches!(one, Some(ResolvedLengthPct::Px(v)) if (1.0..=100.0).contains(&v)));
    }

    #[test]
    fn progress_ratio_matches_chrome() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        for (input, expected) in [
            ("calc(100px * progress(10px, 0px, 100px))", px(10.0)),
            ("calc(100px * progress(50%, 0%, 100%))", px(50.0)),
            ("calc(100px * progress(1s, 0s, 10s))", px(10.0)),
            ("calc(100px * progress(10px, 0px, 0px))", px(100.0)),
            ("calc(100px * progress(0px, 0px, 0px))", px(0.0)),
            ("calc(100px * progress(-1px, 0px, 0px))", px(0.0)),
            ("calc(100px * progress(10px, 10px, 10px))", px(0.0)),
            ("calc(100px * progress(50px, 100px, 0px))", px(50.0)),
            ("calc(100px * progress(50%, 0px, 100px))", None),
        ] {
            assert_eq!(eval_calc(input, &c, &l), expected, "{input}");
        }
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
        let deep = format!("calc({}1px{})", "(".repeat(500), ")".repeat(501));
        assert_eq!(eval_calc(&deep, &c, &l), None);
    }

    #[test]
    fn deep_nesting_and_long_sums_are_accepted() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let deep = format!("calc({}1px{})", "(".repeat(100), ")".repeat(100));
        assert_eq!(eval_calc(&deep, &c, &l), px(1.0));
        let sum = format!("calc({})", vec!["1px"; 10_000].join(" + "));
        assert_eq!(eval_calc(&sum, &c, &l), px(10_000.0));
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
        let nested = format!("{}min(1%, 2px){}", "abs(1px - ".repeat(60), ")".repeat(60));
        assert_eq!(sample(&nested, 100.0), 1.0);
        assert_eq!(eval_calc("1e40px", &c, &l), px(MAX_LENGTH_PX));
        assert_eq!(eval_calc("1e40%", &c, &l), pct(f32::MAX));
        assert_eq!(eval_calc("calc(10px + 5px)", &c, &l), px(15.0));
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
        assert_eq!(eval_angle("atan2(0, 1)", &c, &l), Some(0.0));
        assert_eq!(eval_calc("calc(100px * pow(2, 3))", &c, &l), px(800.0));
        assert_eq!(eval_calc("calc(10px * sqrt(9))", &c, &l), px(30.0));
        assert_eq!(eval_calc("calc(10px * hypot(3, 4))", &c, &l), px(50.0));
        assert_eq!(eval_calc("calc(10px * log(100, 10))", &c, &l), px(20.0));
        assert_eq!(eval_calc("calc(10px * exp(0))", &c, &l), px(10.0));
        assert_eq!(eval_calc("calc(100px * sin(0.25turn))", &c, &l), px(100.0));
        assert_eq!(eval_calc("calc(10px * sqrt(-1))", &c, &l), px(0.0));
        assert_eq!(eval_calc("calc(10px * log(0))", &c, &l), px(-MAX_LENGTH_PX));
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
        assert_eq!(eval_calc("calc-size(auto, 10px + 5px)", &c, &l), None);
        assert_eq!(eval_calc("calc-size(10px, size * 2)", &c, &l), px(20.0));
        assert_eq!(
            eval_calc("calc-size(100px, size + 10px)", &c, &l),
            px(110.0)
        );
        assert_eq!(eval_calc("calc-size(fit-content, size)", &c, &l), None);
        assert_eq!(eval_calc("round(10px, 0px)", &c, &l), px(0.0));
    }

    #[test]
    fn calc_size_keyword_basis_keeps_size_leaf() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let node = parse_calc_size_keyword("calc-size(auto, size)", &c, &l).expect("size");
        assert!(matches!(
            &node,
            CalcNode::CalcSize { basis: CalcSizeBasis::Keyword("auto"), expr }
                if matches!(expr.as_ref(), CalcNode::Size)
        ));
        let node =
            parse_calc_size_keyword("calc-size(min-content, size + 20px)", &c, &l).expect("sum");
        assert!(matches!(&node, CalcNode::CalcSize { .. }));
        assert_eq!(node.resolve(0.0, 50.0), 70.0);
        let node = parse_calc_size_keyword("calc-size(fit-content, 50% + size / 2)", &c, &l)
            .expect("scaled");
        assert_eq!(node.resolve(100.0, 40.0), 70.0);
        let node = parse_calc_size_keyword("calc-size(max-content, min(size, 30px))", &c, &l)
            .expect("min");
        assert_eq!(node.resolve(0.0, 10.0), 10.0);
        assert_eq!(node.resolve(0.0, 50.0), 30.0);
        let node = parse_calc_size_keyword("calc-size(stretch, size)", &c, &l).expect("stretch");
        assert!(matches!(
            node,
            CalcNode::CalcSize {
                basis: CalcSizeBasis::Keyword("stretch"),
                ..
            }
        ));
        let node = parse_calc_size_keyword("calc-size(auto, size / 0)", &c, &l).expect("inf");
        assert_eq!(node.resolve(0.0, 1.0), MAX_LENGTH_PX);
        assert_eq!(eval_calc("calc-size(auto, size)", &c, &l), None);
    }

    #[test]
    fn calc_size_expression_basis_stays_shared() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let node = parse_calc_size_keyword("calc-size(min(50%, 10px), max(size, 5px))", &c, &l)
            .expect("expr basis");
        assert!(matches!(
            &node,
            CalcNode::CalcSize { basis: CalcSizeBasis::Node(basis), expr }
                if matches!(basis.as_ref(), CalcNode::Min(_))
                    && matches!(expr.as_ref(), CalcNode::Max(items) if items.iter().any(|item| matches!(item, CalcNode::Size)))
        ));
        assert_eq!(node.resolve(100.0, 0.0), 10.0);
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
        assert_eq!(parse_css_number("1e400"), Some(f64::MAX));
        assert_eq!(parse_css_number("-1e400"), Some(f64::MIN));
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
        assert_eq!(eval_angle("/* c */45deg", &c, &l), Some(45.0));
        assert_eq!(eval_calc("mod(100%, 30%)", &c, &l), pct(10.0));
        assert_eq!(eval_calc("rem(100%, 30%)", &c, &l), pct(10.0));
        assert_eq!(eval_calc("hypot(30%, 40%)", &c, &l), pct(50.0));
        assert_eq!(eval_angle("atan2(100%, 100%)", &c, &l), Some(45.0));
    }

    #[test]
    fn nan_and_percentage_number_contexts() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        // WPT css-values/calc-infinity-nan-computed.html expects 0px and 0%.
        assert_eq!(eval_calc("calc(NaN * 1px)", &c, &l), px(0.0));
        assert_eq!(eval_calc("calc(NaN * 1%)", &c, &l), pct(0.0));
        assert_eq!(eval_calc("min(50%, NaN * 1px)", &c, &l), px(0.0));
        for input in [
            "calc(0px / 0 + 1px)",
            "calc(0px * infinity + 1px)",
            "calc(0px * NaN + 1px)",
            "calc(0px / NaN + 1px)",
            "calc(0% * infinity + 1px)",
        ] {
            assert_eq!(eval_calc(input, &c, &l), px(0.0), "{input}");
        }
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
    fn scalar_dims_reject_mixed_units_and_time_nan() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        for expr in [
            "calc(1deg + 1s)",
            "calc(1deg - 1)",
            "calc(2deg * 3deg)",
            "calc(2s * 3s)",
            "calc(2deg * 3s)",
            "calc(2 / 3deg)",
            "calc(2 / 3s)",
            "calc(2deg / 3s)",
            "min(1, 2px)",
            "min(1deg, 2px)",
            "min(1s, 2px)",
            "min(1, 2deg)",
            "max(1deg, 2s)",
        ] {
            // Every evaluator must refuse: each one accepts a single result type.
            assert_eq!(eval_calc(expr, &c, &l), None, "{expr}");
            assert_eq!(eval_number(expr, &c, &l), None, "{expr}");
            assert_eq!(eval_angle(expr, &c, &l), None, "{expr}");
            assert_eq!(eval_time(expr, &c, &l), None, "{expr}");
        }
        assert_eq!(eval_calc("calc(0deg)", &c, &l), None);
        assert_eq!(eval_calc("calc(0s)", &c, &l), None);
        // NaN picks keep Num and Angle, reject Time; each Dim keeps its unit.
        assert_eq!(eval_number("min(1, NaN * 1)", &c, &l), Some(0.0));
        assert_eq!(eval_angle("min(1deg, NaN * 1deg)", &c, &l), Some(0.0));
        assert_eq!(eval_time("min(1s, NaN * 1s)", &c, &l), None);
        assert_eq!(eval_time("calc(1s + 2s)", &c, &l), Some(3.0));
        assert_eq!(eval_time("abs(-2s)", &c, &l), Some(2.0));
        assert_eq!(eval_time("calc(2s * sign(3deg))", &c, &l), Some(2.0));
        assert_eq!(eval_angle("calc(4deg / 2)", &c, &l), Some(2.0));
        assert_eq!(eval_number("calc(4deg / 2deg)", &c, &l), Some(2.0));
        assert_eq!(eval_number("calc(1s / 2s)", &c, &l), Some(0.5));
        assert_eq!(eval_number("abs(-2deg)", &c, &l), None);
    }

    #[test]
    fn calc_size_refusals() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(eval_calc("calc(calc-size(auto, size))", &c, &l), None);
        assert_eq!(eval_calc("calc-size(0, 0px)", &c, &l), None);
        assert_eq!(eval_calc("calc-size(0px, 0)", &c, &l), None);
        assert_eq!(eval_calc("calc-size(30px, 25em)", &c, &l), px(400.0));
        assert_eq!(
            eval_calc("calc-size(10px, sign(size) * size)", &c, &l),
            px(10.0)
        );
    }

    #[test]
    fn calc_size_basis_depth_is_bounded_before_building_expr() {
        fn wrap(n: usize, leaf: &str) -> String {
            let mut s = leaf.to_owned();
            for _ in 0..n {
                s = format!("10px + 2 * clamp(1px, {s}, 10%)");
            }
            s
        }
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let deep = format!(
            "calc-size(calc-size({}, {}), 10px)",
            wrap(120, "50%"),
            wrap(120, "size")
        );
        assert_eq!(parse_calc_size_keyword(&deep, &c, &l), None);
        let ok = format!("calc-size(auto, {})", wrap(4, "size"));
        assert!(parse_calc_size_keyword(&ok, &c, &l).is_some());
    }

    #[test]
    fn anchor_fallback_rejects_math_number_zero() {
        let both = anchor_flags();
        assert!(anchor_node("anchor(--foo left, min(0))", both).is_none());
        assert!(anchor_node("anchor(--foo left, 0)", both).is_some());
    }

    #[test]
    fn calc_type_checks_percentages_and_calc_size_basis() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(eval_number("sign(10%)", &c, &l), None);
        assert_eq!(eval_number("calc(10% / 20%)", &c, &l), None);
        assert_eq!(eval_time("calc(sign(50%) * 1s)", &c, &l), None);
        assert_eq!(eval_angle("calc(sign(50%) * 1deg)", &c, &l), None);
        for input in ["calc-size(0, 0px)", "calc-size(0px, 0)", "calc-size(0, 0)"] {
            assert_eq!(eval_calc(input, &c, &l), None, "{input}");
        }
        assert_eq!(eval_calc("calc(10px * sign(50%))", &c, &l), px(10.0));
        assert_eq!(eval_number("calc(1 + sign(2px))", &c, &l), Some(2.0));
        assert_eq!(eval_calc("clamp(NaN * 1px, 50%, 100px)", &c, &l), px(0.0));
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

    fn ci_variants(name: &str) -> [String; 3] {
        let mixed: String = name
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if i % 2 == 0 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect();
        [name.to_string(), name.to_ascii_uppercase(), mixed]
    }

    fn check_cases<T: Copy + std::fmt::Debug + PartialEq>(
        parse: fn(&str) -> Option<T>,
        cases: &[(&str, T)],
    ) {
        for &(name, expected) in cases {
            for input in ci_variants(name) {
                assert_eq!(parse(&input), Some(expected), "{input}");
            }
        }
    }

    #[test]
    fn pack_ci_u64_rejects_and_packs_little_endian() {
        assert_eq!(pack_ci_u64(b""), 0);
        assert_eq!(pack_ci_u64(b"\0"), 0);
        assert_eq!(pack_ci_u64(b"px\0"), 0);
        assert_eq!(pack_ci_u64(b"123456789"), 0);
        assert_eq!(pack_ci_u64(b"pX"), u64::from(b'p') | (u64::from(b'x') << 8));
        assert_eq!(pack_ci_u64(b"px"), pack_ci_u64(b"PX"));
        assert_ne!(pack_ci_u64(b"px"), pack_ci_u64(b"p"));
    }

    #[test]
    fn ci_tables_match_any_case() {
        check_cases(parse_unit, unit_cases());
        check_cases(parse_angle, angle_cases());
        check_cases(parse_time, time_cases());
        check_cases(parse_func_name, func_cases());
        check_cases(
            AnchorSideKeyword::parse,
            AnchorSideKeyword::anchor_side_keyword_cases(),
        );
        check_cases(
            AnchorSizeKeyword::parse,
            AnchorSizeKeyword::anchor_size_keyword_cases(),
        );
        for &(name, expected) in keyword_cases() {
            if name == "nan" {
                for input in ci_variants(name) {
                    assert!(
                        matches!(parse_keyword_tok(&input), Some(Tok::Num(n, None)) if n.is_nan()),
                        "{input}"
                    );
                }
                continue;
            }
            for input in ci_variants(name) {
                assert_eq!(parse_keyword_tok(&input), Some(expected), "{input}");
            }
        }
        for (name, expected) in [
            ("calc-size", FuncKind::CalcSize),
            ("anchor-size", FuncKind::AnchorSize),
            ("sibling-index", FuncKind::SiblingIndex),
            ("sibling-count", FuncKind::SiblingCount),
        ] {
            for input in ci_variants(name) {
                assert_eq!(parse_func_name(&input), Some(expected), "{input}");
            }
        }
        for name in [
            "fit-content",
            "min-content",
            "max-content",
            "self-start",
            "self-block",
            "self-inline",
            "element-scoped",
        ] {
            for input in ci_variants(name) {
                assert_eq!(parse_keyword_tok(&input), Some(Tok::Kw(name)), "{input}");
            }
        }
        for input in ci_variants("self-start") {
            assert_eq!(
                AnchorSideKeyword::parse(&input),
                Some(AnchorSideKeyword::SelfStart),
                "{input}"
            );
        }
        for (name, expected) in [
            ("self-block", AnchorSizeKeyword::SelfBlock),
            ("self-inline", AnchorSizeKeyword::SelfInline),
        ] {
            for input in ci_variants(name) {
                assert_eq!(AnchorSizeKeyword::parse(&input), Some(expected), "{input}");
            }
        }
    }

    #[test]
    fn ci_tables_reject_invalid_inputs() {
        for input in [
            "",
            "\0",
            "px\0",
            "pxx",
            "pixels",
            "123456789",
            "self-blocked",
        ] {
            assert_eq!(parse_unit(input), None, "{input:?}");
            assert_eq!(parse_angle(input), None, "{input:?}");
            assert_eq!(parse_time(input), None, "{input:?}");
            assert_eq!(parse_func_name(input), None, "{input:?}");
            assert_eq!(parse_keyword_tok(input), None, "{input:?}");
            assert_eq!(AnchorSideKeyword::parse(input), None, "{input:?}");
            assert_eq!(AnchorSizeKeyword::parse(input), None, "{input:?}");
        }
    }

    #[test]
    fn root_font_units_use_root_font_size_and_ratio() {
        let limits = StyleLimits::default();
        let ctx = EvalContext {
            font_size: 20.0,
            root_font_size: 40.0,
            ch_ratio: 0.5,
            ex_ratio: 0.4,
            ic_ratio: 1.0,
            cap_ratio: 0.7,
            zoom: 2.0,
            ..EvalContext::default()
        };
        for (input, px) in [
            ("1rch", 40.0),
            ("1rex", 32.0),
            ("1ric", 80.0),
            ("1rcap", 56.0),
            ("2rch", 80.0),
            ("1ch", 10.0),
            ("1ex", 8.0),
        ] {
            assert_eq!(
                parse_length_or_pct(input, &ctx, &limits),
                Some(ResolvedLengthPct::Px(px)),
                "{input}"
            );
        }
    }

    #[test]
    fn viewport_axis_units_follow_writing_mode() {
        let limits = StyleLimits::default();
        let horizontal = EvalContext {
            viewport_width: 1000.0,
            viewport_height: 600.0,
            container_width: 200.0,
            container_height: 100.0,
            ..EvalContext::default()
        };
        let vertical = EvalContext {
            writing_mode: WritingMode::VerticalRl,
            ..horizontal
        };
        for (input, h, v) in [
            ("1vi", px(10.0), px(6.0)),
            ("1vb", px(6.0), px(10.0)),
            ("1svi", px(10.0), px(6.0)),
            ("1svb", px(6.0), px(10.0)),
            ("1lvi", px(10.0), px(6.0)),
            ("1lvb", px(6.0), px(10.0)),
            ("1dvi", px(10.0), px(6.0)),
            ("1dvb", px(6.0), px(10.0)),
            ("1svmin", px(6.0), px(6.0)),
            ("1svmax", px(10.0), px(10.0)),
            ("1lvmin", px(6.0), px(6.0)),
            ("1lvmax", px(10.0), px(10.0)),
            ("1dvmin", px(6.0), px(6.0)),
            ("1dvmax", px(10.0), px(10.0)),
            ("1vmin", px(6.0), px(6.0)),
            ("1vmax", px(10.0), px(10.0)),
            ("1vw", px(10.0), px(10.0)),
            ("1vh", px(6.0), px(6.0)),
            ("1cqi", px(2.0), px(1.0)),
            ("1cqb", px(1.0), px(2.0)),
            ("1cqw", px(2.0), px(2.0)),
            ("1cqh", px(1.0), px(1.0)),
            ("1vx", None, None),
        ] {
            assert_eq!(
                parse_length_or_pct(input, &horizontal, &limits),
                h,
                "{input} horizontal"
            );
            assert_eq!(
                parse_length_or_pct(input, &vertical, &limits),
                v,
                "{input} vertical"
            );
        }
        assert!(needs_element_context("calc(1vi + 1px)"));
        assert!(needs_element_context("calc(1svmin + 1px)"));
        assert!(needs_element_context("calc(1px + 1em)"));
        assert!(!needs_element_context("calc(1px + 1cm)"));
        assert_eq!(
            crate::cascade::rule_index::compile_value(
                crate::properties::PropertyId::Width,
                "1vi",
                &StyleLimits::default()
            ),
            crate::cascade::rule_index::CompiledValue::RawNoVar
        );
    }

    #[test]
    fn infinite_calc_terms_clamp_when_they_leave_calc() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        for (input, expected) in [
            (
                "calc(infinity * 1px - infinity * 1%)",
                calc(MAX_LENGTH_PX, f32::MIN),
            ),
            ("calc(infinity * 1px)", px(MAX_LENGTH_PX)),
            ("calc(infinity * 1%)", pct(f32::MAX)),
            ("calc(NaN * 1px)", px(0.0)),
            ("calc(NaN * 1%)", pct(0.0)),
            ("calc(10px + 5%)", calc(10.0, 5.0)),
            ("calc(1px * 1px)", None),
        ] {
            assert_eq!(eval_calc(input, &c, &l), expected, "{input}");
        }
    }

    #[test]
    fn number_or_percentage_rejects_lengths() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        for (input, expected) in [
            ("calc(25% * 2)", Some(0.5)),
            ("clamp(50%, 60%, 70%)", Some(0.6)),
            ("calc(0%)", Some(0.0)),
            ("min(0%)", Some(0.0)),
            ("calc(0.5)", Some(0.5)),
            ("calc(1em / 1px)", Some(16.0)),
            ("calc(1em / 1px * 50%)", Some(8.0)),
            ("calc(100% + sign(1em - 1px) * 50%)", Some(1.5)),
            ("min(0px)", None),
            ("calc(0px)", None),
            ("calc(1px - 1px)", None),
            ("calc(1px)", None),
            ("min(0deg)", None),
        ] {
            assert_eq!(
                eval_number_or_percentage(input, &c, &l),
                expected,
                "{input}"
            );
        }
    }

    #[test]
    fn inverse_trig_returns_angles() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        for (input, expected) in [
            ("asin(1)", Some(90.0)),
            ("acos(0)", Some(90.0)),
            ("atan(1)", Some(45.0)),
            ("asin(0.5)", Some(30.0)),
            ("acos(0.5)", Some(60.0)),
            ("atan(0)", Some(0.0)),
            ("asin(1deg)", None),
        ] {
            match (eval_angle(input, &c, &l), expected) {
                (Some(got), Some(want)) => {
                    assert!((got - want).abs() < 1e-6, "{input}: {got} != {want}");
                }
                (None, None) => {}
                other => panic!("{input}: {other:?}"),
            }
        }
        for (input, expected) in [
            ("sin(asin(0.5))", 0.5),
            ("cos(acos(0.5))", 0.5),
            ("tan(atan(1))", 1.0),
            ("sin(0.5)", 0.5_f64.sin()),
            ("sin(0.5rad)", 0.5_f64.sin()),
        ] {
            let got = eval_number(input, &c, &l).expect(input);
            assert!(
                (got - expected).abs() < 1e-6,
                "{input}: {got} != {expected}"
            );
        }
        assert_eq!(eval_number("asin(0.5)", &c, &l), None);
        assert_eq!(eval_number_or_percentage("asin(0.5)", &c, &l), None);
        assert_eq!(eval_calc("calc(1px * atan(1))", &c, &l), None);
    }

    #[test]
    fn atan2_angles_and_unary_sign_spacing() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        for (input, expected) in [
            ("atan2(30deg, 0.261799rad)", Some(63.4349)),
            ("atan2(0, 1)", Some(0.0)),
            ("atan2(1, 1)", Some(45.0)),
            ("atan2(30deg, 1)", None),
            ("atan2(30deg)", None),
            ("calc(+0.26rad)", Some(14.8969)),
            ("calc(+ 0.26rad)", None),
            ("calc(- 0.26rad)", None),
            ("calc(0.26rad)", Some(14.8969)),
            ("calc(-0.26rad)", Some(-14.8969)),
        ] {
            match (eval_angle(input, &c, &l), expected) {
                (Some(got), Some(want)) => {
                    assert!((got - want).abs() < 1e-3, "{input}: {got} != {want}");
                }
                (None, None) => {}
                other => panic!("{input}: {other:?}"),
            }
        }
        for (input, expected) in [
            ("calc(-1px)", px(-1.0)),
            ("calc(1px + -2px)", px(-1.0)),
            ("calc(1px - -2px)", px(3.0)),
            ("calc(+1px)", px(1.0)),
            ("calc(-infinity * 1px)", px(-MAX_LENGTH_PX)),
            ("calc(- 1px)", None),
            ("calc(-(1px))", None),
            ("calc(+(1px))", None),
            ("calc(-sin(0))", None),
        ] {
            assert_eq!(eval_calc(input, &c, &l), expected, "{input}");
        }
    }

    #[test]
    fn calc_percent_fast_path_respects_depth_limit() {
        let ctx = EvalContext::default();
        let limits = StyleLimits {
            max_nesting_depth: 8,
            ..StyleLimits::default()
        };
        let deep = format!("{}50%{}", "calc(".repeat(50), ")".repeat(50));
        assert_eq!(parse_length_or_pct_tree(&deep, &ctx, &limits), None);
        let at_cap = format!("{}50%{}", "calc(".repeat(7), ")".repeat(7));
        assert_eq!(
            parse_length_or_pct_tree(&at_cap, &ctx, &limits),
            Some(CalcLength::Pct(50.0))
        );
    }

    #[test]
    fn caller_depth_counts_toward_calc_nesting_limit() {
        let ctx = EvalContext::default();
        let limits = StyleLimits::default();
        assert!(parse_length_or_pct_at_depth("calc(1px)", &ctx, &limits, 128).is_none());
        assert_eq!(
            parse_length_or_pct_at_depth("calc(1px)", &ctx, &limits, 0),
            px(1.0)
        );
    }

    #[test]
    fn resolve_calc_expr_and_anchor_percentages_stay_finite() {
        use crate::computed::StylePool;
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let mut pool = StylePool::new();
        let intern = |expr: &str, pool: &mut StylePool| match parse_length_or_pct_tree(expr, &c, &l)
        {
            Some(CalcLength::Expr(node)) => pool.intern_calc_expr(node),
            other => panic!("expected Expr for {expr}, got {other:?}"),
        };
        let id = intern("max(1e38%, 1px)", &mut pool);
        assert!(pool.resolve_calc_expr(id, 1000.0).is_finite());
        let id = intern("calc(max(1e38%, 1px) - max(1e38%, 1px))", &mut pool);
        assert!(pool.resolve_calc_expr(id, 1000.0).is_finite());
        let node = anchor_node("anchor(--a 1e300%)", anchor_flags()).expect("anchor parses");
        let CalcNode::Anchor(anchor) = node else {
            panic!("expected Anchor: {node:?}");
        };
        assert!(matches!(&anchor.side, AnchorSide::Percentage(pct) if pct.is_finite()));
    }

    #[test]
    fn min_args_do_not_quadratically_copy_nodes() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let run = |n: usize| -> usize {
            let mut s = String::from("min(");
            for i in 0..n {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(if i % 2 == 0 { "1px" } else { "1%" });
            }
            s.push(')');
            FLATTEN_MOVES.set(0);
            assert!(matches!(
                parse_length_or_pct_tree(&s, &c, &l),
                Some(CalcLength::Expr(_))
            ));
            FLATTEN_MOVES.get()
        };
        let (m1, m2) = (run(500), run(1000));
        assert!(m2 <= m1 * 3, "m1={m1}, m2={m2}");
        assert!(matches!(
            parse_length_or_pct_tree("min(1px, 1%)", &c, &l),
            Some(CalcLength::Expr(_))
        ));
    }

    #[test]
    fn sum_args_do_not_quadratically_copy_nodes() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let run = |n: usize| -> usize {
            let terms = vec!["min(1px,1%)"; n];
            let s = format!("calc({})", terms.join(" + "));
            SUM_MOVES.set(0);
            assert!(
                matches!(
                    parse_length_or_pct_tree(&s, &c, &l),
                    Some(CalcLength::Expr(_))
                ),
                "n={n} rejected"
            );
            SUM_MOVES.get()
        };
        let (m1, m2) = (run(128), run(256));
        assert!(m2 <= m1 * 3, "m1={m1}, m2={m2}");
    }

    #[test]
    fn normal_calc_sum_serializes_in_order() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let Some(CalcLength::Expr(node)) =
            parse_length_or_pct_tree("calc(min(1px, 1%) + 2px + min(3px, 2%))", &c, &l)
        else {
            panic!("expected a calc expression");
        };
        assert_eq!(
            crate::computed::serialize::fmt_calc(&node),
            "calc(2px + min(1px, 1%) + min(3px, 2%))"
        );
    }

    #[test]
    fn calc_hash_counts_boxed_children_and_agrees_with_eq() {
        let leaf = CalcNode::Linear { px: 1.0, pct: 0.0 };
        let nodes = [
            CalcNode::Scale {
                factor: 2.0,
                child: Box::new(leaf.clone()),
            },
            CalcNode::NonNegative(Box::new(leaf.clone())),
            CalcNode::Abs(Box::new(leaf.clone())),
            CalcNode::Anchor(Box::new(AnchorFunction {
                target: None,
                side: AnchorSide::Keyword(AnchorSideKeyword::Top),
                fallback: Some(Box::new(leaf.clone())),
            })),
            CalcNode::AnchorSize(Box::new(AnchorSizeFunction {
                target: None,
                size: None,
                fallback: Some(Box::new(leaf.clone())),
            })),
            CalcNode::CalcSize {
                basis: CalcSizeBasis::Node(Box::new(leaf.clone())),
                expr: Box::new(leaf.clone()),
            },
        ];
        let hash = |value: &CalcNode| {
            let mut hasher = crate::hash::KeyedHasher::default();
            value.hash(&mut hasher);
            (hasher.finish(), hasher.payload())
        };
        for node in &nodes {
            let copy = (*node).clone();
            assert_eq!(node, &copy);
            let (first, payload) = hash(node);
            assert_eq!(hash(&copy), (first, payload));
            assert!(payload >= 32, "boxed child uncounted for {node:?}");
        }
    }

    #[test]
    fn calc_size_basis_counts_against_the_fits_depth_bound() {
        fn wrap(n: usize, leaf: &str) -> String {
            let mut s = leaf.to_owned();
            for _ in 0..n {
                s = format!("10px + 2 * clamp(1px, {s}, 10%)");
            }
            s
        }
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        let basis = wrap(120, "50%");
        let expr = wrap(120, "size");
        let deep = format!("calc-size(calc-size({basis}, {expr}), 10px)");
        assert!(parse_calc_size_keyword(&deep, &c, &l).is_none());
        let nested =
            parse_calc_size_keyword("calc-size(calc-size(50%, size + 10px), size * 2)", &c, &l)
                .expect("nested calc-size");
        assert_eq!(nested.resolve(0.0, 50.0), 100.0);
    }

    #[test]
    fn calc_size_accepts_negative_offset_basis() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(
            eval_calc("calc-size(calc(50% - 10px), size + 20px)", &c, &l),
            calc(10.0, 50.0)
        );
    }

    #[test]
    fn nan_propagates_after_unresolved_minmax_and_sum() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(
            eval_calc("max(10px, 50%, calc(NaN * 1px))", &c, &l),
            px(0.0)
        );
        assert_eq!(
            eval_calc("calc(min(10px, 50%) + calc(NaN * 1px))", &c, &l),
            px(0.0)
        );
        assert_eq!(eval_calc("abs(calc(NaN * 1px) + 50%)", &c, &l), px(0.0));
    }

    #[test]
    fn round_hypot_atan2_and_log_match_values_4() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(eval_calc("round(up, 5px, -10px)", &c, &l), px(10.0));
        assert_eq!(eval_calc("round(down, 5px, -10px)", &c, &l), px(0.0));
        assert_eq!(eval_calc("round(nearest, -15px, 10px)", &c, &l), px(-10.0));
        assert_eq!(eval_calc("hypot(30px, 40px)", &c, &l), px(50.0));
        assert_eq!(eval_angle("atan2(10px, 10px)", &c, &l), Some(45.0));
        assert_eq!(eval_number("log(0, 2)", &c, &l), Some(f64::from(f32::MIN)));
    }

    #[test]
    fn math_zero_not_length_and_pow_requires_numbers() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(parse_length_or_pct("min(0)", &c, &l), None);
        assert_eq!(parse_length_or_pct("abs(0)", &c, &l), None);
        assert_eq!(parse_length_or_pct("sign(0px)", &c, &l), None);
        assert_eq!(eval_calc("pow(2px, 3px)", &c, &l), None);
        assert_eq!(eval_angle("pow(2deg, 3deg)", &c, &l), None);
    }

    #[test]
    fn whitespace_before_percent_rejected() {
        let (c, l) = (EvalContext::default(), StyleLimits::default());
        assert_eq!(parse_length_or_pct("50 %", &c, &l), None);
        assert_eq!(eval_number_or_percentage("50 %", &c, &l), None);
        assert_eq!(parse_length_or_pct("50%", &c, &l), pct(50.0));
    }
}
