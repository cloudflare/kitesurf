// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Gap decoration rule color, style, width, break, visibility and inset longhands.

use super::syntax::{parse_part, rows, try_part, ComponentKind, ExtCtx, Input};
use super::{ExtRow, ExtValue, Sep, Syntax, AUTO, LENGTH_PCT};
use crate::computed::StylePool;

static RULE_STYLE_ITEM: Syntax = Syntax::Keywords(&[
    "none", "hidden", "inset", "groove", "outset", "ridge", "dotted", "dashed", "solid", "double",
]);

static REPEAT_COUNT: Syntax = Syntax::Integer {
    min: 1,
    max: i32::MAX,
};

fn take_comma(input: &mut Input<'_>) -> bool {
    let comma = input.peek().map(|c| c.kind()) == Some(ComponentKind::Delim(','));
    comma && input.next_component().is_some()
}

/// `[ <item> | repeat(<rep>, <item>#) ]#`, at most one auto repeat; one item collapses.
fn gap_list(
    item: &'static Syntax,
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mut values = Vec::new();
    let mut auto_seen = false;
    loop {
        let component = input.peek()?;
        let is_repeat = component.kind() == ComponentKind::Function
            && crate::ascii::eq_ci(component.name(), "repeat");
        let value = if is_repeat {
            input.next_component()?;
            let mut inner = input.enter(component)?;
            let args = gap_repeat(item, &mut inner, pool, ctx, &mut auto_seen)?;
            if inner.peek().is_some() {
                return None;
            }
            ExtValue::Func {
                name: "repeat",
                args: Box::new(args),
            }
        } else {
            parse_part(item, input, pool, ctx)?
        };
        values.push(value);
        if !take_comma(input) {
            break;
        }
        if input.is_empty() {
            break;
        }
    }
    if values.len() == 1 {
        return values.pop();
    }
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: values.into_boxed_slice(),
    })
}

/// `repeat(<rep>, <item>#)` arguments: the count and the repeated list.
fn gap_repeat(
    item: &'static Syntax,
    inner: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    auto_seen: &mut bool,
) -> Option<ExtValue> {
    let rep = match try_part(&AUTO, inner, pool, ctx) {
        Some(_) if *auto_seen => return None,
        Some(_) => {
            *auto_seen = true;
            ExtValue::Keyword("auto")
        }
        None => parse_part(&REPEAT_COUNT, inner, pool, ctx)?,
    };
    if !take_comma(inner) {
        return None;
    }
    let mut values = Vec::new();
    loop {
        values.push(parse_part(item, inner, pool, ctx)?);
        if !take_comma(inner) {
            break;
        }
    }
    let repeated = ExtValue::List {
        sep: Sep::Comma,
        items: values.into_boxed_slice(),
    };
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: vec![rep, repeated].into_boxed_slice(),
    })
}

fn gap_colors(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    gap_list(&super::COLOR, input, pool, ctx)
}

fn gap_styles(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    gap_list(&RULE_STYLE_ITEM, input, pool, ctx)
}

fn gap_widths(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    gap_list(&super::containment::COLUMN_RULE_WIDTH, input, pool, ctx)
}

static RULE_COLOR: Syntax = Syntax::Custom(gap_colors);
static RULE_STYLE: Syntax = Syntax::Custom(gap_styles);
static RULE_WIDTH: Syntax = Syntax::Custom(gap_widths);
static RULE_BREAK: Syntax = Syntax::Keywords(&["none", "normal", "intersection"]);
static RULE_VISIBILITY: Syntax = Syntax::Keywords(&["all", "normal", "around", "between"]);
static RULE_OVERLAP: Syntax = Syntax::Keywords(&["row-over-column", "column-over-row"]);
static RULE_INSET: Syntax = Syntax::OneOf(&[Syntax::Keywords(&["overlap-join"]), LENGTH_PCT]);

