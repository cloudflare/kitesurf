// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interface, overflow, overscroll and scrollbar longhands.

use super::{ExtRow, ExtValue, Sep, Syntax};
use crate::properties::PropertyId;

const CURSOR_KEYWORDS: &[&str] = &[
    "none",
    "default",
    "pointer",
    "context-menu",
    "help",
    "progress",
    "wait",
    "cell",
    "crosshair",
    "text",
    "vertical-text",
    "alias",
    "copy",
    "move",
    "no-drop",
    "not-allowed",
    "grab",
    "grabbing",
    "e-resize",
    "n-resize",
    "ne-resize",
    "nw-resize",
    "s-resize",
    "se-resize",
    "sw-resize",
    "w-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
    "col-resize",
    "row-resize",
    "all-scroll",
    "zoom-in",
    "zoom-out",
    "auto",
];

const CURSOR_ALIASES: &[(&str, &str)] = &[
    ("-moz-grab", "grab"),
    ("-moz-grabbing", "grabbing"),
    ("-moz-zoom-in", "zoom-in"),
    ("-moz-zoom-out", "zoom-out"),
];

const CURSOR_KIND: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(CURSOR_KEYWORDS),
    Syntax::Alias(CURSOR_ALIASES),
]);

const CURSOR_HOTSPOT_NUMBER: Syntax = Syntax::Number {
    min: f32::MIN,
    max: f32::MAX,
};

static CURSOR_HOTSPOT: Syntax =
    Syntax::Seq(Sep::Space, &[CURSOR_HOTSPOT_NUMBER, CURSOR_HOTSPOT_NUMBER]);
static CURSOR_IMAGE: Syntax = Syntax::Seq(Sep::Space, &[Syntax::Url, Syntax::Opt(&CURSOR_HOTSPOT)]);
static CURSOR: Syntax = Syntax::OneOf(&[
    CURSOR_KIND,
    Syntax::Seq(
        Sep::Comma,
        &[
            Syntax::Repeat {
                item: &CURSOR_IMAGE,
                sep: Sep::Comma,
                min: 1,
                max: 64,
            },
            CURSOR_KIND,
        ],
    ),
]);

static AUTO_OR_COLOR: Syntax = Syntax::OneOf(&[Syntax::Keywords(&["auto"]), Syntax::Color]);

const CLIP_MARGIN_BOX: Syntax = Syntax::Keywords(&["content-box", "padding-box", "border-box"]);

static OVERFLOW_CLIP_MARGIN: Syntax = Syntax::Map(
    &Syntax::AnyOrder(&[CLIP_MARGIN_BOX, Syntax::Length { min: 0.0 }]),
    clip_margin,
);

static OVERSCROLL_BEHAVIOR: Syntax = Syntax::Keywords(&["auto", "contain", "chain", "none"]);

static SCROLLBAR_COLOR: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["auto"]),
    Syntax::Seq(Sep::Space, &[Syntax::Color, Syntax::Color]),
]);

static SCROLLBAR_GUTTER_MIXED: Syntax = Syntax::AnyOrder(&[
    Syntax::Keywords(&["stable"]),
    Syntax::Keywords(&["both-edges"]),
]);
static SCROLLBAR_GUTTER: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["auto"]),
    Syntax::Map(&SCROLLBAR_GUTTER_MIXED, require_stable),
]);

static APPEARANCE: Syntax = Syntax::Keywords(&[
    "none",
    "auto",
    "searchfield",
    "textarea",
    "checkbox",
    "radio",
    "menulist",
    "listbox",
    "meter",
    "progress-bar",
    "button",
    "textfield",
    "menulist-button",
    "base",
    "base-select",
]);

static POINTER_EVENTS: Syntax = Syntax::Keywords(&[
    "auto",
    "none",
    "visiblepainted",
    "visiblefill",
    "visiblestroke",
    "visible",
    "painted",
    "fill",
    "stroke",
    "all",
]);

static TOUCH_ACTION: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["none", "auto", "manipulation"]),
    Syntax::AnyOrder(&[
        Syntax::Keywords(&["pan-x"]),
        Syntax::Keywords(&["pan-y"]),
        Syntax::Keywords(&["pinch-zoom"]),
    ]),
]);

