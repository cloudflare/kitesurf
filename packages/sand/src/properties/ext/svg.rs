// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG paint, geometry, marker, text and rendering longhands.

use super::syntax::{ComponentKind, ExtCtx, Input, Syntax};
use super::value::{ExtValue, Sep};
use super::{parse_part, ExtRow, LENGTH_PCT};
use crate::computed::shapes::parse_d_path;
use crate::computed::StylePool;
use crate::properties::PropertyId;
use crate::syntax::tokenizer::unescape_css;

const NONNEG_LENGTH_PCT: Syntax = Syntax::LengthPct { min: 0.0 };
const FILL_RULE: Syntax = Syntax::Keywords(&["nonzero", "evenodd"]);
const COLOR_INTERPOLATION: Syntax = Syntax::Keywords(&["auto", "srgb", "linearrgb"]);
const URL_OR_NONE: Syntax = Syntax::OneOf(&[Syntax::Keywords(&["none"]), Syntax::Url]);
const STRING: Syntax = Syntax::Str;
static D_PATH: Syntax = Syntax::Custom(parse_d);

fn parse_d(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let component = input.next_component()?;
    if component.kind() == ComponentKind::Ident
        && crate::ascii::eq_ci(&unescape_css(component.text()), "none")
    {
        return Some(ExtValue::Keyword("none"));
    }
    if component.kind() != ComponentKind::Function
        || !crate::ascii::eq_ci(&unescape_css(component.name()), "path")
    {
        return None;
    }
    let mut inner = input.enter(component)?;
    let ExtValue::Str(text) = parse_part(&STRING, &mut inner, pool, ctx)? else {
        return None;
    };
    if inner.peek().is_some() {
        return None;
    }
    let commands = parse_d_path(&text, ctx.limits.max_tokens.min(4096))?;
    Some(ExtValue::DPath(commands.into_boxed_slice()))
}

/// `Opacity` parses a number or percentage; computed value is clamped to [0, 1].
fn opacity_number(value: ExtValue) -> Option<ExtValue> {
    let number = match value {
        ExtValue::Number(number) => number,
        ExtValue::Percent(percent) => percent / 100.0,
        _ => return None,
    };
    Some(ExtValue::Number(number.clamp(0.0, 1.0)))
}

const OPACITY_INPUT: Syntax = Syntax::OneOf(&[
    Syntax::Number {
        min: f32::NEG_INFINITY,
        max: f32::INFINITY,
    },
    Syntax::Percent {
        min: f32::NEG_INFINITY,
    },
]);
const OPACITY: Syntax = Syntax::Map(&OPACITY_INPUT, opacity_number);
const SVG_OPACITY: Syntax = Syntax::OneOf(&[
    OPACITY,
    Syntax::Keywords(&["context-fill-opacity", "context-stroke-opacity"]),
]);

const PAINT_FALLBACK: Syntax = Syntax::OneOf(&[Syntax::Keywords(&["none"]), Syntax::Color]);
const PAINT: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none"]),
    Syntax::Seq(
        Sep::Space,
        &[
            Syntax::Keywords(&["context-fill", "context-stroke"]),
            Syntax::Opt(&PAINT_FALLBACK),
        ],
    ),
    Syntax::Seq(Sep::Space, &[Syntax::Url, Syntax::Opt(&PAINT_FALLBACK)]),
    Syntax::Color,
]);

