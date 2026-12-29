// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! offset-path: ray(), basic shapes, urls and coord boxes.

use super::syntax::{ExtCtx, Input, Syntax};
use super::value::ExtValue;
use super::{ExtRow, NONE};
use crate::computed::shapes::parse_offset_path_value;
use crate::computed::StylePool;
use crate::properties::PropertyId;

static COORD_BOX: Syntax = Syntax::Keywords(&[
    "border-box",
    "padding-box",
    "content-box",
    "fill-box",
    "stroke-box",
    "view-box",
]);
static OFFSET_PATH: Syntax = Syntax::OneOf(&[NONE, Syntax::Custom(parse_offset_path), COORD_BOX]);

fn parse_offset_path(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let text = input.remaining_text()?;
    let value = parse_offset_path_value(text.trim_ascii(), ctx.eval, ctx.limits, pool)?;
    input.consume_all();
    Some(ExtValue::OffsetPath(Box::new(value)))
}

pub static ROWS: &[ExtRow] = &[ExtRow {
    id: PropertyId::OffsetPath,
    initial: "none",
    syntax: &OFFSET_PATH,
}];