/// Canonical text: padding-box is the default box and omits its keyword.
fn clip_margin(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let mut box_keyword: Option<&'static str> = None;
    let mut offset: Option<f32> = None;
    for item in items.iter() {
        match item {
            ExtValue::Keyword(name) => box_keyword = Some(*name),
            ExtValue::Px(px) => offset = Some(*px),
            _ => return None,
        }
    }
    match (box_keyword, offset) {
        (Some(name), Some(px)) if name != "padding-box" => {
            if px == 0.0 {
                Some(ExtValue::Keyword(name))
            } else {
                Some(ExtValue::List {
                    sep: Sep::Space,
                    items: vec![ExtValue::Keyword(name), ExtValue::Px(px)].into_boxed_slice(),
                })
            }
        }
        (_, Some(px)) => Some(ExtValue::Px(px)),
        (Some("padding-box"), None) => Some(ExtValue::Px(0.0)),
        (Some(name), None) => Some(ExtValue::Keyword(name)),
        (None, None) => None,
    }
}

/// Mixed scrollbar-gutter flags require stable (specified/ui.rs validate_mixed).
fn require_stable(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = &value else {
        return None;
    };
    if items
        .iter()
        .any(|item| matches!(item, ExtValue::Keyword("stable")))
    {
        Some(value)
    } else {
        None
    }
}