/// Comma or whitespace separated non-negative length-percentages, or `none`.
fn parse_dasharray(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let first = input.peek()?;
    if first.kind() == ComponentKind::Ident
        && crate::ascii::eq_ci(&unescape_css(first.text()), "none")
    {
        input.next_component()?;
        return Some(ExtValue::Keyword("none"));
    }
    let mut items = Vec::new();
    while input.peek().is_some() {
        items.push(parse_part(&NONNEG_LENGTH_PCT, input, pool, ctx)?);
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

fn paint_order_name(order: &[u8]) -> &'static str {
    match order {
        [1] => "fill",
        [2] => "stroke",
        [3] => "markers",
        [1, 2] => "fill stroke",
        [1, 3] => "fill markers",
        [2, 1] => "stroke fill",
        [2, 3] => "stroke markers",
        [3, 1] => "markers fill",
        [3, 2] => "markers stroke",
        _ => "normal",
    }
}

/// `normal | [ fill || stroke || markers ]`; ToCss drops the default tail order.
fn parse_paint_order(
    input: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let first = input.peek()?;
    if first.kind() == ComponentKind::Ident
        && crate::ascii::eq_ci(&unescape_css(first.text()), "normal")
    {
        input.next_component()?;
        return Some(ExtValue::Keyword("normal"));
    }
    let mut used = [false; 3];
    let mut order = [0u8; 3];
    let mut count = 0usize;
    while count < 3 {
        let Some(component) = input.peek() else { break };
        if component.kind() != ComponentKind::Ident {
            break;
        }
        let ident = unescape_css(component.text());
        let slot = if crate::ascii::eq_ci(&ident, "fill") {
            1u8
        } else if crate::ascii::eq_ci(&ident, "stroke") {
            2
        } else if crate::ascii::eq_ci(&ident, "markers") {
            3
        } else {
            break;
        };
        if used[usize::from(slot - 1)] {
            return None;
        }
        input.next_component()?;
        used[usize::from(slot - 1)] = true;
        order[count] = slot;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let mut slot = 1u8;
    for place in &mut order[count..] {
        while used[usize::from(slot - 1)] {
            slot += 1;
        }
        used[usize::from(slot - 1)] = true;
        *place = slot;
    }
    let last = if order[2] < order[1] { 1 } else { 0 };
    Some(ExtValue::Keyword(paint_order_name(&order[..=last])))
}

pub static ROWS: &[ExtRow] = &[
    ExtRow {
        id: PropertyId::BaselineSource,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "first", "last"]),
    },
    ExtRow {
        id: PropertyId::ClipRule,
        initial: "nonzero",
        syntax: &FILL_RULE,
    },
    ExtRow {
        id: PropertyId::ColorInterpolation,
        initial: "srgb",
        syntax: &COLOR_INTERPOLATION,
    },
    ExtRow {
        id: PropertyId::ColorInterpolationFilters,
        initial: "linearrgb",
        syntax: &COLOR_INTERPOLATION,
    },
    ExtRow {
        id: PropertyId::Cx,
        initial: "0px",
        syntax: &LENGTH_PCT,
    },
    ExtRow {
        id: PropertyId::D,
        initial: "none",
        syntax: &D_PATH,
    },
    ExtRow {
        id: PropertyId::Cy,
        initial: "0px",
        syntax: &LENGTH_PCT,
    },
    ExtRow {
        id: PropertyId::DominantBaseline,
        initial: "auto",
        syntax: &Syntax::OneOf(&[
            Syntax::Keywords(&["auto", "middle", "text-bottom", "text-top"]),
            Syntax::Alias(&[
                ("text-after-edge", "text-bottom"),
                ("text-before-edge", "text-top"),
            ]),
        ]),
    },
    ExtRow {
        id: PropertyId::Fill,
        initial: "rgb(0, 0, 0)",
        syntax: &PAINT,
    },
    ExtRow {
        id: PropertyId::FillOpacity,
        initial: "1",
        syntax: &SVG_OPACITY,
    },
    ExtRow {
        id: PropertyId::FillRule,
        initial: "nonzero",
        syntax: &FILL_RULE,
    },
    ExtRow {
        id: PropertyId::FloodColor,
        initial: "rgb(0, 0, 0)",
        syntax: &Syntax::Color,
    },
    ExtRow {
        id: PropertyId::FloodOpacity,
        initial: "1",
        syntax: &OPACITY,
    },
    ExtRow {
        id: PropertyId::LightingColor,
        initial: "rgb(255, 255, 255)",
        syntax: &Syntax::Color,
    },
    ExtRow {
        id: PropertyId::MarkerEnd,
        initial: "none",
        syntax: &URL_OR_NONE,
    },
    ExtRow {
        id: PropertyId::MarkerMid,
        initial: "none",
        syntax: &URL_OR_NONE,
    },
    ExtRow {
        id: PropertyId::MarkerStart,
        initial: "none",
        syntax: &URL_OR_NONE,
    },
    ExtRow {
        id: PropertyId::PaintOrder,
        initial: "normal",
        syntax: &Syntax::Custom(parse_paint_order),
    },
    ExtRow {
        id: PropertyId::R,
        initial: "0px",
        syntax: &NONNEG_LENGTH_PCT,
    },
    ExtRow {
        id: PropertyId::Rx,
        initial: "auto",
        syntax: &Syntax::OneOf(&[Syntax::Keywords(&["auto"]), NONNEG_LENGTH_PCT]),
    },
    ExtRow {
        id: PropertyId::Ry,
        initial: "auto",
        syntax: &Syntax::OneOf(&[Syntax::Keywords(&["auto"]), NONNEG_LENGTH_PCT]),
    },
    ExtRow {
        id: PropertyId::ShapeRendering,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "optimizespeed", "crispedges", "geometricprecision"]),
    },
    ExtRow {
        id: PropertyId::StopColor,
        initial: "rgb(0, 0, 0)",
        syntax: &Syntax::Color,
    },
    ExtRow {
        id: PropertyId::StopOpacity,
        initial: "1",
        syntax: &OPACITY,
    },
    ExtRow {
        id: PropertyId::Stroke,
        initial: "none",
        syntax: &PAINT,
    },
    ExtRow {
        id: PropertyId::StrokeDasharray,
        initial: "none",
        syntax: &Syntax::Custom(parse_dasharray),
    },
    ExtRow {
        id: PropertyId::StrokeDashoffset,
        initial: "0px",
        syntax: &LENGTH_PCT,
    },
    ExtRow {
        id: PropertyId::StrokeLinecap,
        initial: "butt",
        syntax: &Syntax::Keywords(&["butt", "round", "square"]),
    },
    ExtRow {
        id: PropertyId::StrokeLinejoin,
        initial: "miter",
        syntax: &Syntax::Keywords(&["miter", "round", "bevel"]),
    },
    ExtRow {
        id: PropertyId::StrokeMiterlimit,
        initial: "4",
        syntax: &Syntax::Number {
            min: 0.0,
            max: f32::INFINITY,
        },
    },
    ExtRow {
        id: PropertyId::StrokeOpacity,
        initial: "1",
        syntax: &SVG_OPACITY,
    },
    ExtRow {
        id: PropertyId::StrokeWidth,
        initial: "1px",
        syntax: &NONNEG_LENGTH_PCT,
    },
    ExtRow {
        id: PropertyId::TextAnchor,
        initial: "start",
        syntax: &Syntax::Keywords(&["start", "middle", "end"]),
    },
    ExtRow {
        id: PropertyId::VectorEffect,
        initial: "none",
        syntax: &Syntax::Keywords(&["none", "non-scaling-stroke"]),
    },
    ExtRow {
        id: PropertyId::X,
        initial: "0px",
        syntax: &LENGTH_PCT,
    },
    ExtRow {
        id: PropertyId::Y,
        initial: "0px",
        syntax: &LENGTH_PCT,
    },
];

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::computed::StylePool;
    use crate::limits::StyleLimits;
    use crate::properties::ext::{parse, ExtCtx};
    use crate::properties::property_meta;
    use crate::values::calc::EvalContext;

    fn text(property: &str, input: &str) -> Option<String> {
        let row = ROWS
            .iter()
            .find(|row| property_meta(row.id).name == property)?;
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: crate::computed::WritingMode::HorizontalTb,
        };
        let mut pool = StylePool::new();
        let value = parse(row.syntax, input, &mut pool, &ctx)?;
        let mut out = String::new();
        value.write(&pool, &mut out);
        Some(out)
    }

    #[test]
    fn computed_values_match_stylo() {
        // Inputs and expected texts from /tmp/audit/fails/<property>.tsv and Stylo's ToCss.
        let cases: &[(&str, &str, Option<&str>)] = &[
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
            ("cx", "5", None),
            ("cx", "auto", None),
            ("cy", "10px", Some("10px")),
            ("cy", "calc(10px + 50%)", Some("calc(50% + 10px)")),
            ("cy", "0", Some("0px")),
            ("cy", "-2%", Some("-2%")),
            ("cy", "2", None),
            ("cy", "none", None),
            ("dominant-baseline", "text-bottom", Some("text-bottom")),
            ("dominant-baseline", "middle", Some("middle")),
            ("dominant-baseline", "text-top", Some("text-top")),
            ("dominant-baseline", "text-after-edge", Some("text-bottom")),
            ("dominant-baseline", "alphabetic", None),
            ("dominant-baseline", "hanging", None),
            ("fill", "none", Some("none")),
            ("fill", "red", Some("rgb(255, 0, 0)")),
            ("fill", "context-fill", Some("context-fill")),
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
            ("r", "5", None),
            ("rx", "auto", Some("auto")),
            ("rx", "10px", Some("10px")),
            ("rx", "25%", Some("25%")),
            ("rx", "-5px", None),
            ("rx", "5", None),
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
            (
                "stroke",
                "context-stroke blue",
                Some("context-stroke rgb(0, 0, 255)"),
            ),
            ("stroke", "blue none", None),
            ("stroke", "none blue", None),
            ("stroke-dasharray", "none", Some("none")),
            ("stroke-dasharray", "1px", Some("1px")),
            ("stroke-dasharray", "1px 2px", Some("1px, 2px")),
            ("stroke-dasharray", "1px, 2px, 3px", Some("1px, 2px, 3px")),
            ("stroke-dasharray", "10% 20%", Some("10%, 20%")),
            ("stroke-dasharray", "-1px", None),
            ("stroke-dasharray", "1px,", None),
            ("stroke-dasharray", "1px none", None),
            ("stroke-dashoffset", "0", Some("0px")),
            ("stroke-dashoffset", "10px", Some("10px")),
            ("stroke-dashoffset", "20%", Some("20%")),
            ("stroke-dashoffset", "-3px", Some("-3px")),
            ("stroke-dashoffset", "5", None),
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
            ("stroke-width", "50%", Some("50%")),
            ("stroke-width", "1", None),
            ("stroke-width", "-1px", None),
            ("text-anchor", "start", Some("start")),
            ("text-anchor", "middle", Some("middle")),
            ("text-anchor", "end", Some("end")),
            ("text-anchor", "auto", None),
            ("text-anchor", "start end", None),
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
            ("x", "5", None),
            ("x", "auto", None),
            ("y", "10px", Some("10px")),
            ("y", "calc(10px + 5%)", Some("calc(5% + 10px)")),
            ("y", "-2%", Some("-2%")),
            ("y", "2", None),
            ("y", "none", None),
        ];
        for &(property, input, expected) in cases {
            assert_eq!(
                text(property, input).as_deref(),
                expected,
                "{property}: {input}"
            );
        }
    }
}
