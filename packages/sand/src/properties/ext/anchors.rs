// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Anchor positioning, corner shape and shape longhands.

use super::syntax::{ComponentKind, ExtCtx, Input, Syntax};
use super::value::{ExtValue, Sep};
use super::ExtRow;
use crate::computed::StylePool;
use crate::properties::PropertyId;
use crate::syntax::tokenizer::unescape_css;

/// Bound for the dashed-ident and fallback lists, matching the engine's list limits.
const MAX_LIST_ITEMS: usize = 256;

static IDENT_ANY: Syntax = Syntax::Ident { not: &[] };
static DASHED: Syntax = Syntax::Map(&IDENT_ANY, only_dashed);

/// Keep a `<dashed-ident>` (Stylo values/mod.rs DashedIdent::from_ident).
fn only_dashed(value: ExtValue) -> Option<ExtValue> {
    match &value {
        ExtValue::Ident(name) if name.starts_with("--") => Some(value),
        _ => None,
    }
}

/// Read one identifier component, unescaped; None when the next token is not one.
fn next_ident(input: &mut Input<'_>) -> Option<Box<str>> {
    let component = input.next_component()?;
    if component.kind() != ComponentKind::Ident {
        return None;
    }
    Some(unescape_css(component.text()).into_owned().into_boxed_str())
}

static ANCHOR_NAME: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none"]),
    Syntax::Repeat {
        item: &DASHED,
        sep: Sep::Comma,
        min: 1,
        max: MAX_LIST_ITEMS,
    },
]);
static ANCHOR_SCOPE: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["all", "none"]),
    Syntax::Repeat {
        item: &DASHED,
        sep: Sep::Comma,
        min: 1,
        max: MAX_LIST_ITEMS,
    },
]);
static POSITION_ANCHOR: Syntax =
    Syntax::OneOf(&[Syntax::Keywords(&["normal", "none", "auto"]), DASHED]);
static POSITION_TRY_ORDER: Syntax = Syntax::Keywords(&[
    "normal",
    "most-width",
    "most-height",
    "most-block-size",
    "most-inline-size",
]);
static POSITION_AREA: Syntax = Syntax::Custom(parse_position_area_value);
static POSITION_TRY_FALLBACKS: Syntax = Syntax::Custom(parse_try_fallbacks);
static POSITION_VISIBILITY: Syntax = Syntax::Custom(parse_position_visibility);
static CORNER_KEYWORD: Syntax =
    Syntax::Keywords(&["round", "scoop", "bevel", "notch", "square", "squircle"]);
static CORNER_ARG: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["infinity", "-infinity"]),
    Syntax::Number {
        min: f32::MIN,
        max: f32::MAX,
    },
]);
static CORNER_SUPERELLIPSE: Syntax = Syntax::Func("superellipse", &CORNER_ARG);
static CORNER_SHAPE: Syntax = Syntax::OneOf(&[
    Syntax::Map(&CORNER_KEYWORD, corner_keyword),
    CORNER_SUPERELLIPSE,
]);
static THRESHOLD_INPUT: Syntax = Syntax::OneOf(&[
    Syntax::Percent { min: f32::MIN },
    Syntax::Number {
        min: f32::MIN,
        max: f32::MAX,
    },
]);
static SHAPE_IMAGE_THRESHOLD: Syntax = Syntax::Map(&THRESHOLD_INPUT, threshold_number);
static SHAPE_MARGIN: Syntax = Syntax::LengthPct { min: 0.0 };

/// `corner-*-shape` keywords, each computed to `superellipse(K)` (computed/corner_shape.rs).
fn corner_keyword(value: ExtValue) -> Option<ExtValue> {
    let k = match value {
        ExtValue::Keyword("round") => ExtValue::Number(1.0),
        ExtValue::Keyword("scoop") => ExtValue::Number(-1.0),
        ExtValue::Keyword("bevel") => ExtValue::Number(0.0),
        ExtValue::Keyword("notch") => ExtValue::Keyword("-infinity"),
        ExtValue::Keyword("square") => ExtValue::Keyword("infinity"),
        ExtValue::Keyword("squircle") => ExtValue::Number(2.0),
        _ => return None,
    };
    Some(ExtValue::Func {
        name: "superellipse",
        args: Box::new(k),
    })
}

