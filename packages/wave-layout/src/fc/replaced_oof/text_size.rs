// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Natural sizes of the controls that are as big as their text: date and time inputs, and text
//! fields with `field-sizing: content`.

use style::values::computed::FieldSizing;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::{padding_border_extents, resolve_size};
use crate::context::ConstraintSpace;
use crate::fc::inline::control_text_size;
use crate::fc::LayoutCtx;
use crate::field_text::{Field, CARET_WIDTH};
use crate::geometry::{Direction, PhysicalSize};
use crate::round_grid::LAYOUT_UNIT;
use crate::style_extract::{BoxStyle, TextAlign};

/// A part of a date or time that is edited on its own, as the texts that it can show. It is as wide
/// as the widest of them.
type Part = &'static [&'static str];

const DAY: Part = &["dd", "88"];
const MONTH: Part = &["mm", "88"];
const YEAR: Part = &["yyyy", "8888"];
const NUMBER: Part = &["--", "88"];
const LONG_YEAR: Part = &["----", "8888"];
const MONTH_NAME: Part = &[
    "---------",
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Space around each part and around all of them.
const PART_EDGES: f32 = 2.0;
const EDITOR_EDGES: f32 = 4.0;

/// The content width of a date or time input. Its parts and what separates them are followed by the
/// button that opens the picker.
pub(super) fn date_time_width(text: &mut TextContext, style: &BoxStyle, kind: &str) -> Option<f32> {
    let (parts, separators): (&[Part], &str) = match kind.to_ascii_lowercase().as_str() {
        "date" => (&[MONTH, DAY, YEAR], "//"),
        "time" => (&[NUMBER, NUMBER], ":"),
        "month" => (&[MONTH_NAME, LONG_YEAR], " "),
        "week" => (&[NUMBER, LONG_YEAR], "Week , "),
        "datetime-local" => (&[MONTH, DAY, YEAR, NUMBER, NUMBER], "//, :"),
        _ => return None,
    };
    let mut width_of = |value: &str| control_text_size(text, style, value).width;
    let mut width = width_of(separators) + EDITOR_EDGES;
    for part in parts {
        let widest = part.iter().map(|value| width_of(value)).fold(0.0, f32::max);
        width += widest + PART_EDGES;
    }
    let size = style.font_size;
    Some(if kind.eq_ignore_ascii_case("time") {
        width.ceil() + 1.05 * size + 10.0
    } else {
        (width + 2.0 * width_of("0")).ceil() + size
    })
}

/// Whether `date_time_width` has a width for an input of this type.
pub(super) fn is_date_or_time(kind: &str) -> bool {
    ["date", "time", "month", "week", "datetime-local"]
        .iter()
        .any(|other| kind.eq_ignore_ascii_case(other))
}

/// Whether the style asks for a text field that is as big as its text. File and color inputs have
/// a value too, but show no text field for it.
pub(super) fn is_sized_by_text(doc: &Document, node: NodeId) -> bool {
    let is_field = doc.element(node).is_some_and(|el| {
        let kind = doc.attr(node, &markup5ever::local_name!("type"));
        let is_other = ["file", "color", "hidden"]
            .iter()
            .any(|other| kind.is_some_and(|kind| kind.eq_ignore_ascii_case(other)));
        el.ns().is_html()
            && (&**doc.tag_name(el) == "textarea" || (&**doc.tag_name(el) == "input" && !is_other))
    });
    is_field
        && doc
            .with_computed_style(node, |cv| cv.get_ui().field_sizing == FieldSizing::Content)
            .unwrap_or(false)
}

/// The content size of a text field that is as big as its text. The text wraps at the width that
/// the style or the container gives the field. Other controls have no such size.
pub(super) fn field_size(
    ctx: &mut LayoutCtx<'_>,
    doc: &Document,
    node: NodeId,
    style: &BoxStyle,
    space: &ConstraintSpace,
) -> Option<PhysicalSize> {
    // Far more than a line needs, and small enough to keep its width exact.
    const NO_LIMIT: f32 = 65_536.0;
    let mut from_left = style.clone();
    from_left.direction = Direction::Ltr;
    from_left.text_align = TextAlign::Left;
    from_left.set_rare(|rare| rare.text_align_last = None);
    let field = Field {
        doc,
        node,
        style: &from_left,
        width: NO_LIMIT,
        height: 0.0,
    };
    let text = field.lay_out(ctx.text, None, None)?;
    let whole = text.shown_size();
    // A width below that of the text by a rounding error would wrap it.
    let longest = (whole.width / LAYOUT_UNIT.0).ceil() * LAYOUT_UNIT.0;
    let longest = longest.max(CARET_WIDTH);
    if space.writing_mode.is_vertical() {
        return Some(PhysicalSize {
            width: longest,
            height: whole.height,
        });
    }
    // Where the text wraps depends on the room.
    ctx.reads_room = true;
    let (extra, _) = padding_border_extents(style, space.pct_inline);
    let length = |value| resolve_size(value, space.pct_inline, extra, style.box_sizing);
    let margin = style
        .margin
        .map(|v| v.resolve(space.pct_inline).unwrap_or(0.0));
    let room = (space.available.inline - margin[1] - margin[3] - extra).max(0.0);
    let own = Some(style.width)
        .filter(|_| !space.ignore_preferred_inline)
        .and_then(length);
    let width = space.used_inline.unwrap_or_else(|| {
        let width = own.unwrap_or_else(|| longest.min(room));
        let width = width.min(length(style.max_width()).unwrap_or(f32::INFINITY));
        width.max(length(style.min_width()).unwrap_or(0.0))
    });
    let height = if text.is_multiline() && width < longest {
        let wrapped = Field { width, ..field }.lay_out(ctx.text, None, None)?;
        wrapped.shown_size().height
    } else {
        whole.height
    };
    let width = if own.is_none() {
        longest.min(room)
    } else {
        longest
    };
    Some(PhysicalSize { width, height })
}