pub static ROWS: &[ExtRow] = &[
    ExtRow {
        id: PropertyId::AccentColor,
        initial: "auto",
        syntax: &AUTO_OR_COLOR,
    },
    ExtRow {
        id: PropertyId::Appearance,
        initial: "none",
        syntax: &APPEARANCE,
    },
    ExtRow {
        id: PropertyId::CaretColor,
        initial: "auto",
        syntax: &AUTO_OR_COLOR,
    },
    ExtRow {
        id: PropertyId::Cursor,
        initial: "auto",
        syntax: &CURSOR,
    },
    ExtRow {
        id: PropertyId::FieldSizing,
        initial: "fixed",
        syntax: &Syntax::Keywords(&["fixed", "content"]),
    },
    ExtRow {
        id: PropertyId::ForcedColorAdjust,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "none"]),
    },
    ExtRow {
        id: PropertyId::Interactivity,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "inert"]),
    },
    ExtRow {
        id: PropertyId::OverflowClipMargin,
        initial: "0px",
        syntax: &OVERFLOW_CLIP_MARGIN,
    },
    ExtRow {
        id: PropertyId::OverscrollBehaviorX,
        initial: "auto",
        syntax: &OVERSCROLL_BEHAVIOR,
    },
    ExtRow {
        id: PropertyId::OverscrollBehaviorY,
        initial: "auto",
        syntax: &OVERSCROLL_BEHAVIOR,
    },
    ExtRow {
        id: PropertyId::PointerEvents,
        initial: "auto",
        syntax: &POINTER_EVENTS,
    },
    ExtRow {
        id: PropertyId::ScrollbarColor,
        initial: "auto",
        syntax: &SCROLLBAR_COLOR,
    },
    ExtRow {
        id: PropertyId::ScrollbarGutter,
        initial: "auto",
        syntax: &SCROLLBAR_GUTTER,
    },
    ExtRow {
        id: PropertyId::ScrollbarWidth,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "thin", "none"]),
    },
    ExtRow {
        id: PropertyId::TouchAction,
        initial: "auto",
        syntax: &TOUCH_ACTION,
    },
];

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::computed::StylePool;
    use crate::limits::StyleLimits;
    use crate::properties::ext::{parse, ExtCtx};
    use crate::properties::{property_meta, PropertyId};
    use crate::values::calc::EvalContext;

    fn render(id: PropertyId, input: &str) -> Option<String> {
        let row = ROWS.iter().find(|row| row.id == id)?;
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: crate::computed::WritingMode::HorizontalTb,
        };
        let mut pool = StylePool::new();
        let value = parse(row.syntax, input, &mut pool, &ctx)?;
        let mut out = String::new();
        value.write(&pool, &mut out);
        Some(out)
    }

    #[test]
    fn computed_text_matches_stylo() {
        let cases: &[(PropertyId, &str, Option<&str>)] = &[
            (PropertyId::AccentColor, "red", Some("rgb(255, 0, 0)")),
            (PropertyId::AccentColor, "blue", Some("rgb(0, 0, 255)")),
            (PropertyId::AccentColor, "#fff", Some("rgb(255, 255, 255)")),
            (PropertyId::AccentColor, "auto", Some("auto")),
            (PropertyId::AccentColor, "auto auto", None),
            (PropertyId::AccentColor, "red blue", None),
            (PropertyId::AccentColor, "12px", None),
            (PropertyId::Appearance, "auto", Some("auto")),
            (PropertyId::Appearance, "none", Some("none")),
            (
                PropertyId::Appearance,
                "menulist-button",
                Some("menulist-button"),
            ),
            (PropertyId::Appearance, "progress-bar", Some("progress-bar")),
            (PropertyId::Appearance, "base-select", Some("base-select")),
            (PropertyId::Appearance, "menupopup", None),
            (PropertyId::Appearance, "auto none", None),
            (PropertyId::Appearance, "bogus", None),
            (PropertyId::CaretColor, "red", Some("rgb(255, 0, 0)")),
            (
                PropertyId::CaretColor,
                "transparent",
                Some("rgba(0, 0, 0, 0)"),
            ),
            (
                PropertyId::CaretColor,
                "rgba(10, 20, 30, 0.4)",
                Some("rgba(10, 20, 30, 0.4)"),
            ),
            (PropertyId::CaretColor, "auto", Some("auto")),
            (PropertyId::CaretColor, "red blue", None),
            (PropertyId::CaretColor, "12px", None),
            (PropertyId::Cursor, "default", Some("default")),
            (PropertyId::Cursor, "auto", Some("auto")),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\"), alias",
                Some("url(\"https://example.com/\"), alias"),
            ),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\") 1 calc(2 + 0), copy",
                Some("url(\"https://example.com/\") 1 2, copy"),
            ),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\") 3 -4, move",
                Some("url(\"https://example.com/\") 3 -4, move"),
            ),
            (PropertyId::Cursor, "en-resize", None),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\") alias",
                None,
            ),
            (
                PropertyId::Cursor,
                "url(\"https://example.com/\") 1, pointer",
                None,
            ),
            (PropertyId::Cursor, "linear-gradient(red), pointer", None),
            (
                PropertyId::Cursor,
                "image-set(url(\"https://example.com/\") 1x), grab",
                None,
            ),
            (PropertyId::FieldSizing, "fixed", Some("fixed")),
            (PropertyId::FieldSizing, "content", Some("content")),
            (PropertyId::FieldSizing, "CONTENT", Some("content")),
            (PropertyId::FieldSizing, "none", None),
            (PropertyId::FieldSizing, "auto", None),
            (PropertyId::FieldSizing, "100%", None),
            (PropertyId::ForcedColorAdjust, "auto", Some("auto")),
            (PropertyId::ForcedColorAdjust, "none", Some("none")),
            (PropertyId::ForcedColorAdjust, "NONE", Some("none")),
            (PropertyId::ForcedColorAdjust, "normal", None),
            (PropertyId::ForcedColorAdjust, "auto none", None),
            (PropertyId::Interactivity, "auto", Some("auto")),
            (PropertyId::Interactivity, "inert", Some("inert")),
            (PropertyId::Interactivity, "INERT", Some("inert")),
            (PropertyId::Interactivity, "none", None),
            (PropertyId::Interactivity, "auto inert", None),
            (PropertyId::OverflowClipMargin, "10px", Some("10px")),
            (
                PropertyId::OverflowClipMargin,
                "content-box",
                Some("content-box"),
            ),
            (
                PropertyId::OverflowClipMargin,
                "content-box 0px",
                Some("content-box"),
            ),
            (
                PropertyId::OverflowClipMargin,
                "10px content-box",
                Some("content-box 10px"),
            ),
            (
                PropertyId::OverflowClipMargin,
                "padding-box 10px",
                Some("10px"),
            ),
            (
                PropertyId::OverflowClipMargin,
                "border-box calc(0.5em - 100px)",
                Some("border-box"),
            ),
            (
                PropertyId::OverflowClipMargin,
                "calc(0.5em + 100px)",
                Some("108px"),
            ),
            (
                PropertyId::OverflowClipMargin,
                "calc(100px - 150px)",
                Some("0px"),
            ),
            (PropertyId::OverflowClipMargin, "-5px", None),
            (
                PropertyId::OverflowClipMargin,
                "content-box border-box",
                None,
            ),
            (PropertyId::OverflowClipMargin, "10px 20px", None),
            (PropertyId::OverscrollBehaviorX, "auto", Some("auto")),
            (PropertyId::OverscrollBehaviorX, "contain", Some("contain")),
            (PropertyId::OverscrollBehaviorX, "chain", Some("chain")),
            (PropertyId::OverscrollBehaviorX, "none", Some("none")),
            (PropertyId::OverscrollBehaviorX, "contain none", None),
            (PropertyId::OverscrollBehaviorX, "bogus", None),
            (PropertyId::OverscrollBehaviorY, "auto", Some("auto")),
            (PropertyId::OverscrollBehaviorY, "contain", Some("contain")),
            (PropertyId::OverscrollBehaviorY, "chain", Some("chain")),
            (PropertyId::OverscrollBehaviorY, "none", Some("none")),
            (PropertyId::OverscrollBehaviorY, "contain none", None),
            (PropertyId::OverscrollBehaviorY, "bogus", None),
            (PropertyId::PointerEvents, "auto", Some("auto")),
            (PropertyId::PointerEvents, "none", Some("none")),
            (
                PropertyId::PointerEvents,
                "visiblepainted",
                Some("visiblepainted"),
            ),
            (PropertyId::PointerEvents, "visible", Some("visible")),
            (PropertyId::PointerEvents, "all", Some("all")),
            (PropertyId::PointerEvents, "auto none", None),
            (PropertyId::PointerEvents, "bogus", None),
            (PropertyId::ScrollbarColor, "auto", Some("auto")),
            (
                PropertyId::ScrollbarColor,
                "red green",
                Some("rgb(255, 0, 0) rgb(0, 128, 0)"),
            ),
            (
                PropertyId::ScrollbarColor,
                "#FF0000 #00FF00",
                Some("rgb(255, 0, 0) rgb(0, 255, 0)"),
            ),
            (
                PropertyId::ScrollbarColor,
                "rgba(10, 20, 30, 0.4) blue",
                Some("rgba(10, 20, 30, 0.4) rgb(0, 0, 255)"),
            ),
            (PropertyId::ScrollbarColor, "red", None),
            (PropertyId::ScrollbarColor, "auto auto", None),
            (PropertyId::ScrollbarColor, "auto currentcolor", None),
            (PropertyId::ScrollbarColor, "red green blue", None),
            (PropertyId::ScrollbarGutter, "auto", Some("auto")),
            (PropertyId::ScrollbarGutter, "stable", Some("stable")),
            (
                PropertyId::ScrollbarGutter,
                "stable both-edges",
                Some("stable both-edges"),
            ),
            (
                PropertyId::ScrollbarGutter,
                "both-edges stable",
                Some("stable both-edges"),
            ),
            (PropertyId::ScrollbarGutter, "both-edges", None),
            (PropertyId::ScrollbarGutter, "auto stable", None),
            (PropertyId::ScrollbarGutter, "stable stable", None),
            (PropertyId::ScrollbarWidth, "auto", Some("auto")),
            (PropertyId::ScrollbarWidth, "thin", Some("thin")),
            (PropertyId::ScrollbarWidth, "none", Some("none")),
            (PropertyId::ScrollbarWidth, "THIN", Some("thin")),
            (PropertyId::ScrollbarWidth, "bogus", None),
            (PropertyId::ScrollbarWidth, "auto thin", None),
            (PropertyId::TouchAction, "auto", Some("auto")),
            (PropertyId::TouchAction, "none", Some("none")),
            (
                PropertyId::TouchAction,
                "manipulation",
                Some("manipulation"),
            ),
            (PropertyId::TouchAction, "pan-x pan-y", Some("pan-x pan-y")),
            (PropertyId::TouchAction, "pan-y pan-x", Some("pan-x pan-y")),
            (
                PropertyId::TouchAction,
                "pinch-zoom pan-x",
                Some("pan-x pinch-zoom"),
            ),
            (
                PropertyId::TouchAction,
                "pan-x pan-y pinch-zoom",
                Some("pan-x pan-y pinch-zoom"),
            ),
            (PropertyId::TouchAction, "auto pan-x", None),
            (PropertyId::TouchAction, "pan-x pan-x", None),
            (PropertyId::TouchAction, "manipulation pan-x", None),
        ];
        for &(id, input, expected) in cases {
            assert_eq!(
                render(id, input).as_deref(),
                expected,
                "{} {input:?}",
                property_meta(id).name
            );
        }
    }
}
