// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG paint, geometry, marker, text and rendering longhands.

use super::syntax::{
    clamp_unit, rows, take_keyword, ComponentKind, ExtCtx, FlagOutput, FlagSpec, Input, Syntax,
};
use super::value::{ExtValue, Sep};
use super::{
    parse_part, ExtRow, AUTO, COLOR, LENGTH_PCT, LENGTH_PCT_NON_NEGATIVE, NONE,
    NUMBER_NON_NEGATIVE, NUMBER_UNBOUNDED, PERCENT_UNBOUNDED, STR, URL,
};
use crate::computed::shapes::parse_d_path;
use crate::computed::types::{clamp_length_px, LengthPct, MAX_LENGTH_PX};
use crate::computed::StylePool;
use crate::values::calc::CalcNode;

const FILL_RULE: Syntax = Syntax::Keywords(&["nonzero", "evenodd"]);
const COLOR_INTERPOLATION: Syntax = Syntax::Keywords(&["auto", "srgb", "linearrgb"]);
const URL_OR_NONE: Syntax = Syntax::OneOf(&[NONE, URL]);
static D_GRAMMAR: Syntax = Syntax::OneOf(&[NONE, Syntax::Func("path", &STR)]);
static D_PATH: Syntax = Syntax::Custom(parse_d);

/// A `<length-percentage>` or `<number>`; a number math function stays a calc.
fn parse_length_pct_or_number(
    min: f32,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mark = input.save();
    let kind = input.peek()?.kind();
    if kind != ComponentKind::Number {
        let lp = if min == 0.0 {
            &LENGTH_PCT_NON_NEGATIVE
        } else {
            &LENGTH_PCT
        };
        if let Some(value) = parse_part(lp, input, pool, ctx) {
            return Some(value);
        }
        input.restore(mark);
    }
    let numbers = if min == 0.0 {
        &NUMBER_NON_NEGATIVE
    } else {
        &NUMBER_UNBOUNDED
    };
    let ExtValue::Number(px) = parse_part(numbers, input, pool, ctx)? else {
        return None;
    };
    if kind != ComponentKind::Function {
        return Some(ExtValue::Px(clamp_length_px(px)));
    }
    let clamped = clamp_length_px(px);
    if clamped != px || clamped.abs() >= MAX_LENGTH_PX {
        return Some(ExtValue::Px(clamped));
    }
    if clamped == 0.0 {
        return Some(ExtValue::LengthPct(LengthPct::Pct(0.0)));
    }
    let node = CalcNode::Sum(vec![CalcNode::Linear {
        px: clamped,
        pct: 0.0,
    }]);
    Some(ExtValue::LengthPct(LengthPct::Expr(
        pool.intern_calc_expr(node),
    )))
}

fn length_pct_or_number(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_length_pct_or_number(f32::NEG_INFINITY, input, pool, ctx)
}

fn length_pct_non_neg_or_number(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_length_pct_or_number(0.0, input, pool, ctx)
}

pub(crate) static LENGTH_PCT_OR_NUMBER: Syntax = Syntax::Custom(length_pct_or_number);
pub(crate) static LENGTH_PCT_NON_NEG_OR_NUMBER: Syntax =
    Syntax::Custom(length_pct_non_neg_or_number);

/// `none` or `path(<string>)`, with the path data compiled to commands.
fn parse_d(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    match parse_part(&D_GRAMMAR, input, pool, ctx)? {
        ExtValue::Func { args, .. } => {
            let ExtValue::Str(text) = *args else {
                return None;
            };
            let commands = parse_d_path(&text)?;
            Some(ExtValue::DPath(commands.into_boxed_slice()))
        }
        other => Some(other),
    }
}

const OPACITY_INPUT: Syntax = Syntax::OneOf(&[NUMBER_UNBOUNDED, PERCENT_UNBOUNDED]);
const OPACITY: Syntax = Syntax::Map(&OPACITY_INPUT, clamp_unit);
const SVG_OPACITY: Syntax = Syntax::OneOf(&[
    OPACITY,
    Syntax::Keywords(&["context-fill-opacity", "context-stroke-opacity"]),
]);

