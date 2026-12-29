// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Background, mask, border-image and object-position longhands.
//! Grammars and computed text follow Stylo's servo build: longhands.toml plus
//! values/specified, values/computed and values/generics.

use super::syntax::{comma_repeat, pair_dedup, rows, FlagOutput, FlagSpec, Syntax};
use super::{
    space_list, ExtRow, ExtValue, Sep, AUTO, IMAGE, LENGTH_NON_NEGATIVE, LENGTH_PCT_NON_NEGATIVE,
    NUMBER_NON_NEGATIVE, PERCENT_NON_NEGATIVE,
};

static POSITION_X: Syntax = Syntax::PositionAxis { horizontal: true };
static POSITION_Y: Syntax = Syntax::PositionAxis { horizontal: false };
static OBJECT_POSITION: Syntax = Syntax::Position { depth: false };

static SIZE_SIDE: Syntax = Syntax::OneOf(&[AUTO, LENGTH_PCT_NON_NEGATIVE]);
static COVER_CONTAIN: Syntax = Syntax::Keywords(&["cover", "contain"]);
static SIZE_ITEM: Syntax = Syntax::Map(
    &Syntax::OneOf(&[
        Syntax::Seq(Sep::Space, &[SIZE_SIDE, Syntax::Opt(&SIZE_SIDE)]),
        COVER_CONTAIN,
    ]),
    size_value,
);
static SIZE_LIST: Syntax = comma_repeat(&SIZE_ITEM, usize::MAX);
static SIZE: Syntax = Syntax::Map(&SIZE_LIST, collapse_single);
static WEBKIT_SIZE_ITEM: Syntax = Syntax::OneOf(&[
    Syntax::Seq(Sep::Space, &[SIZE_SIDE, Syntax::Opt(&SIZE_SIDE)]),
    COVER_CONTAIN,
]);
static WEBKIT_SIZE_LIST: Syntax = comma_repeat(&WEBKIT_SIZE_ITEM, usize::MAX);
pub(crate) static WEBKIT_BACKGROUND_SIZE: Syntax =
    Syntax::Map(&WEBKIT_SIZE_LIST, webkit_size_value);

static REPEAT_KEYWORD: Syntax = Syntax::Keywords(&["repeat", "space", "round", "no-repeat"]);
static REPEAT_FIRST: Syntax = Syntax::Keywords(&[
    "repeat",
    "space",
    "round",
    "no-repeat",
    "repeat-x",
    "repeat-y",
]);
static REPEAT_ITEM: Syntax = Syntax::Map(
    &Syntax::Seq(Sep::Space, &[REPEAT_FIRST, Syntax::Opt(&REPEAT_KEYWORD)]),
    repeat_value,
);
static REPEAT_LIST: Syntax = comma_repeat(&REPEAT_ITEM, usize::MAX);
static REPEAT: Syntax = Syntax::Map(&REPEAT_LIST, collapse_single);

static BOX_KEYWORD: Syntax = Syntax::Keywords(&["border-box", "padding-box", "content-box"]);
static BOX_LIST: Syntax = comma_repeat(&BOX_KEYWORD, usize::MAX);

static MASK_CLIP_KEYWORD: Syntax = Syntax::Keywords(&[
    "border-box",
    "padding-box",
    "content-box",
    "fill-box",
    "stroke-box",
    "view-box",
    "no-clip",
    "text",
]);
static MASK_CLIP: Syntax = comma_repeat(&MASK_CLIP_KEYWORD, usize::MAX);
static MASK_ORIGIN_KEYWORD: Syntax = Syntax::Keywords(&[
    "border-box",
    "padding-box",
    "content-box",
    "fill-box",
    "stroke-box",
    "view-box",
]);
static MASK_ORIGIN: Syntax = comma_repeat(&MASK_ORIGIN_KEYWORD, usize::MAX);

