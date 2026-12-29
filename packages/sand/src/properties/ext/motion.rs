// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! offset-path: ray(), basic shapes, urls and coord boxes.

use super::syntax::{rows, ExtCtx, Input, Syntax};
use super::value::{ExtValue, Sep};
use super::{ExtRow, ANGLE, AUTO, LENGTH_PCT, NORMAL, NONE};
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

static OFFSET_ANCHOR: Syntax = Syntax::OneOf(&[AUTO, Syntax::Position { depth: false }]);
static OFFSET_POSITION: Syntax = Syntax::OneOf(&[NORMAL, AUTO, Syntax::Position { depth: false }]);
static OFFSET_ROTATE_KEYWORDS: Syntax = Syntax::Keywords(&["auto", "reverse"]);
static OFFSET_ROTATE_INPUT: Syntax = Syntax::AnyOrder(&[OFFSET_ROTATE_KEYWORDS, ANGLE]);
static OFFSET_ROTATE: Syntax = Syntax::Map(&OFFSET_ROTATE_INPUT, offset_rotate);

/// `reverse` adds 180deg and computes to `auto <angle>`; a bare angle stays an angle.
fn offset_rotate(value: ExtValue) -> Option<ExtValue> {
    let items = match value {
        ExtValue::List { items, .. } => items,
        other => vec![other].into_boxed_slice(),
    };
    let (mut auto, mut angle) = (false, 0.0f32);
    for item in items.iter() {
        match item {
            ExtValue::Keyword("auto") => auto = true,
            ExtValue::Keyword("reverse") => {
                auto = true;
                angle += 180.0;
            }
            ExtValue::Angle(degrees) => angle += *degrees,
            _ => return None,
        }
    }
    if !auto {
        return Some(ExtValue::Angle(angle));
    }
    Some(ExtValue::List {
        sep: Sep::Space,
        items: vec![ExtValue::Keyword("auto"), ExtValue::Angle(angle)].into_boxed_slice(),
    })
}

pub static ROWS: &[ExtRow] = rows! {
    OffsetAnchor => "auto", OFFSET_ANCHOR;
    OffsetDistance => "0px", LENGTH_PCT;
    OffsetPath => "none", OFFSET_PATH;
    OffsetPosition => "normal", OFFSET_POSITION;
    OffsetRotate => "auto 0deg", OFFSET_ROTATE;
};