const PAINT_FALLBACK: Syntax = Syntax::OneOf(&[NONE, COLOR]);
const PAINT: Syntax = Syntax::OneOf(&[
    NONE,
    Syntax::Keywords(&["context-fill", "context-stroke"]),
    Syntax::Seq(Sep::Space, &[URL, Syntax::Opt(&PAINT_FALLBACK)]),
    COLOR,
]);

/// Comma or whitespace separated non-negative length-percentages, or `none`.
fn parse_dasharray(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    input.peek()?;
    if take_keyword(input, "none") {
        return Some(ExtValue::Keyword("none"));
    }
    let mut items = Vec::new();
    while input.peek().is_some() {
        let item = parse_part(&LENGTH_PCT_NON_NEG_OR_NUMBER, input, pool, ctx)?;
        items.push(item);
        if input.peek().map(|component| component.kind()) == Some(ComponentKind::Delim(',')) {
            input.next_component()?;
            input.peek()?;
        }
    }
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: items.into_boxed_slice(),
    })
}

/// ToCss text for each non-default paint order prefix.
static PAINT_ORDER_TEXT: &[(&[u8], &str)] = &[
    (&[1], "fill"),
    (&[2], "stroke"),
    (&[3], "markers"),
    (&[1, 2], "fill stroke"),
    (&[1, 3], "fill markers"),
    (&[2, 1], "stroke fill"),
    (&[2, 3], "stroke markers"),
    (&[3, 1], "markers fill"),
    (&[3, 2], "markers stroke"),
];

fn paint_order_finish(order: &[u8]) -> &'static str {
    let mut full = [0u8; 3];
    for (place, &slot) in full.iter_mut().zip(order) {
        *place = slot + 1;
    }
    let mut len = order.len();
    for slot in 1..=3u8 {
        if !order.contains(&(slot - 1)) {
            full[len] = slot;
            len += 1;
        }
    }
    let last = if full[2] < full[1] { 1 } else { 0 };
    let prefix = &full[..=last];
    PAINT_ORDER_TEXT
        .iter()
        .find(|(key, _)| *key == prefix)
        .map_or("normal", |&(_, text)| text)
}

/// `normal | [ fill || stroke || markers ]`; ToCss drops the default tail order.
static PAINT_ORDER_SPEC: FlagSpec = FlagSpec::new(
    &["fill", "stroke", "markers"],
    FlagOutput::Ordered(paint_order_finish),
)
.singles(&["normal"]);
static PAINT_ORDER: Syntax = Syntax::FlagSet(&PAINT_ORDER_SPEC);

/// `alignment-baseline` keywords.
pub(crate) const ALIGNMENT_BASELINES: &[&str] = &[
    "auto",
    "baseline",
    "after-edge",
    "before-edge",
    "text-after-edge",
    "text-before-edge",
    "alphabetic",
    "ideographic",
    "middle",
    "central",
    "hanging",
    "mathematical",
];