static CLIP_VISUAL: Syntax = Syntax::Keywords(&["border-box", "padding-box", "content-box"]);
static CLIP_TEXT_AREA: Syntax = Syntax::AnyOrder(&[
    Syntax::Keywords(&["border-area"]),
    Syntax::Keywords(&["text"]),
]);
static CLIP_KEYWORD: Syntax = Syntax::OneOf(&[CLIP_VISUAL, CLIP_TEXT_AREA]);
static BACKGROUND_CLIP: Syntax = comma_repeat(&CLIP_KEYWORD, usize::MAX);
static WEBKIT_CLIP_KEYWORD: Syntax = Syntax::OneOf(&[CLIP_VISUAL, Syntax::Keywords(&["text"])]);
pub(crate) static WEBKIT_BACKGROUND_CLIP: Syntax = comma_repeat(&WEBKIT_CLIP_KEYWORD, usize::MAX);
static WEBKIT_ORIGIN_KEYWORD: Syntax = Syntax::OneOf(&[
    BOX_KEYWORD,
    Syntax::Alias(&[
        ("content", "content-box"),
        ("padding", "padding-box"),
        ("border", "border-box"),
    ]),
]);
pub(crate) static WEBKIT_BACKGROUND_ORIGIN: Syntax =
    comma_repeat(&WEBKIT_ORIGIN_KEYWORD, usize::MAX);
static WEBKIT_MASK_CLIP_KEYWORD: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["border-box", "padding-box", "content-box", "text"]),
    Syntax::Alias(&[
        ("border", "border-box"),
        ("padding", "padding-box"),
        ("content", "content-box"),
    ]),
]);
pub(crate) static WEBKIT_MASK_CLIP: Syntax = comma_repeat(&WEBKIT_MASK_CLIP_KEYWORD, usize::MAX);
static WEBKIT_MASK_ORIGIN_KEYWORD: Syntax = Syntax::OneOf(&[
    BOX_KEYWORD,
    Syntax::Alias(&[
        ("border", "border-box"),
        ("padding", "padding-box"),
        ("content", "content-box"),
    ]),
]);
pub(crate) static WEBKIT_MASK_ORIGIN: Syntax =
    comma_repeat(&WEBKIT_MASK_ORIGIN_KEYWORD, usize::MAX);

static BLEND_KEYWORD: Syntax = Syntax::Keywords(&[
    "normal",
    "multiply",
    "screen",
    "overlay",
    "darken",
    "lighten",
    "color-dodge",
    "color-burn",
    "hard-light",
    "soft-light",
    "difference",
    "exclusion",
    "hue",
    "saturation",
    "color",
    "luminosity",
    "plus-lighter",
]);
static BACKGROUND_BLEND_MODE: Syntax = comma_repeat(&BLEND_KEYWORD, usize::MAX);

static ATTACHMENT_KEYWORD: Syntax = Syntax::Keywords(&["scroll", "fixed", "local"]);
static BACKGROUND_ATTACHMENT: Syntax = comma_repeat(&ATTACHMENT_KEYWORD, usize::MAX);

static MASK_IMAGE: Syntax = comma_repeat(&IMAGE, usize::MAX);
static MASK_MODE: Syntax = comma_repeat(
    &Syntax::Keywords(&["match-source", "alpha", "luminance"]),
    usize::MAX,
);
static MASK_COMPOSITE: Syntax = comma_repeat(
    &Syntax::Keywords(&["add", "subtract", "intersect", "exclude"]),
    usize::MAX,
);
pub(crate) static WEBKIT_MASK_COMPOSITE: Syntax = comma_repeat(
    &Syntax::Keywords(&[
        "clear",
        "copy",
        "source-over",
        "source-in",
        "source-out",
        "source-atop",
        "destination-over",
        "destination-in",
        "destination-out",
        "destination-atop",
        "xor",
        "plus-lighter",
    ]),
    usize::MAX,
);
static MASK_TYPE: Syntax = Syntax::Keywords(&["luminance", "alpha"]);

