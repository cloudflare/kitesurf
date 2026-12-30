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
mod tests;