pub static ROWS: &[ExtRow] = rows! {
    AlignmentBaseline => "auto", Syntax::Keywords(ALIGNMENT_BASELINES);
    BaselineSource => "auto", Syntax::Keywords(&["auto", "first", "last"]);
    BufferedRendering => "auto", Syntax::Keywords(&["auto", "dynamic", "static"]);
    ClipRule => "nonzero", FILL_RULE;
    ColorInterpolation => "srgb", COLOR_INTERPOLATION;
    ColorInterpolationFilters => "linearrgb", COLOR_INTERPOLATION;
    ColorRendering => "auto", Syntax::Keywords(&["auto", "optimizespeed", "optimizequality"]);
    Cx => "0px", LENGTH_PCT_OR_NUMBER;
    D => "none", D_PATH;
    Cy => "0px", LENGTH_PCT_OR_NUMBER;
    DominantBaseline => "auto", Syntax::Keywords(&[
        "auto",
        "middle",
        "text-after-edge",
        "text-before-edge",
        "alphabetic",
        "hanging",
        "central",
        "ideographic",
        "mathematical",
        "use-script",
        "no-change",
        "reset-size",
    ]);
    Fill => "rgb(0, 0, 0)", PAINT;
    FillOpacity => "1", SVG_OPACITY;
    FillRule => "nonzero", FILL_RULE;
    FloodColor => "rgb(0, 0, 0)", COLOR;
    FloodOpacity => "1", OPACITY;
    LightingColor => "rgb(255, 255, 255)", COLOR;
    MarkerEnd => "none", URL_OR_NONE;
    MarkerMid => "none", URL_OR_NONE;
    MarkerStart => "none", URL_OR_NONE;
    PaintOrder => "normal", PAINT_ORDER;
    R => "0px", LENGTH_PCT_NON_NEG_OR_NUMBER;
    Rx => "auto", Syntax::OneOf(&[AUTO, LENGTH_PCT_NON_NEG_OR_NUMBER]);
    Ry => "auto", Syntax::OneOf(&[AUTO, LENGTH_PCT_NON_NEG_OR_NUMBER]);
    ShapeRendering => "auto", Syntax::Keywords(&[
        "auto", "optimizespeed", "crispedges", "geometricprecision",
    ]);
    StopColor => "rgb(0, 0, 0)", COLOR;
    StopOpacity => "1", OPACITY;
    Stroke => "none", PAINT;
    StrokeDasharray => "none", Syntax::Custom(parse_dasharray);
    StrokeDashoffset => "0px", LENGTH_PCT_OR_NUMBER;
    StrokeLinecap => "butt", Syntax::Keywords(&["butt", "round", "square"]);
    StrokeLinejoin => "miter", Syntax::Keywords(&["miter", "round", "bevel"]);
    StrokeMiterlimit => "4", Syntax::Number { min: 0.0, max: f32::INFINITY };
    StrokeOpacity => "1", SVG_OPACITY;
    StrokeWidth => "1px", LENGTH_PCT_NON_NEG_OR_NUMBER;
    TextAnchor => "start", Syntax::Keywords(&["start", "middle", "end"]);
    VectorEffect => "none", Syntax::Keywords(&["none", "non-scaling-stroke"]);
    X => "0px", LENGTH_PCT_OR_NUMBER;
    Y => "0px", LENGTH_PCT_OR_NUMBER;
};
#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::check_cases;

    #[test]
    fn computed_values_match_stylo() {
        // Expected texts come from Stylo's ToCss.
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("alignment-baseline", "baseline", Some("baseline")),
            ("alignment-baseline", "text-bottom", None),
            ("alignment-baseline", "middle", Some("middle")),
            ("alignment-baseline", "text-top", None),
            ("alignment-baseline", "auto", Some("auto")),
            (
                "alignment-baseline",
                "text-after-edge",
                Some("text-after-edge"),
            ),
            (
                "alignment-baseline",
                "text-before-edge",
                Some("text-before-edge"),
            ),
            ("alignment-baseline", "text-bottom", None),
            ("alignment-baseline", "after-edge", Some("after-edge")),
            ("alignment-baseline", "before-edge", Some("before-edge")),
            ("alignment-baseline", "alphabetic", Some("alphabetic")),
            ("alignment-baseline", "central", Some("central")),
            ("alignment-baseline", "hanging", Some("hanging")),
            ("alignment-baseline", "middle central", None),
            ("baseline-source", "first", Some("first")),
            ("baseline-source", "last", Some("last")),
            ("baseline-source", "auto", Some("auto")),
            ("baseline-source", "none", None),
            ("baseline-source", "first last", None),
            ("clip-rule", "evenodd", Some("evenodd")),
            ("clip-rule", "nonzero", Some("nonzero")),
            ("clip-rule", "EVENODD", Some("evenodd")),
            ("clip-rule", "fill", None),
            ("clip-rule", "evenodd nonzero", None),
            ("color-interpolation", "auto", Some("auto")),
            ("color-interpolation", "srgb", Some("srgb")),
            ("color-interpolation", "linearrgb", Some("linearrgb")),
            ("color-interpolation", "sRGB", Some("srgb")),
            ("color-interpolation", "srgb auto", None),
            ("color-interpolation-filters", "auto", Some("auto")),
            ("color-interpolation-filters", "sRGB", Some("srgb")),
            (
                "color-interpolation-filters",
                "linearrgb",
                Some("linearrgb"),
            ),
            ("color-interpolation-filters", "rgb", None),
            ("color-interpolation-filters", "auto srgb", None),
            ("cx", "10px", Some("10px")),
            ("cx", "50%", Some("50%")),
            ("cx", "0", Some("0px")),
            ("cx", "-5px", Some("-5px")),
            ("cx", "5", Some("5px")),
            ("cx", "calc(1 + 1)", Some("calc(2px)")),
            ("cx", "calc(1 + 1%)", None),
            ("cx", "auto", None),
            ("cy", "10px", Some("10px")),
            ("cy", "calc(10px + 50%)", Some("calc(50% + 10px)")),
            ("cy", "0", Some("0px")),
            ("cy", "-2%", Some("-2%")),
            ("cy", "2", Some("2px")),
            ("cy", "none", None),
            ("dominant-baseline", "auto", Some("auto")),
            ("dominant-baseline", "middle", Some("middle")),
            ("dominant-baseline", "text-bottom", None),
            ("dominant-baseline", "text-top", None),
            (
                "dominant-baseline",
                "text-after-edge",
                Some("text-after-edge"),
            ),
            (
                "dominant-baseline",
                "text-before-edge",
                Some("text-before-edge"),
            ),
            ("dominant-baseline", "alphabetic", Some("alphabetic")),
            ("dominant-baseline", "hanging", Some("hanging")),
            ("dominant-baseline", "central", Some("central")),
            ("dominant-baseline", "use-script", Some("use-script")),
            ("dominant-baseline", "reset-size", Some("reset-size")),
            ("fill", "none", Some("none")),
            ("fill", "red", Some("rgb(255, 0, 0)")),
            ("fill", "context-fill", Some("context-fill")),
            ("fill", "context-fill red", None),
            ("fill", "url(a.svg) none", Some("url(\"a.svg\") none")),
            (
                "fill",
                "url(a.svg) red",
                Some("url(\"a.svg\") rgb(255, 0, 0)"),
            ),
            ("fill", "red none", None),
            ("fill", "url(a.svg) url(b.svg)", None),
            ("fill-opacity", "1", Some("1")),
            ("fill-opacity", "0.5", Some("0.5")),
            ("fill-opacity", "50%", Some("0.5")),
            (
                "fill-opacity",
                "context-fill-opacity",
                Some("context-fill-opacity"),
            ),
            ("fill-opacity", "-0.5", Some("0")),
            ("fill-opacity", "auto", None),
            ("fill-opacity", "1px", None),
            ("fill-rule", "evenodd", Some("evenodd")),
            ("fill-rule", "nonzero", Some("nonzero")),
            ("fill-rule", "NONZERO", Some("nonzero")),
            ("fill-rule", "auto", None),
            ("fill-rule", "evenodd, nonzero", None),
            ("flood-color", "red", Some("rgb(255, 0, 0)")),
            ("flood-color", "#00FF00", Some("rgb(0, 255, 0)")),
            ("flood-color", "teal", Some("rgb(0, 128, 128)")),
            ("flood-color", "transparent", Some("rgba(0, 0, 0, 0)")),
            ("flood-color", "currentColor-ish", None),
            ("flood-color", "1px", None),
            ("flood-opacity", "1", Some("1")),
            ("flood-opacity", "0.25", Some("0.25")),
            ("flood-opacity", "150%", Some("1")),
            ("flood-opacity", "calc(0.5)", Some("0.5")),
            ("flood-opacity", "-1", Some("0")),
            ("flood-opacity", "context-fill-opacity", None),
            ("lighting-color", "rgb(1, 2, 3)", Some("rgb(1, 2, 3)")),
            ("lighting-color", "#102030", Some("rgb(16, 32, 48)")),
            ("lighting-color", "currentcolor", Some("currentcolor")),
            ("lighting-color", "12px", None),
            ("lighting-color", "red blue", None),
            ("marker-end", "none", Some("none")),
            ("marker-end", "url(m.svg)", Some("url(\"m.svg\")")),
            ("marker-end", "NONE", Some("none")),
            ("marker-end", "url(m.svg) none", None),
            ("marker-end", "10px", None),
            ("marker-mid", "none", Some("none")),
            ("marker-mid", "url(mid.svg)", Some("url(\"mid.svg\")")),
            ("marker-mid", "auto", None),
            ("marker-mid", "none none", None),
            ("marker-mid", "url(mid.svg) url(other.svg)", None),
            ("marker-start", "none", Some("none")),
            ("marker-start", "url(start.svg)", Some("url(\"start.svg\")")),
            ("marker-start", "url(start.svg) none", None),
            ("marker-start", "red", None),
            ("paint-order", "normal", Some("normal")),
            ("paint-order", "fill", Some("fill")),
            ("paint-order", "stroke fill", Some("stroke")),
            ("paint-order", "fill markers stroke", Some("fill markers")),
            ("paint-order", "stroke markers fill", Some("stroke markers")),
            ("paint-order", "markers", Some("markers")),
            ("paint-order", "fill fill", None),
            ("paint-order", "normal fill", None),
            ("paint-order", "10px", None),
            ("r", "10px", Some("10px")),
            ("r", "50%", Some("50%")),
            ("r", "0", Some("0px")),
            ("r", "-5px", None),
            ("r", "-1", None),
            ("r", "5", Some("5px")),
            ("rx", "auto", Some("auto")),
            ("rx", "10px", Some("10px")),
            ("rx", "25%", Some("25%")),
            ("rx", "-5px", None),
            ("rx", "5", Some("5px")),
            ("ry", "auto", Some("auto")),
            ("ry", "10px", Some("10px")),
            ("ry", "calc(10px + 5%)", Some("calc(5% + 10px)")),
            ("ry", "-10px", None),
            ("ry", "none", None),
            ("shape-rendering", "auto", Some("auto")),
            ("shape-rendering", "crispEdges", Some("crispedges")),
            (
                "shape-rendering",
                "geometricPrecision",
                Some("geometricprecision"),
            ),
            ("shape-rendering", "optimizeSpeed", Some("optimizespeed")),
            ("shape-rendering", "smooth", None),
            ("shape-rendering", "auto crispEdges", None),
            ("stop-color", "red", Some("rgb(255, 0, 0)")),
            ("stop-color", "rgb(0, 0, 255)", Some("rgb(0, 0, 255)")),
            ("stop-color", "hsl(120, 100%, 50%)", Some("rgb(0, 255, 0)")),
            ("stop-color", "none", None),
            ("stop-color", "5px", None),
            ("stop-opacity", "1", Some("1")),
            ("stop-opacity", "50%", Some("0.5")),
            ("stop-opacity", "0.75", Some("0.75")),
            ("stop-opacity", "calc(25%)", Some("0.25")),
            ("stop-opacity", "context-fill-opacity", None),
            ("stop-opacity", "auto", None),
            ("stroke", "none", Some("none")),
            ("stroke", "red", Some("rgb(255, 0, 0)")),
            ("stroke", "context-stroke", Some("context-stroke")),
            ("stroke", "url(s.svg)", Some("url(\"s.svg\")")),
            ("stroke", "context-fill", Some("context-fill")),
            ("stroke", "context-fill turquoise", None),
            ("stroke", "context-stroke blue", None),
            ("stroke", "blue none", None),
            ("stroke", "none blue", None),
            ("stroke-dasharray", "none", Some("none")),
            ("stroke-dasharray", "1px", Some("1px")),
            ("stroke-dasharray", "4", Some("4px")),
            ("stroke-dasharray", "1 2", Some("1px, 2px")),
            ("stroke-dasharray", "1px 2px", Some("1px, 2px")),
            ("stroke-dasharray", "1px, 2px, 3px", Some("1px, 2px, 3px")),
            ("stroke-dasharray", "10% 20%", Some("10%, 20%")),
            ("stroke-dasharray", "calc(1 + 1)", Some("calc(2px)")),
            ("stroke-dasharray", "calc(1 + 1%), 2", None),
            ("stroke-dasharray", "-1px", None),
            ("stroke-dasharray", "-1", None),
            ("stroke-dasharray", "1px,", None),
            ("stroke-dasharray", "1px none", None),
            ("stroke-dashoffset", "0", Some("0px")),
            ("stroke-dashoffset", "10px", Some("10px")),
            ("stroke-dashoffset", "20%", Some("20%")),
            ("stroke-dashoffset", "-3px", Some("-3px")),
            ("stroke-dashoffset", "5", Some("5px")),
            ("stroke-dashoffset", "-5", Some("-5px")),
            ("stroke-dashoffset", "auto", None),
            ("stroke-linecap", "butt", Some("butt")),
            ("stroke-linecap", "round", Some("round")),
            ("stroke-linecap", "square", Some("square")),
            ("stroke-linecap", "flat", None),
            ("stroke-linecap", "round butt", None),
            ("stroke-linejoin", "miter", Some("miter")),
            ("stroke-linejoin", "round", Some("round")),
            ("stroke-linejoin", "bevel", Some("bevel")),
            ("stroke-linejoin", "arcs", None),
            ("stroke-linejoin", "miter-clip", None),
            ("stroke-miterlimit", "4", Some("4")),
            ("stroke-miterlimit", "10.5", Some("10.5")),
            ("stroke-miterlimit", "calc(4)", Some("4")),
            ("stroke-miterlimit", "-1", None),
            ("stroke-miterlimit", "50%", None),
            ("stroke-opacity", "1", Some("1")),
            ("stroke-opacity", "0.5", Some("0.5")),
            (
                "stroke-opacity",
                "context-stroke-opacity",
                Some("context-stroke-opacity"),
            ),
            ("stroke-opacity", "-1", Some("0")),
            ("stroke-opacity", "none", None),
            ("stroke-width", "4px", Some("4px")),
            ("stroke-width", "4", Some("4px")),
            ("stroke-width", "1", Some("1px")),
            ("stroke-width", "calc(1 + 1)", Some("calc(2px)")),
            ("stroke-width", "50%", Some("50%")),
            ("stroke-width", "-1px", None),
            ("stroke-width", "-1", None),
            ("text-anchor", "start", Some("start")),
            ("text-anchor", "middle", Some("middle")),
            ("text-anchor", "end", Some("end")),
            ("text-anchor", "auto", None),
            ("text-anchor", "start end", None),
            ("d", "path(\"M 1e1 2\")", Some("path(\"M 10 2\")")),
            ("d", "path(\"M 1e 2\")", None),
            ("vector-effect", "none", Some("none")),
            (
                "vector-effect",
                "non-scaling-stroke",
                Some("non-scaling-stroke"),
            ),
            ("vector-effect", "NONE", Some("none")),
            ("vector-effect", "non-scaling-size", None),
            ("vector-effect", "none none", None),
            ("x", "10px", Some("10px")),
            ("x", "50%", Some("50%")),
            ("x", "0", Some("0px")),
            ("x", "-5px", Some("-5px")),
            ("x", "5", Some("5px")),
            ("x", "auto", None),
            ("y", "10px", Some("10px")),
            ("y", "calc(10px + 5%)", Some("calc(5% + 10px)")),
            ("y", "-2%", Some("-2%")),
            ("y", "2", Some("2px")),
            ("y", "none", None),
            ("buffered-rendering", "auto", Some("auto")),
            ("buffered-rendering", "static", Some("static")),
            ("buffered-rendering", "none", None),
            ("color-rendering", "auto", Some("auto")),
            ("color-rendering", "optimizeSpeed", Some("optimizespeed")),
            (
                "color-rendering",
                "optimizequality",
                Some("optimizequality"),
            ),
            ("color-rendering", "bogus", None),
        ];
        check_cases(ROWS, cases);
    }
}