static FILL: Syntax = Syntax::Keywords(&["fill"]);
static LENGTH_OR_NUMBER: Syntax = Syntax::OneOf(&[NUMBER_NON_NEGATIVE, LENGTH_NON_NEGATIVE]);
static NUMBER_OR_PERCENT: Syntax = Syntax::OneOf(&[PERCENT_NON_NEGATIVE, NUMBER_NON_NEGATIVE]);
static WIDTH_SIDE: Syntax = Syntax::OneOf(&[NUMBER_NON_NEGATIVE, LENGTH_PCT_NON_NEGATIVE, AUTO]);
pub(super) static BORDER_IMAGE_SLICE: Syntax = Syntax::Map(
    &Syntax::Seq(
        Sep::Space,
        &[
            Syntax::Opt(&FILL),
            Syntax::Rect(&NUMBER_OR_PERCENT),
            Syntax::Opt(&FILL),
        ],
    ),
    slice_value,
);
pub(super) static BORDER_IMAGE_WIDTH: Syntax = Syntax::Rect(&WIDTH_SIDE);
pub(super) static BORDER_IMAGE_OUTSET: Syntax = Syntax::Rect(&LENGTH_OR_NUMBER);
static BORDER_IMAGE_REPEAT_KEYWORD: Syntax =
    Syntax::Keywords(&["stretch", "repeat", "round", "space"]);
pub(super) static BORDER_IMAGE_REPEAT: Syntax = Syntax::PairDedup(&BORDER_IMAGE_REPEAT_KEYWORD);

static BOX_DECORATION_BREAK: Syntax = Syntax::Keywords(&["slice", "clone"]);
/// Canonical object-fit keywords for each matched flag bit mask.
static OBJECT_FIT_WORDS: &[(u32, &[&str])] = &[
    (0b00001, &["fill"]),
    (0b00010, &["none"]),
    (0b00100, &["contain"]),
    (0b01000, &["cover"]),
    (0b11000, &["cover", "scale-down"]),
];
static OBJECT_FIT_SPEC: FlagSpec = FlagSpec::new(
    &["fill", "none", "contain", "cover", "scale-down"],
    FlagOutput::Table {
        rows: OBJECT_FIT_WORDS,
        default: &["scale-down"],
    },
)
.groups(&[0b01111, 0b10011]);
static OBJECT_FIT: Syntax = Syntax::FlagSet(&OBJECT_FIT_SPEC);

pub static ROWS: &[ExtRow] = rows! {
    BackgroundAttachment => "scroll", BACKGROUND_ATTACHMENT;
    BackgroundBlendMode => "normal", BACKGROUND_BLEND_MODE;
    BackgroundClip => "border-box", BACKGROUND_CLIP;
    BackgroundOrigin => "padding-box", BOX_LIST;
    BackgroundPositionX => "0%", POSITION_X;
    BackgroundPositionY => "0%", POSITION_Y;
    BackgroundRepeat => "repeat", REPEAT;
    BackgroundSize => "auto", SIZE;
    BorderImageOutset => "0", BORDER_IMAGE_OUTSET;
    BorderImageRepeat => "stretch", BORDER_IMAGE_REPEAT;
    BorderImageSlice => "100%", BORDER_IMAGE_SLICE;
    BorderImageSource => "none", IMAGE;
    BorderImageWidth => "1", BORDER_IMAGE_WIDTH;
    BoxDecorationBreak => "slice", BOX_DECORATION_BREAK;
    MaskClip => "border-box", MASK_CLIP;
    MaskComposite => "add", MASK_COMPOSITE;
    MaskImage => "none", MASK_IMAGE;
    MaskMode => "match-source", MASK_MODE;
    MaskOrigin => "border-box", MASK_ORIGIN;
    MaskPositionX => "0%", POSITION_X;
    MaskPositionY => "0%", POSITION_Y;
    MaskRepeat => "repeat", REPEAT;
    MaskSize => "auto", SIZE;
    MaskType => "luminance", MASK_TYPE;
    ObjectFit => "fill", OBJECT_FIT;
    ObjectPosition => "50% 50%", OBJECT_POSITION;
};

/// Legacy `-webkit-background-size` list: only the last layer duplicates a
/// single length or percentage; other single layers keep an auto height.
fn webkit_size_value(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List {
        sep: Sep::Comma,
        items,
    } = value
    else {
        return None;
    };
    let last = items.len().checked_sub(1)?;
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let layer = if index == last {
            webkit_last_layer(item.clone())?
        } else {
            size_value(item.clone())?
        };
        out.push(layer);
    }
    collapse_single(ExtValue::List {
        sep: Sep::Comma,
        items: out.into_boxed_slice(),
    })
}

