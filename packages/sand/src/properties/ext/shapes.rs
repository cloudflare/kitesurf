// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! shape-outside: images, basic shapes and shape boxes.

use super::syntax::{ExtCtx, Input, Syntax};
use super::value::ExtValue;
use super::{ExtRow, NONE};
use crate::cascade::apply::parse::resolve_color_ref;
use crate::computed::bg_filters::{BgImage, parse_background_images};
use crate::computed::shapes::{function, parse_shape_outside_shape};
use crate::computed::types::ColorRef;
use crate::computed::StylePool;
use crate::properties::PropertyId;

static SHAPE_BOX: Syntax =
    Syntax::Keywords(&["margin-box", "border-box", "padding-box", "content-box"]);
static SHAPE_OUTSIDE: Syntax =
    Syntax::OneOf(&[NONE, Syntax::Custom(parse_shape_outside), SHAPE_BOX]);

fn parse_shape_image(text: &str, ctx: &ExtCtx<'_>, pool: &mut StylePool) -> Option<BgImage> {
    let mut images = parse_background_images(text, ctx.eval, ctx.dark_mode, ctx.limits, pool)?;
    if images.len() != 1 {
        return None;
    }
    let image = images.remove(0);
    (image != BgImage::None).then_some(image)
}

fn parse_shape_outside(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let text = input.remaining_text()?;
    let trimmed = text.trim_ascii();
    let value = if let Some((_, args)) =
        function(trimmed).filter(|(name, _)| crate::ascii::eq_ci(name, "image"))
    {
        let color = resolve_color_ref(
            args.trim_ascii(),
            ctx.dark_mode,
            ColorRef::BLACK,
            ctx.eval,
            ctx.limits,
            pool,
        )?;
        ExtValue::Func {
            name: "image",
            args: Box::new(ExtValue::Color(color)),
        }
    } else if let Some(image) = parse_shape_image(trimmed, ctx, pool) {
        ExtValue::Image(Box::new(image))
    } else {
        let value = parse_shape_outside_shape(trimmed, ctx.eval, ctx.limits, pool)?;
        ExtValue::ShapeOutside(Box::new(value))
    };
    input.consume_all();
    Some(value)
}

pub static ROWS: &[ExtRow] = &[ExtRow {
    id: PropertyId::ShapeOutside,
    initial: "none",
    syntax: &SHAPE_OUTSIDE,
}];