/// `shape-image-threshold` computes to a number clamped to [0, 1] (specified/mod.rs Opacity).
fn threshold_number(value: ExtValue) -> Option<ExtValue> {
    let number = match value {
        ExtValue::Number(number) => number,
        ExtValue::Percent(percent) => percent / 100.0,
        _ => return None,
    };
    Some(ExtValue::Number(number.clamp(0.0, 1.0)))
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Axis {
    Horizontal,
    Vertical,
    X,
    Y,
    Block,
    Inline,
    Inferred,
    None,
}

impl Axis {
    fn is_physical(self) -> bool {
        matches!(self, Self::Horizontal | Self::Vertical | Self::X | Self::Y)
    }

    /// Stylo PositionAreaAxis::is_canonically_first.
    fn is_canonically_first(self) -> bool {
        matches!(self, Self::Horizontal | Self::X | Self::Block)
    }

    fn is_block_or_inline(self) -> bool {
        matches!(self, Self::Block | Self::Inline)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Track {
    None,
    Start,
    SpanStart,
    End,
    SpanEnd,
    Center,
    SpanAll,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct AreaKw {
    name: &'static str,
    axis: Axis,
    track: Track,
    self_wm: bool,
}

const fn kw(name: &'static str, axis: Axis, track: Track, self_wm: bool) -> AreaKw {
    AreaKw {
        name,
        axis,
        track,
        self_wm,
    }
}

/// Every `position-area` keyword (values/specified/position.rs PositionAreaKeyword).
static AREA_KEYWORDS: &[AreaKw] = &[
    kw("none", Axis::None, Track::None, false),
    kw("center", Axis::None, Track::Center, false),
    kw("span-all", Axis::None, Track::SpanAll, false),
    kw("start", Axis::Inferred, Track::Start, false),
    kw("end", Axis::Inferred, Track::End, false),
    kw("span-start", Axis::Inferred, Track::SpanStart, false),
    kw("span-end", Axis::Inferred, Track::SpanEnd, false),
    kw("left", Axis::Horizontal, Track::Start, false),
    kw("right", Axis::Horizontal, Track::End, false),
    kw("span-left", Axis::Horizontal, Track::SpanStart, false),
    kw("span-right", Axis::Horizontal, Track::SpanEnd, false),
    kw("top", Axis::Vertical, Track::Start, false),
    kw("bottom", Axis::Vertical, Track::End, false),
    kw("span-top", Axis::Vertical, Track::SpanStart, false),
    kw("span-bottom", Axis::Vertical, Track::SpanEnd, false),
    kw("x-start", Axis::X, Track::Start, false),
    kw("x-end", Axis::X, Track::End, false),
    kw("span-x-start", Axis::X, Track::SpanStart, false),
    kw("span-x-end", Axis::X, Track::SpanEnd, false),
    kw("y-start", Axis::Y, Track::Start, false),
    kw("y-end", Axis::Y, Track::End, false),
    kw("span-y-start", Axis::Y, Track::SpanStart, false),
    kw("span-y-end", Axis::Y, Track::SpanEnd, false),
    kw("block-start", Axis::Block, Track::Start, false),
    kw("block-end", Axis::Block, Track::End, false),
    kw("span-block-start", Axis::Block, Track::SpanStart, false),
    kw("span-block-end", Axis::Block, Track::SpanEnd, false),
    kw("inline-start", Axis::Inline, Track::Start, false),
    kw("inline-end", Axis::Inline, Track::End, false),
    kw("span-inline-start", Axis::Inline, Track::SpanStart, false),
    kw("span-inline-end", Axis::Inline, Track::SpanEnd, false),
    kw("self-start", Axis::Inferred, Track::Start, true),
    kw("self-end", Axis::Inferred, Track::End, true),
    kw("span-self-start", Axis::Inferred, Track::SpanStart, true),
    kw("span-self-end", Axis::Inferred, Track::SpanEnd, true),
    kw("self-x-start", Axis::X, Track::Start, true),
    kw("self-x-end", Axis::X, Track::End, true),
    kw("span-self-x-start", Axis::X, Track::SpanStart, true),
    kw("span-self-x-end", Axis::X, Track::SpanEnd, true),
    kw("self-y-start", Axis::Y, Track::Start, true),
    kw("self-y-end", Axis::Y, Track::End, true),
    kw("span-self-y-start", Axis::Y, Track::SpanStart, true),
    kw("span-self-y-end", Axis::Y, Track::SpanEnd, true),
    kw("self-block-start", Axis::Block, Track::Start, true),
    kw("self-block-end", Axis::Block, Track::End, true),
    kw("span-self-block-start", Axis::Block, Track::SpanStart, true),
    kw("span-self-block-end", Axis::Block, Track::SpanEnd, true),
    kw("self-inline-start", Axis::Inline, Track::Start, true),
    kw("self-inline-end", Axis::Inline, Track::End, true),
    kw(
        "span-self-inline-start",
        Axis::Inline,
        Track::SpanStart,
        true,
    ),
    kw("span-self-inline-end", Axis::Inline, Track::SpanEnd, true),
];

static AREA_NONE: AreaKw = kw("none", Axis::None, Track::None, false);
static AREA_SPAN_ALL: AreaKw = kw("span-all", Axis::None, Track::SpanAll, false);

/// Find a `position-area` keyword by name, ignoring case.
fn lookup_area_keyword(name: &str) -> Option<AreaKw> {
    AREA_KEYWORDS
        .iter()
        .copied()
        .find(|entry| entry.name.eq_ignore_ascii_case(name))
}

/// The same keyword on another axis (Stylo PositionAreaKeyword::with_axis).
fn with_axis(keyword: AreaKw, axis: Axis) -> Option<AreaKw> {
    AREA_KEYWORDS.iter().copied().find(|entry| {
        entry.axis == axis && entry.track == keyword.track && entry.self_wm == keyword.self_wm
    })
}

fn next_area_keyword(input: &mut Input<'_>) -> Option<AreaKw> {
    let ident = next_ident(input)?;
    lookup_area_keyword(&ident)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AreaType {
    Physical,
    Logical,
    SelfLogical,
    Inferred,
    SelfInferred,
    Common,
    Invalid,
}

/// Stylo PositionAreaKeyword::group_type, Invalid for the `none` keyword.
fn single_type(keyword: AreaKw) -> AreaType {
    match keyword.axis {
        Axis::None if keyword == AREA_NONE => AreaType::Invalid,
        Axis::None => AreaType::Common,
        Axis::Inferred if keyword.self_wm => AreaType::SelfInferred,
        Axis::Inferred => AreaType::Inferred,
        axis if axis.is_physical() => AreaType::Physical,
        _ if keyword.self_wm => AreaType::SelfLogical,
        _ => AreaType::Logical,
    }
}

/// Stylo PositionArea::get_type; None when the pair is not a valid <position-area>.
fn pair_type(first: AreaKw, second: AreaKw) -> Option<AreaType> {
    let first_type = single_type(first);
    if first_type == AreaType::Invalid {
        return None;
    }
    let second_type = single_type(second);
    if matches!(second_type, AreaType::Common | AreaType::Invalid) {
        return Some(first_type);
    }
    if first_type == AreaType::Common {
        return Some(second_type);
    }
    if first_type != second_type {
        return None;
    }
    let ordered = first.axis != Axis::Inferred
        && first.axis.is_canonically_first() == second.axis.is_canonically_first();
    if ordered {
        return None;
    }
    Some(first_type)
}

/// Stylo PositionArea::canonicalize_order.
fn canonicalize_order(first: AreaKw, second: AreaKw) -> (AreaKw, AreaKw) {
    if first.axis.is_canonically_first() || second == AREA_NONE {
        return (first, second);
    }
    if first.axis == second.axis {
        return (first, second);
    }
    let swap = second.axis.is_canonically_first()
        || (second.axis == Axis::None && first.axis != Axis::Inferred);
    if swap {
        (second, first)
    } else {
        (first, second)
    }
}

/// Stylo block_or_inline_to_inferred.
fn to_inferred(keyword: AreaKw) -> Option<AreaKw> {
    if keyword.axis.is_block_or_inline() {
        with_axis(keyword, Axis::Inferred)
    } else {
        Some(keyword)
    }
}

/// Stylo inferred_to_block / inferred_to_inline.
fn inferred_to(keyword: AreaKw, axis: Axis) -> Option<AreaKw> {
    if keyword.axis == Axis::Inferred {
        with_axis(keyword, axis)
    } else {
        Some(keyword)
    }
}

/// The text of a computed `position-area` (Stylo PositionArea ToCss).
fn area_value(first: AreaKw, second: AreaKw) -> ExtValue {
    if second == AREA_NONE {
        return ExtValue::Keyword(first.name);
    }
    let items = vec![
        ExtValue::Keyword(first.name),
        ExtValue::Keyword(second.name),
    ];
    ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    }
}

/// Parse a <position-area>: Stylo PositionArea::parse_internal then ToComputedValue.
fn parse_position_area(input: &mut Input<'_>, allow_none: bool) -> Option<ExtValue> {
    let mut first = next_area_keyword(input)?;
    if first == AREA_NONE {
        return if allow_none {
            Some(ExtValue::Keyword("none"))
        } else {
            None
        };
    }
    let mark = input.save();
    let mut second = match next_area_keyword(input) {
        Some(keyword) if keyword == AREA_NONE => return None,
        Some(keyword) => keyword,
        None => {
            input.restore(mark);
            AREA_NONE
        }
    };
    if second != AREA_NONE {
        let pair = pair_type(first, second)?;
        let spans = matches!(
            pair,
            AreaType::Physical | AreaType::Logical | AreaType::SelfLogical
        );
        if spans && second == AREA_SPAN_ALL {
            second = AREA_NONE;
        } else if spans && first == AREA_SPAN_ALL {
            first = second;
            second = AREA_NONE;
        }
        if first == second {
            second = AREA_NONE;
        }
        let (ordered_first, ordered_second) = canonicalize_order(first, second);
        first = ordered_first;
        second = ordered_second;
    }
    let pair = pair_type(first, second)?;
    if matches!(pair, AreaType::Logical | AreaType::SelfLogical) {
        if second != AREA_NONE {
            first = to_inferred(first)?;
            second = to_inferred(second)?;
        }
    } else if matches!(pair, AreaType::Inferred | AreaType::SelfInferred) {
        if second == AREA_SPAN_ALL {
            first = inferred_to(first, Axis::Block)?;
            second = AREA_NONE;
        } else if first == AREA_SPAN_ALL {
            first = inferred_to(second, Axis::Inline)?;
            second = AREA_NONE;
        }
    }
    if first == second {
        second = AREA_NONE;
    }
    Some(area_value(first, second))
}

fn parse_position_area_value(
    input: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    parse_position_area(input, true)
}

/// `<try-tactic>` keywords (values/specified/position.rs PositionTryFallbacksTryTacticKeyword).
static TRY_TACTICS: &[&str] = &[
    "flip-block",
    "flip-inline",
    "flip-start",
    "flip-x",
    "flip-y",
];

/// Up to five distinct tactic keywords; None on a duplicate or on no keyword at all.
fn parse_try_tactic(input: &mut Input<'_>) -> Option<Vec<ExtValue>> {
    let mut found: Vec<&'static str> = Vec::new();
    for _ in 0..5 {
        let mark = input.save();
        let ident = next_ident(input);
        let name = ident.as_deref().and_then(|ident| {
            TRY_TACTICS
                .iter()
                .copied()
                .find(|t| t.eq_ignore_ascii_case(ident))
        });
        let Some(name) = name else {
            input.restore(mark);
            break;
        };
        if found.contains(&name) {
            return None;
        }
        found.push(name);
    }
    if found.is_empty() {
        return None;
    }
    Some(found.into_iter().map(ExtValue::Keyword).collect())
}

/// `<dashed-ident> || <try-tactic>`, written ident first (DashedIdentAndOrTryTactic ToCss).
fn parse_ident_and_tactics(input: &mut Input<'_>) -> Option<ExtValue> {
    let mut ident: Option<ExtValue> = None;
    let mut tactics: Vec<ExtValue> = Vec::new();
    let mut has_tactic = false;
    loop {
        if ident.is_none() {
            if let Some(value) = take_dashed(input) {
                ident = Some(value);
                continue;
            }
        }
        let mark = input.save();
        let parsed = if has_tactic {
            None
        } else {
            parse_try_tactic(input)
        };
        match parsed {
            Some(values) => {
                has_tactic = true;
                tactics = values;
                continue;
            }
            None => input.restore(mark),
        }
        break;
    }
    let mut parts: Vec<ExtValue> = Vec::new();
    if let Some(ident) = ident {
        parts.push(ident);
    }
    parts.extend(tactics);
    match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(ExtValue::List {
            sep: Sep::Space,
            items: parts.into_boxed_slice(),
        }),
    }
}

/// Read a dashed identifier and restore the cursor when the next token is not one.
fn take_dashed(input: &mut Input<'_>) -> Option<ExtValue> {
    let mark = input.save();
    match next_ident(input) {
        Some(ident) if ident.starts_with("--") => Some(ExtValue::Ident(ident)),
        _ => {
            input.restore(mark);
            None
        }
    }
}

/// One `position-try-fallbacks` item: ident and tactic, else a <position-area>.
fn parse_try_item(input: &mut Input<'_>) -> Option<ExtValue> {
    let mark = input.save();
    if let Some(item) = parse_ident_and_tactics(input) {
        return Some(item);
    }
    input.restore(mark);
    parse_position_area(input, false)
}

/// `position-try-fallbacks`: `none` or a comma list of items (PositionTryFallbacksList).
fn parse_try_fallbacks(
    input: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mark = input.save();
    let is_none = next_ident(input).is_some_and(|ident| ident.eq_ignore_ascii_case("none"));
    if is_none {
        return Some(ExtValue::Keyword("none"));
    }
    input.restore(mark);
    let mut items = Vec::new();
    loop {
        if items.len() >= MAX_LIST_ITEMS {
            return None;
        }
        items.push(parse_try_item(input)?);
        let comma = input.save();
        let is_comma = input.peek().map(|c| c.kind()) == Some(ComponentKind::Delim(','));
        if !is_comma {
            input.restore(comma);
            break;
        }
        input.next_component()?;
        input.peek()?;
    }
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: items.into_boxed_slice(),
    })
}

/// `position-visibility` flags in Stylo's declared order (values/specified/position.rs).
static VISIBILITY_FLAGS: &[&str] = &["anchors-valid", "anchors-visible", "no-overflow"];

/// `always`, or flags in declared order (values/specified/position.rs PositionVisibility).
fn parse_position_visibility(
    input: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mut found = [false; 3];
    let mut count = 0usize;
    loop {
        let mark = input.save();
        let Some(ident) = next_ident(input) else {
            input.restore(mark);
            break;
        };
        if count == 0 && ident.eq_ignore_ascii_case("always") {
            return Some(ExtValue::Keyword("always"));
        }
        let index = VISIBILITY_FLAGS
            .iter()
            .position(|flag| flag.eq_ignore_ascii_case(&ident));
        let Some(index) = index else {
            input.restore(mark);
            break;
        };
        if found[index] {
            return None;
        }
        found[index] = true;
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let mut names = VISIBILITY_FLAGS
        .iter()
        .zip(found)
        .filter_map(|(name, on)| on.then_some(*name));
    let first = names.next()?;
    let rest: Vec<ExtValue> = names.map(ExtValue::Keyword).collect();
    if rest.is_empty() {
        return Some(ExtValue::Keyword(first));
    }
    let mut items = vec![ExtValue::Keyword(first)];
    items.extend(rest);
    Some(ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    })
}

/// This family's rows. The logical border-radius and corner-shape rows are left out.
pub static ROWS: &[ExtRow] = &[
    ExtRow {
        id: PropertyId::AnchorName,
        initial: "none",
        syntax: &ANCHOR_NAME,
    },
    ExtRow {
        id: PropertyId::AnchorScope,
        initial: "none",
        syntax: &ANCHOR_SCOPE,
    },
    ExtRow {
        id: PropertyId::PositionAnchor,
        initial: "normal",
        syntax: &POSITION_ANCHOR,
    },
    ExtRow {
        id: PropertyId::PositionArea,
        initial: "none",
        syntax: &POSITION_AREA,
    },
    ExtRow {
        id: PropertyId::PositionTryFallbacks,
        initial: "none",
        syntax: &POSITION_TRY_FALLBACKS,
    },
    ExtRow {
        id: PropertyId::PositionTryOrder,
        initial: "normal",
        syntax: &POSITION_TRY_ORDER,
    },
    ExtRow {
        id: PropertyId::PositionVisibility,
        initial: "anchors-visible",
        syntax: &POSITION_VISIBILITY,
    },
    ExtRow {
        id: PropertyId::CornerTopLeftShape,
        initial: "superellipse(1)",
        syntax: &CORNER_SHAPE,
    },
    ExtRow {
        id: PropertyId::CornerTopRightShape,
        initial: "superellipse(1)",
        syntax: &CORNER_SHAPE,
    },
    ExtRow {
        id: PropertyId::CornerBottomLeftShape,
        initial: "superellipse(1)",
        syntax: &CORNER_SHAPE,
    },
    ExtRow {
        id: PropertyId::CornerBottomRightShape,
        initial: "superellipse(1)",
        syntax: &CORNER_SHAPE,
    },
    ExtRow {
        id: PropertyId::CornerStartStartShape,
        initial: "superellipse(1)",
        syntax: &CORNER_SHAPE,
    },
    ExtRow {
        id: PropertyId::CornerStartEndShape,
        initial: "superellipse(1)",
        syntax: &CORNER_SHAPE,
    },
    ExtRow {
        id: PropertyId::CornerEndStartShape,
        initial: "superellipse(1)",
        syntax: &CORNER_SHAPE,
    },
    ExtRow {
        id: PropertyId::CornerEndEndShape,
        initial: "superellipse(1)",
        syntax: &CORNER_SHAPE,
    },
    ExtRow {
        id: PropertyId::ShapeImageThreshold,
        initial: "0",
        syntax: &SHAPE_IMAGE_THRESHOLD,
    },
    ExtRow {
        id: PropertyId::ShapeMargin,
        initial: "0px",
        syntax: &SHAPE_MARGIN,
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
        // Inputs and expected texts from /tmp/audit/fails/<property>.tsv (Stylo computed value).
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("anchor-name", "--foo", Some("--foo")),
            ("anchor-name", "--foo, --bar", Some("--foo, --bar")),
            ("anchor-name", "none", Some("none")),
            ("anchor-name", "foo-bar", None),
            ("anchor-name", "--foo --bar", None),
            ("anchor-name", "100px", None),
            ("anchor-scope", "all", Some("all")),
            ("anchor-scope", "--a, --b, --c", Some("--a, --b, --c")),
            ("anchor-scope", "--bar, --foo", Some("--bar, --foo")),
            ("anchor-scope", "--a none", None),
            ("anchor-scope", "a, b, c", None),
            ("anchor-scope", "none all", None),
            ("position-anchor", "none", Some("none")),
            ("position-anchor", "auto", Some("auto")),
            ("position-anchor", "--foo", Some("--foo")),
            ("position-anchor", "foo-bar", None),
            ("position-anchor", "--foo, --bar", None),
            ("position-anchor", "100%", None),
            ("position-area", "top left", Some("left top")),
            ("position-area", "start start", Some("start")),
            ("position-area", "block-start inline-end", Some("start end")),
            ("position-area", "start span-all", Some("block-start")),
            (
                "position-area",
                "center self-y-start",
                Some("center self-y-start"),
            ),
            ("position-area", "span-all", Some("span-all")),
            ("position-area", "none", Some("none")),
            ("position-area", "left none", None),
            ("position-area", "left right", None),
            ("position-area", "left foo", None),
            ("position-try-fallbacks", "flip-block", Some("flip-block")),
            (
                "position-try-fallbacks",
                "flip-start --flop",
                Some("--flop flip-start"),
            ),
            (
                "position-try-fallbacks",
                "--foo, left, --bar",
                Some("--foo, left, --bar"),
            ),
            ("position-try-fallbacks", "top left", Some("left top")),
            ("position-try-fallbacks", "none", Some("none")),
            ("position-try-fallbacks", "none, flip-start", None),
            ("position-try-fallbacks", "flip-block flip-block", None),
            ("position-try-fallbacks", "--foo --bar", None),
            ("position-try-order", "most-width", Some("most-width")),
            (
                "position-try-order",
                "most-block-size",
                Some("most-block-size"),
            ),
            ("position-try-order", "normal", Some("normal")),
            ("position-try-order", "normal most-inline-size", None),
            (
                "position-try-order",
                "most-block-size, most-inline-size",
                None,
            ),
            ("position-visibility", "always", Some("always")),
            ("position-visibility", "no-overflow", Some("no-overflow")),
            (
                "position-visibility",
                "anchors-visible",
                Some("anchors-visible"),
            ),
            (
                "position-visibility",
                "no-overflow anchors-valid",
                Some("anchors-valid no-overflow"),
            ),
            ("position-visibility", "foobar", None),
            ("position-visibility", "always anchors-valid", None),
            ("position-visibility", "anchors-valid anchors-valid", None),
            ("corner-top-left-shape", "scoop", Some("superellipse(-1)")),
            (
                "corner-top-left-shape",
                "superellipse(5)",
                Some("superellipse(5)"),
            ),
            (
                "corner-top-left-shape",
                "square",
                Some("superellipse(infinity)"),
            ),
            (
                "corner-top-left-shape",
                "superellipse(calc(0.5 * 4))",
                Some("superellipse(2)"),
            ),
            ("corner-top-left-shape", "superellipse(foo)", None),
            ("corner-top-left-shape", "bogus", None),
            (
                "corner-top-right-shape",
                "notch",
                Some("superellipse(-infinity)"),
            ),
            (
                "corner-top-right-shape",
                "superellipse(0.2)",
                Some("superellipse(0.2)"),
            ),
            ("corner-top-right-shape", "round", Some("superellipse(1)")),
            ("corner-top-right-shape", "superellipse()", None),
            ("corner-top-right-shape", "superellipse(1px)", None),
            ("corner-bottom-left-shape", "bevel", Some("superellipse(0)")),
            (
                "corner-bottom-left-shape",
                "squircle",
                Some("superellipse(2)"),
            ),
            (
                "corner-bottom-left-shape",
                "superellipse(-4)",
                Some("superellipse(-4)"),
            ),
            ("corner-bottom-left-shape", "scoop 1", None),
            ("corner-bottom-left-shape", "superellipse(infinity) x", None),
            (
                "corner-bottom-right-shape",
                "superellipse(infinity)",
                Some("superellipse(infinity)"),
            ),
            (
                "corner-bottom-right-shape",
                "superellipse(-infinity)",
                Some("superellipse(-infinity)"),
            ),
            (
                "corner-bottom-right-shape",
                "superellipse(7)",
                Some("superellipse(7)"),
            ),
            (
                "corner-bottom-right-shape",
                "superellipse(2) superellipse(3)",
                None,
            ),
            ("corner-bottom-right-shape", "squircle()", None),
            ("shape-image-threshold", "0.5", Some("0.5")),
            ("shape-image-threshold", "12.5", Some("1")),
            ("shape-image-threshold", "50%", Some("0.5")),
            ("shape-image-threshold", "300%", Some("1")),
            ("shape-image-threshold", "-7", Some("0")),
            ("shape-image-threshold", "-100%", Some("0")),
            ("shape-image-threshold", "auto", None),
            ("shape-image-threshold", "10px", None),
            ("shape-margin", "10px", Some("10px")),
            ("shape-margin", "20em", Some("320px")),
            ("shape-margin", "37.5%", Some("37.5%")),
            ("shape-margin", "0", Some("0px")),
            ("shape-margin", "calc(10px - 20px)", Some("0px")),
            ("shape-margin", "none", None),
            ("shape-margin", "10", None),
            ("shape-margin", "-10px", None),
        ];
        for (property, input, expected) in cases {
            assert_eq!(
                text(property, input).as_deref(),
                *expected,
                "{property}: {input}"
            );
        }
    }
}