fn webkit_last_layer(value: ExtValue) -> Option<ExtValue> {
    match value {
        ExtValue::List { sep, items } => {
            if items.len() != 1 {
                return size_value(ExtValue::List { sep, items });
            }
            let width = items.first()?.clone();
            if width == ExtValue::Keyword("auto") {
                return size_value(ExtValue::List { sep, items });
            }
            Some(space_list(vec![width.clone(), width]))
        }
        other => Some(other),
    }
}

/// Canonical `background-size` layer: `auto auto` collapses to `auto`.
fn size_value(value: ExtValue) -> Option<ExtValue> {
    let items = match value {
        ExtValue::List { items, .. } => items,
        other => return Some(other),
    };
    let auto = ExtValue::Keyword("auto");
    let width = items.first()?.clone();
    let height = items.get(1).cloned().unwrap_or_else(|| auto.clone());
    if width == auto && height == auto {
        return Some(auto);
    }
    Some(space_list(vec![width, height]))
}

/// Canonical `background-repeat` layer from one or two keywords.
fn repeat_value(value: ExtValue) -> Option<ExtValue> {
    let items = match value {
        ExtValue::List { items, .. } => items,
        other => return Some(other),
    };
    let first = keyword(items.first()?)?;
    if first == "repeat-x" || first == "repeat-y" {
        return (items.len() == 1).then_some(ExtValue::Keyword(first));
    }
    let second = match items.get(1) {
        Some(second) => keyword(second)?,
        None => first,
    };
    match (first, second) {
        ("repeat", "no-repeat") => Some(ExtValue::Keyword("repeat-x")),
        ("no-repeat", "repeat") => Some(ExtValue::Keyword("repeat-y")),
        _ => Some(pair_dedup(
            ExtValue::Keyword(first),
            Some(ExtValue::Keyword(second)),
        )),
    }
}

/// The keyword of a keyword value, for the list maps above.
fn keyword(value: &ExtValue) -> Option<&'static str> {
    match value {
        ExtValue::Keyword(word) => Some(word),
        _ => None,
    }
}

/// Collapse a one-item comma list to its item, as `parse_comma_list` does.
fn collapse_single(value: ExtValue) -> Option<ExtValue> {
    if let ExtValue::List {
        sep: Sep::Comma,
        items,
    } = &value
    {
        if items.len() == 1 {
            return Some(items[0].clone());
        }
    }
    Some(value)
}

