// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! shape-outside: images, basic shapes and shape boxes.

use super::syntax::{ExtCtx, Input, Syntax};
use super::value::ExtValue;
use super::ExtRow;
use crate::cascade::apply::parse::parse_ext_color;
use crate::computed::bg_filters::{BgImage, parse_background_images};
use crate::computed::shapes::{
    function, geometry_box_keyword, parse_shape_box, parse_shape_outside_shape,
};
use crate::computed::StylePool;
use crate::properties::PropertyId;

static SHAPE_OUTSIDE: Syntax = Syntax::Custom(parse_shape_outside);

fn parse_shape_image(text: &str, ctx: &ExtCtx<'_>) -> Option<BgImage> {
    let mut images = parse_background_images(text, ctx.eval, ctx.dark_mode, ctx.limits)?;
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
    let value = if trimmed.eq_ignore_ascii_case("none") {
        ExtValue::Keyword("none")
    } else if let Some((_, args)) =
        function(trimmed).filter(|(name, _)| name.eq_ignore_ascii_case("image"))
    {
        let color = parse_ext_color(args.trim_ascii(), ctx.dark_mode, ctx.eval, ctx.limits)?;
        ExtValue::Func {
            name: "image",
            args: Box::new(ExtValue::Color(color)),
        }
    } else if let Some(image) = parse_shape_image(trimmed, ctx) {
        ExtValue::Image(Box::new(image))
    } else if let Some(value) = parse_shape_outside_shape(trimmed, ctx.eval, ctx.limits, pool) {
        ExtValue::ShapeOutside(Box::new(value))
    } else {
        let box_ = parse_shape_box(trimmed)?;
        ExtValue::Keyword(geometry_box_keyword(box_))
    };
    input.consume_all();
    Some(value)
}

pub static ROWS: &[ExtRow] = &[ExtRow {
    id: PropertyId::ShapeOutside,
    initial: "none",
    syntax: &SHAPE_OUTSIDE,
}];
