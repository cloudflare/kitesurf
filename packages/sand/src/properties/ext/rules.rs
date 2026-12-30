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
mod tests;