pub static ROWS: &[ExtRow] = rows! {
    ColumnRuleBreak => "normal", RULE_BREAK;
    ColumnRuleColor => "currentcolor", RULE_COLOR;
    ColumnRuleInsetCapEnd => "0px", RULE_INSET;
    ColumnRuleInsetCapStart => "0px", RULE_INSET;
    ColumnRuleInsetJunctionEnd => "0px", RULE_INSET;
    ColumnRuleInsetJunctionStart => "0px", RULE_INSET;
    ColumnRuleStyle => "none", RULE_STYLE;
    ColumnRuleVisibilityItems => "normal", RULE_VISIBILITY;
    ColumnRuleWidth => "3px", RULE_WIDTH;
    RowRuleBreak => "normal", RULE_BREAK;
    RowRuleColor => "currentcolor", RULE_COLOR;
    RowRuleInsetCapEnd => "0px", RULE_INSET;
    RowRuleInsetCapStart => "0px", RULE_INSET;
    RowRuleInsetJunctionEnd => "0px", RULE_INSET;
    RowRuleInsetJunctionStart => "0px", RULE_INSET;
    RowRuleStyle => "none", RULE_STYLE;
    RowRuleVisibilityItems => "normal", RULE_VISIBILITY;
    RowRuleWidth => "3px", RULE_WIDTH;
    RuleOverlap => "row-over-column", RULE_OVERLAP;
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::properties::ext::check_cases;

    #[test]
    fn rule_longhands_match_chromium() {
        let cases = [
            ("column-rule-color", "red", Some("rgb(255, 0, 0)")),
            ("column-rule-color", "blue", Some("rgb(0, 0, 255)")),
            ("column-rule-color", "rgb(1, 2, 3)", Some("rgb(1, 2, 3)")),
            ("column-rule-color", "currentColor", Some("currentcolor")),
            (
                "column-rule-color",
                "red, blue",
                Some("rgb(255, 0, 0), rgb(0, 0, 255)"),
            ),
            (
                "column-rule-color",
                "repeat(2, red)",
                Some("repeat(2, rgb(255, 0, 0))"),
            ),
            (
                "column-rule-color",
                "repeat(calc(2), red)",
                Some("repeat(2, rgb(255, 0, 0))"),
            ),
            (
                "column-rule-color",
                "repeat(auto, red)",
                Some("repeat(auto, rgb(255, 0, 0))"),
            ),
            (
                "column-rule-color",
                "repeat(2, red, blue)",
                Some("repeat(2, rgb(255, 0, 0), rgb(0, 0, 255))"),
            ),
            (
                "column-rule-color",
                "red, repeat(2, blue)",
                Some("rgb(255, 0, 0), repeat(2, rgb(0, 0, 255))"),
            ),
            (
                "column-rule-color",
                "repeat(2, red), repeat(auto, blue)",
                Some("repeat(2, rgb(255, 0, 0)), repeat(auto, rgb(0, 0, 255))"),
            ),
            ("column-rule-color", "red blue", None),
            ("column-rule-color", "red, blue green", None),
            ("column-rule-color", "repeat(0, red)", None),
            ("column-rule-color", "repeat(-1, red)", None),
            ("column-rule-color", "repeat(2.5, red)", None),
            ("column-rule-color", "repeat(2, red) repeat(2, blue)", None),
            (
                "column-rule-color",
                "repeat(auto, red), repeat(auto, blue)",
                None,
            ),
            ("column-rule-color", "repeat(2, repeat(2, red))", None),
            ("column-rule-color", "repeat(2,)", None),
            ("column-rule-color", "notacolor", None),
            ("column-rule-color", "10px", None),
            ("column-rule-style", "hidden", Some("hidden")),
            ("column-rule-style", "dashed", Some("dashed")),
            ("column-rule-style", "double", Some("double")),
            ("column-rule-style", "inset", Some("inset")),
            ("column-rule-style", "solid, dashed", Some("solid, dashed")),
            (
                "column-rule-style",
                "repeat(2, solid)",
                Some("repeat(2, solid)"),
            ),
            ("column-rule-style", "solid dotted", None),
            ("column-rule-style", "bold", None),
            ("column-rule-width", "thin", Some("1px")),
            ("column-rule-width", "medium", Some("3px")),
            ("column-rule-width", "thick", Some("5px")),
            ("column-rule-width", "0", Some("0px")),
            ("column-rule-width", "10px", Some("10px")),
            ("column-rule-width", "2em", Some("32px")),
            ("column-rule-width", "calc(10px - 20px)", Some("0px")),
            ("column-rule-width", "0.5px", Some("1px")),
            ("column-rule-width", "10.5px", Some("10px")),
            ("column-rule-width", "thin, 2px", Some("1px, 2px")),
            (
                "column-rule-width",
                "repeat(auto, thin)",
                Some("repeat(auto, 1px)"),
            ),
            (
                "column-rule-width",
                "repeat(2, 1px, 2px)",
                Some("repeat(2, 1px, 2px)"),
            ),
            ("column-rule-width", "1px 2px", None),
            ("column-rule-width", "repeat(2, thin medium)", None),
            ("column-rule-width", "-1px", None),
            ("column-rule-width", "10", None),
            ("column-rule-break", "normal", Some("normal")),
            ("column-rule-break", "none", Some("none")),
            ("column-rule-break", "intersection", Some("intersection")),
            ("column-rule-break", "none intersection", None),
            ("column-rule-visibility-items", "normal", Some("normal")),
            ("column-rule-visibility-items", "all", Some("all")),
            ("column-rule-visibility-items", "around", Some("around")),
            ("column-rule-visibility-items", "between", Some("between")),
            ("column-rule-visibility-items", "around between", None),
            ("column-rule-inset-cap-start", "1px", Some("1px")),
            ("column-rule-inset-cap-start", "10%", Some("10%")),
            ("column-rule-inset-cap-start", "-1px", Some("-1px")),
            (
                "column-rule-inset-cap-start",
                "overlap-join",
                Some("overlap-join"),
            ),
            (
                "column-rule-inset-cap-start",
                "calc(1px + 2%)",
                Some("calc(2% + 1px)"),
            ),
            ("column-rule-inset-cap-start", "1px 2px", None),
            ("column-rule-inset-cap-start", "repeat(2, 1px)", None),
            ("column-rule-inset-cap-start", "auto", None),
            (
                "row-rule-color",
                "red, blue",
                Some("rgb(255, 0, 0), rgb(0, 0, 255)"),
            ),
            (
                "row-rule-color",
                "repeat(2, red)",
                Some("repeat(2, rgb(255, 0, 0))"),
            ),
            ("row-rule-color", "currentcolor", Some("currentcolor")),
            ("row-rule-style", "solid, dashed", Some("solid, dashed")),
            ("row-rule-style", "solid dashed", None),
            ("row-rule-width", "thin", Some("1px")),
            ("row-rule-width", "thin, 2px", Some("1px, 2px")),
            ("row-rule-width", "-1px", None),
            ("row-rule-break", "intersection", Some("intersection")),
            ("row-rule-break", "bogus", None),
            ("row-rule-visibility-items", "between", Some("between")),
            ("row-rule-visibility-items", "none", None),
            (
                "row-rule-inset-junction-end",
                "overlap-join",
                Some("overlap-join"),
            ),
            ("row-rule-inset-junction-end", "5%", Some("5%")),
            ("row-rule-inset-junction-end", "1px 2px", None),
            (
                "column-rule-inset-junction-start",
                "calc(1px + 2%)",
                Some("calc(2% + 1px)"),
            ),
            ("row-rule-break", "normal", Some("normal")),
            ("row-rule-visibility-items", "all", Some("all")),
            ("row-rule-inset-cap-end", "1px 2px", None),
            ("row-rule-width", "repeat(2, 1px)", Some("repeat(2, 1px)")),
            ("rule-overlap", "row-over-column", Some("row-over-column")),
            ("rule-overlap", "column-over-row", Some("column-over-row")),
            ("rule-overlap", "auto", None),
        ];
        check_cases(ROWS, &cases);
    }

    #[test]
    fn column_rule_width_snapping_stays_finite() {
        use crate::properties::ext::{render_text, row};
        use crate::properties::PropertyId;
        let row = row(PropertyId::ColumnRuleWidth).expect("row");
        let text = render_text(row, "1e38px").expect("finite width");
        let value = text
            .strip_suffix("px")
            .and_then(crate::ascii::parse_css_f32)
            .unwrap_or_else(|| panic!("not a px length: {text}"));
        assert!(value.is_finite() && value > 0.0, "{text}");
        assert_eq!(render_text(row, "3px").as_deref(), Some("3px"));
    }
}
