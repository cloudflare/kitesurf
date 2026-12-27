// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! offset-path: ray(), basic shapes, urls and coord boxes.

use super::syntax::{ExtCtx, Input, Syntax};
use super::value::ExtValue;
use super::ExtRow;
use crate::computed::shapes::{geometry_box_keyword, parse_coord_box, parse_offset_path_value};
use crate::computed::StylePool;
use crate::properties::PropertyId;

static OFFSET_PATH: Syntax = Syntax::Custom(parse_offset_path);

fn parse_offset_path(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let text = input.remaining_text()?;
    let trimmed = text.trim_ascii();
    let value = if crate::ascii::eq_ci(trimmed, "none") {
        ExtValue::Keyword("none")
    } else if let Some(box_) = parse_coord_box(trimmed) {
        ExtValue::Keyword(geometry_box_keyword(box_))
    } else {
        let value = parse_offset_path_value(trimmed, ctx.eval, ctx.limits, pool)?;
        ExtValue::OffsetPath(Box::new(value))
    };
    input.consume_all();
    Some(value)
}

pub static ROWS: &[ExtRow] = &[ExtRow {
    id: PropertyId::OffsetPath,
    initial: "none",
    syntax: &OFFSET_PATH,
}];