/// `fill` plus one to four slice sides, with `fill` written last.
fn slice_value(value: ExtValue) -> Option<ExtValue> {
    let items = match value {
        ExtValue::List { items, .. } => items,
        other => return Some(other),
    };
    let mut fill = false;
    let mut sides: Vec<ExtValue> = Vec::new();
    for item in items.iter() {
        match item {
            ExtValue::Keyword("fill") if fill => return None,
            ExtValue::Keyword("fill") => fill = true,
            ExtValue::List { items: rect, .. } => sides.extend(rect.iter().cloned()),
            other => sides.push(other.clone()),
        }
    }
    for side in &mut sides {
        if let ExtValue::Number(number) = side {
            *number = number.round();
        }
    }
    if fill {
        sides.push(ExtValue::Keyword("fill"));
    }
    Some(space_list(sides))
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::{check_id_cases, render_text};
    use crate::properties::PropertyId;

    #[test]
    fn initial_values_write_their_text() {
        for row in ROWS {
            assert_eq!(
                render_text(row, row.initial).as_deref(),
                Some(row.initial),
                "initial for {:?}",
                row.id
            );
        }
    }

    #[test]
    fn computed_text_matches_stylo() {
        // Expected texts come from Stylo's ToCss and the WPT files named below.
        let cases: &[(PropertyId, &str, Option<&str>)] = &[
            // css-backgrounds/parsing/background-attachment-computed.html
            (PropertyId::BackgroundAttachment, "fixed", Some("fixed")),
            (
                PropertyId::BackgroundAttachment,
                "scroll, fixed, local",
                Some("scroll, fixed, local"),
            ),
            (
                PropertyId::BackgroundAttachment,
                "local, fixed, scroll, fixed",
                Some("local, fixed, scroll, fixed"),
            ),
            (PropertyId::BackgroundAttachment, "auto", None),
            (PropertyId::BackgroundAttachment, "local, none", None),
            // compositing/parsing/background-blend-mode-computed.html
            (
                PropertyId::BackgroundBlendMode,
                "multiply",
                Some("multiply"),
            ),
            (
                PropertyId::BackgroundBlendMode,
                "normal, luminosity, color",
                Some("normal, luminosity, color"),
            ),
            (
                PropertyId::BackgroundBlendMode,
                "screen, overlay",
                Some("screen, overlay"),
            ),
            (PropertyId::BackgroundBlendMode, "auto", None),
            (PropertyId::BackgroundBlendMode, "normal luminosity", None),
            // css-backgrounds/parsing/background-clip-computed.html
            (
                PropertyId::BackgroundClip,
                "padding-box",
                Some("padding-box"),
            ),
            (PropertyId::BackgroundClip, "text", Some("text")),
            (
                PropertyId::BackgroundClip,
                "border-area",
                Some("border-area"),
            ),
            (
                PropertyId::BackgroundClip,
                "text border-area",
                Some("border-area text"),
            ),
            (PropertyId::BackgroundClip, "border-box text", None),
            (
                PropertyId::BackgroundClip,
                "content-box, border-box, padding-box",
                Some("content-box, border-box, padding-box"),
            ),
            (PropertyId::BackgroundClip, "border", None),
            (PropertyId::BackgroundClip, "fill-box", None),
            // css-backgrounds/parsing/background-origin-computed.html
            (
                PropertyId::BackgroundOrigin,
                "border-box",
                Some("border-box"),
            ),
            (
                PropertyId::BackgroundOrigin,
                "content-box, border-box",
                Some("content-box, border-box"),
            ),
            (
                PropertyId::BackgroundOrigin,
                "padding-box",
                Some("padding-box"),
            ),
            (PropertyId::BackgroundOrigin, "fill-box", None),
            (PropertyId::BackgroundOrigin, "margin-box", None),
            // css-backgrounds/parsing/background-position-x-computed.html
            (PropertyId::BackgroundPositionX, "center", Some("50%")),
            (PropertyId::BackgroundPositionX, "right", Some("100%")),
            (
                PropertyId::BackgroundPositionX,
                "-20%, 10px",
                Some("-20%, 10px"),
            ),
            (PropertyId::BackgroundPositionX, "left -20%", Some("-20%")),
            (
                PropertyId::BackgroundPositionX,
                "calc(10px - 0.5em)",
                Some("2px"),
            ),
            (PropertyId::BackgroundPositionX, "bottom", None),
            (PropertyId::BackgroundPositionX, "center 10px", None),
            (PropertyId::BackgroundPositionX, "right left", None),
            // css-backgrounds/parsing/background-position-y-computed.html
            (PropertyId::BackgroundPositionY, "bottom", Some("100%")),
            (
                PropertyId::BackgroundPositionY,
                "center, top",
                Some("50%, 0%"),
            ),
            (PropertyId::BackgroundPositionY, "top -20%", Some("-20%")),
            (
                PropertyId::BackgroundPositionY,
                "calc(10px - 0.5em)",
                Some("2px"),
            ),
            (PropertyId::BackgroundPositionY, "left", None),
            (PropertyId::BackgroundPositionY, "bottom top", None),
            // css-backgrounds/parsing/background-repeat-computed.html
            (PropertyId::BackgroundRepeat, "repeat-x", Some("repeat-x")),
            (
                PropertyId::BackgroundRepeat,
                "round no-repeat",
                Some("round no-repeat"),
            ),
            (
                PropertyId::BackgroundRepeat,
                "repeat repeat",
                Some("repeat"),
            ),
            (
                PropertyId::BackgroundRepeat,
                "repeat space, round no-repeat, repeat-x",
                Some("repeat space, round no-repeat, repeat-x"),
            ),
            (PropertyId::BackgroundRepeat, "45", None),
            (PropertyId::BackgroundRepeat, "repeat-y round", None),
            // css-backgrounds/parsing/background-size-computed.html
            (PropertyId::BackgroundSize, "1px", Some("1px auto")),
            (PropertyId::BackgroundSize, "auto auto", Some("auto")),
            (PropertyId::BackgroundSize, "contain", Some("contain")),
            (
                PropertyId::BackgroundSize,
                "auto 1px, 2% 3%, contain",
                Some("auto 1px, 2% 3%, contain"),
            ),
            (PropertyId::BackgroundSize, "-1px", None),
            (PropertyId::BackgroundSize, "1px 2px 3px", None),
            // css-backgrounds/parsing/border-image-outset-computed.html
            (PropertyId::BorderImageOutset, "2", Some("2")),
            (PropertyId::BorderImageOutset, "1px", Some("1px")),
            (
                PropertyId::BorderImageOutset,
                "1px 2 3px",
                Some("1px 2 3px"),
            ),
            (
                PropertyId::BorderImageOutset,
                "1px 2 3px 4",
                Some("1px 2 3px 4"),
            ),
            (PropertyId::BorderImageOutset, "-1", None),
            (PropertyId::BorderImageOutset, "1%", None),
            // css-backgrounds/parsing/border-image-repeat-computed.html
            (PropertyId::BorderImageRepeat, "round", Some("round")),
            (
                PropertyId::BorderImageRepeat,
                "round space",
                Some("round space"),
            ),
            (PropertyId::BorderImageRepeat, "space space", Some("space")),
            (
                PropertyId::BorderImageRepeat,
                "stretch repeat",
                Some("stretch repeat"),
            ),
            (PropertyId::BorderImageRepeat, "auto", None),
            (PropertyId::BorderImageRepeat, "stretch repeat round", None),
            // css-backgrounds/parsing/border-image-slice-computed.html
            (PropertyId::BorderImageSlice, "1", Some("1")),
            (PropertyId::BorderImageSlice, "1.5", Some("2")),
            (PropertyId::BorderImageSlice, "1.4 2.5", Some("1 3")),
            (PropertyId::BorderImageSlice, "50%", Some("50%")),
            (PropertyId::BorderImageSlice, "calc(1 + 1)", Some("2")),
            (PropertyId::BorderImageSlice, "1 2% 3", Some("1 2% 3")),
            (
                PropertyId::BorderImageSlice,
                "1% 2 3% 4 fill",
                Some("1% 2 3% 4 fill"),
            ),
            (
                PropertyId::BorderImageSlice,
                "fill 1 2% 3 4%",
                Some("1 2% 3 4% fill"),
            ),
            (PropertyId::BorderImageSlice, "-10", None),
            (PropertyId::BorderImageSlice, "fill 10% fill", None),
            (PropertyId::BorderImageSlice, "fill", None),
            (PropertyId::BorderImageSlice, "1% fill 2%", None),
            // css-backgrounds/parsing/border-image-source-computed.html
            (PropertyId::BorderImageSource, "none", Some("none")),
            (
                PropertyId::BorderImageSource,
                "url(\"http://www.example.com/\")",
                Some("url(\"http://www.example.com/\")"),
            ),
            (
                PropertyId::BorderImageSource,
                "linear-gradient(-45deg, red, lime)",
                Some("linear-gradient(-45deg, rgb(255, 0, 0), rgb(0, 255, 0))"),
            ),
            (
                PropertyId::BorderImageSource,
                "conic-gradient(rgb(124, 137, 128) 0, rgb(124, 137, 128) 0)",
                Some("conic-gradient(rgb(124, 137, 128) 0deg, rgb(124, 137, 128) 0deg)"),
            ),
            (
                PropertyId::BorderImageSource,
                "conic-gradient(from 45deg, red 0%, blue 50%)",
                Some("conic-gradient(from 45deg, rgb(255, 0, 0) 0%, rgb(0, 0, 255) 50%)"),
            ),
            (
                PropertyId::BorderImageSource,
                "linear-gradient(red 0, blue 10px)",
                Some("linear-gradient(rgb(255, 0, 0) 0px, rgb(0, 0, 255) 10px)"),
            ),
            (
                PropertyId::BorderImageSource,
                "radial-gradient(red 0, blue 50%)",
                Some("radial-gradient(rgb(255, 0, 0) 0px, rgb(0, 0, 255) 50%)"),
            ),
            (PropertyId::BorderImageSource, "auto", None),
            (
                PropertyId::BorderImageSource,
                "none, url(\"http://www.example.com/\")",
                None,
            ),
            // css-backgrounds/parsing/border-image-width-computed.html
            (PropertyId::BorderImageWidth, "0", Some("0")),
            (PropertyId::BorderImageWidth, "10px", Some("10px")),
            (
                PropertyId::BorderImageWidth,
                "1 auto 10px",
                Some("1 auto 10px"),
            ),
            (
                PropertyId::BorderImageWidth,
                "20% 10px auto 1",
                Some("20% 10px auto 1"),
            ),
            (PropertyId::BorderImageWidth, "-1px", None),
            (PropertyId::BorderImageWidth, "none", None),
            // css-break/parsing/box-decoration-break-computed.html
            (PropertyId::BoxDecorationBreak, "clone", Some("clone")),
            (PropertyId::BoxDecorationBreak, "slice", Some("slice")),
            (PropertyId::BoxDecorationBreak, "CLONE", Some("clone")),
            (PropertyId::BoxDecorationBreak, "auto", None),
            (PropertyId::BoxDecorationBreak, "slice clone", None),
            // css-masking/parsing/mask-clip-computed.html
            (PropertyId::MaskClip, "padding-box", Some("padding-box")),
            (PropertyId::MaskClip, "border-box", Some("border-box")),
            (
                PropertyId::MaskClip,
                "content-box, border-box",
                Some("content-box, border-box"),
            ),
            (PropertyId::MaskClip, "no-clip", Some("no-clip")),
            (
                PropertyId::MaskClip,
                "fill-box, view-box",
                Some("fill-box, view-box"),
            ),
            (PropertyId::MaskClip, "text", Some("text")),
            (PropertyId::MaskClip, "margin-box", None),
            (PropertyId::MaskClip, "padding", None),
            (PropertyId::MaskClip, "border", None),
            (PropertyId::MaskOrigin, "padding", None),
            (PropertyId::MaskOrigin, "content", None),
            // css-masking/parsing/mask-composite-computed.html
            (PropertyId::MaskComposite, "subtract", Some("subtract")),
            (PropertyId::MaskComposite, "intersect", Some("intersect")),
            (
                PropertyId::MaskComposite,
                "add, subtract",
                Some("add, subtract"),
            ),
            (PropertyId::MaskComposite, "add", Some("add")),
            (PropertyId::MaskComposite, "xor", None),
            (PropertyId::MaskComposite, "source-in", None),
            (PropertyId::MaskComposite, "add subtract", None),
            // css-masking/parsing/mask-image-computed.html
            (PropertyId::MaskImage, "none", Some("none")),
            (
                PropertyId::MaskImage,
                "url(\"http://{{host}}/\")",
                Some("url(\"http://{{host}}/\")"),
            ),
            (
                PropertyId::MaskImage,
                "none, url(\"http://{{host}}/\")",
                Some("none, url(\"http://{{host}}/\")"),
            ),
            (PropertyId::MaskImage, "auto", None),
            (PropertyId::MaskImage, "none, auto", None),
            // css-masking/parsing/mask-mode-computed.html
            (PropertyId::MaskMode, "alpha", Some("alpha")),
            (
                PropertyId::MaskMode,
                "luminance, alpha",
                Some("luminance, alpha"),
            ),
            (
                PropertyId::MaskMode,
                "match-source, alpha, luminance, luminance",
                Some("match-source, alpha, luminance, luminance"),
            ),
            (PropertyId::MaskMode, "auto", None),
            (PropertyId::MaskMode, "alpha luminance", None),
            // css-masking/parsing/mask-origin-computed.html
            (PropertyId::MaskOrigin, "border-box", Some("border-box")),
            (PropertyId::MaskOrigin, "padding-box", Some("padding-box")),
            (
                PropertyId::MaskOrigin,
                "content-box, padding-box",
                Some("content-box, padding-box"),
            ),
            (PropertyId::MaskOrigin, "fill-box", Some("fill-box")),
            (
                PropertyId::MaskOrigin,
                "view-box, stroke-box",
                Some("view-box, stroke-box"),
            ),
            (PropertyId::MaskOrigin, "text", None),
            (PropertyId::MaskOrigin, "no-clip", None),
            // css-masking/parsing/mask-position-x-computed.html
            (PropertyId::MaskPositionX, "center", Some("50%")),
            (PropertyId::MaskPositionX, "left -20%", Some("-20%")),
            (PropertyId::MaskPositionX, "10px, 0.5em", Some("10px, 8px")),
            (PropertyId::MaskPositionX, "top", None),
            (PropertyId::MaskPositionX, "right left", None),
            // css-masking/parsing/mask-position-y-computed.html
            (PropertyId::MaskPositionY, "bottom", Some("100%")),
            (PropertyId::MaskPositionY, "top -20%", Some("-20%")),
            (
                PropertyId::MaskPositionY,
                "center, bottom",
                Some("50%, 100%"),
            ),
            (PropertyId::MaskPositionY, "left", None),
            (PropertyId::MaskPositionY, "x-start", None),
            // css-masking/parsing/mask-repeat-computed.html
            (PropertyId::MaskRepeat, "repeat-x", Some("repeat-x")),
            (PropertyId::MaskRepeat, "no-repeat repeat", Some("repeat-y")),
            (PropertyId::MaskRepeat, "space space", Some("space")),
            (
                PropertyId::MaskRepeat,
                "repeat-x, repeat-y",
                Some("repeat-x, repeat-y"),
            ),
            (PropertyId::MaskRepeat, "auto", None),
            (PropertyId::MaskRepeat, "repeat undefined", None),
            // css-masking/parsing/mask-size-computed.html
            (PropertyId::MaskSize, "100%", Some("100% auto")),
            (PropertyId::MaskSize, "cover", Some("cover")),
            (PropertyId::MaskSize, "auto, 100%", Some("auto, 100% auto")),
            (PropertyId::MaskSize, "-1px", None),
            (PropertyId::MaskSize, "1px 2px 3px", None),
            // css-masking/parsing/mask-type-computed.html
            (PropertyId::MaskType, "alpha", Some("alpha")),
            (PropertyId::MaskType, "luminance", Some("luminance")),
            (PropertyId::MaskType, "ALPHA", Some("alpha")),
            (PropertyId::MaskType, "auto", None),
            (PropertyId::MaskType, "alpha, luminance", None),
            // css-images/parsing/object-fit-computed.html
            (PropertyId::ObjectFit, "contain", Some("contain")),
            (PropertyId::ObjectFit, "fill", Some("fill")),
            (
                PropertyId::ObjectFit,
                "cover scale-down",
                Some("cover scale-down"),
            ),
            (
                PropertyId::ObjectFit,
                "contain scale-down",
                Some("scale-down"),
            ),
            (PropertyId::ObjectFit, "auto", None),
            (PropertyId::ObjectFit, "fill scale-down", None),
            (PropertyId::ObjectFit, "contain cover", None),
            // css-images/parsing/object-position-computed.html
            (PropertyId::ObjectPosition, "top", Some("50% 0%")),
            (PropertyId::ObjectPosition, "10% center", Some("10% 50%")),
            (PropertyId::ObjectPosition, "center left", Some("0% 50%")),
            (
                PropertyId::ObjectPosition,
                "center bottom",
                Some("50% 100%"),
            ),
            (
                PropertyId::ObjectPosition,
                "right 30% top 60px",
                Some("70% 60px"),
            ),
            (PropertyId::ObjectPosition, "auto", None),
            (PropertyId::ObjectPosition, "1px 2px 3px", None),
            (PropertyId::ObjectPosition, "left 4px top", None),
            (PropertyId::ObjectPosition, "right 10px", Some("100% 10px")),
            (PropertyId::ObjectPosition, "left 10px", Some("0% 10px")),
            (PropertyId::ObjectPosition, "top 10px left", None),
            (PropertyId::ObjectPosition, "bottom 10px left", None),
            (PropertyId::ObjectPosition, "bottom 10px", None),
            (PropertyId::ObjectPosition, "left right", None),
        ];
        check_id_cases(ROWS, cases);
    }
}
