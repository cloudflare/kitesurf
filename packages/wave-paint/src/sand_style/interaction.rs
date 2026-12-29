// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interaction, text and debug reads from a Sand computed style.

use sand::computed::bg_filters::BgImage;
use sand::computed::shapes::ClipPathSpec;
use sand::computed::{
    BorderStyle, ColorRef, Direction, DisplayMode, OverflowMode, StyleId, StylePool, TextAlign,
    WhiteSpaceCollapse, FLAG_WEBKIT_BOX,
};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_layout::style_extract::DisplayMode as WaveDisplayMode;
use crate::Rgba8;

use super::host_geometry::{display, visibility_is_visible};

/// Stylo's `DisplayInside` as a plain type: the inside display type of a box.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayInside {
    None,
    Contents,
    Flow,
    FlowRoot,
    Flex,
    Grid,
    Table,
    TableRowGroup,
    TableColumn,
    TableColumnGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableCell,
    Ruby,
    RubyBase,
    RubyBaseContainer,
    RubyText,
    RubyTextContainer,
    WebkitBox,
}

/// The inside display type of `style`.
pub(crate) fn display_inside(pool: &StylePool, style: StyleId) -> DisplayInside {
    use DisplayInside as I;
    use DisplayMode as D;
    let box_ = pool.get(style);
    match box_.display {
        D::None => I::None,
        D::Contents => I::Contents,
        D::Block | D::Inline | D::ListItem | D::InlineListItem | D::TableCaption => I::Flow,
        D::InlineBlock | D::FlowRoot | D::FlowRootListItem | D::InlineFlowRootListItem => {
            I::FlowRoot
        }
        D::Flex | D::InlineFlex if box_.flags & FLAG_WEBKIT_BOX != 0 => I::WebkitBox,
        D::Flex | D::InlineFlex => I::Flex,
        D::Grid | D::InlineGrid => I::Grid,
        D::Table | D::InlineTable => I::Table,
        D::TableRowGroup => I::TableRowGroup,
        D::TableColumn => I::TableColumn,
        D::TableColumnGroup => I::TableColumnGroup,
        D::TableHeaderGroup => I::TableHeaderGroup,
        D::TableFooterGroup => I::TableFooterGroup,
        D::TableRow => I::TableRow,
        D::TableCell => I::TableCell,
        D::Ruby | D::BlockRuby => I::Ruby,
        D::RubyBase => I::RubyBase,
        D::RubyBaseContainer => I::RubyBaseContainer,
        D::RubyText => I::RubyText,
        D::RubyTextContainer => I::RubyTextContainer,
    }
}

/// Whether `style` generates no box.
pub(crate) fn display_is_none(pool: &StylePool, style: StyleId) -> bool {
    display(pool, style) == WaveDisplayMode::None
}

/// Whether `style` is `display: contents`.
pub(crate) fn is_display_contents(pool: &StylePool, style: StyleId) -> bool {
    display(pool, style) == WaveDisplayMode::Contents
}

/// Whether a hit test passes through `style`.
pub(crate) fn is_hit_test_transparent(pool: &StylePool, style: StyleId) -> bool {
    let pointer_events = pool.ext_value(pool.get(style).ext, PropertyId::PointerEvents);
    !visibility_is_visible(pool, style) || matches!(pointer_events, Some(ExtValue::Keyword("none")))
}

/// The `clip-path` of `style`, or `None` when it clips nothing.
pub(crate) fn clip_path(pool: &StylePool, style: StyleId) -> Option<&ClipPathSpec> {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    match effects.clip_path.as_ref()? {
        ClipPathSpec::None => None,
        spec => Some(spec),
    }
}

/// The `overflow-x` of `style`.
pub(crate) fn overflow_x(pool: &StylePool, style: StyleId) -> OverflowMode {
    pool.get(style).overflow_x
}

/// The `overflow-y` of `style`.
pub(crate) fn overflow_y(pool: &StylePool, style: StyleId) -> OverflowMode {
    pool.get(style).overflow_y
}

/// Stylo's `OverscrollBehavior` as a plain type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OverscrollBehavior {
    Auto,
    Contain,
    Chain,
    None,
}

fn overscroll_behavior(pool: &StylePool, style: StyleId, prop: PropertyId) -> OverscrollBehavior {
    match pool.ext_value(pool.get(style).ext, prop) {
        Some(ExtValue::Keyword("contain")) => OverscrollBehavior::Contain,
        Some(ExtValue::Keyword("chain")) => OverscrollBehavior::Chain,
        Some(ExtValue::Keyword("none")) => OverscrollBehavior::None,
        _ => OverscrollBehavior::Auto,
    }
}

/// The `overscroll-behavior-x` of `style`.
pub(crate) fn overscroll_behavior_x(pool: &StylePool, style: StyleId) -> OverscrollBehavior {
    overscroll_behavior(pool, style, PropertyId::OverscrollBehaviorX)
}

/// The `overscroll-behavior-y` of `style`.
pub(crate) fn overscroll_behavior_y(pool: &StylePool, style: StyleId) -> OverscrollBehavior {
    overscroll_behavior(pool, style, PropertyId::OverscrollBehaviorY)
}

/// Whether `style` is right-to-left.
pub(crate) fn direction_is_rtl(pool: &StylePool, style: StyleId) -> bool {
    pool.get(style).direction == Direction::Rtl
}

/// Whether `style` has a `transform` list.
pub(crate) fn has_transform(pool: &StylePool, style: StyleId) -> bool {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    !effects.transforms.is_empty()
}

/// The `text-align` of `style`.
pub(crate) fn text_align(pool: &StylePool, style: StyleId) -> TextAlign {
    pool.get(style).text_align
}

/// The `white-space-collapse` of `style`.
pub(crate) fn white_space_collapse(pool: &StylePool, style: StyleId) -> WhiteSpaceCollapse {
    WhiteSpaceCollapse::from_flags(pool.get(style).flags)
}

/// Stylo's `TextTransform` bits: case, math-auto, full-width and full-size-kana.
pub(crate) const TEXT_TRANSFORM_UPPERCASE: u8 = 1;
pub(crate) const TEXT_TRANSFORM_LOWERCASE: u8 = 2;
pub(crate) const TEXT_TRANSFORM_CAPITALIZE: u8 = 4;
pub(crate) const TEXT_TRANSFORM_MATH_AUTO: u8 = 8;
pub(crate) const TEXT_TRANSFORM_FULL_WIDTH: u8 = 16;
pub(crate) const TEXT_TRANSFORM_FULL_SIZE_KANA: u8 = 32;

/// Map one `text-transform` keyword to its Stylo bit.
fn text_transform_bit(word: &str) -> u8 {
    match word {
        "uppercase" => TEXT_TRANSFORM_UPPERCASE,
        "lowercase" => TEXT_TRANSFORM_LOWERCASE,
        "capitalize" => TEXT_TRANSFORM_CAPITALIZE,
        "math-auto" => TEXT_TRANSFORM_MATH_AUTO,
        "full-width" => TEXT_TRANSFORM_FULL_WIDTH,
        "full-size-kana" => TEXT_TRANSFORM_FULL_SIZE_KANA,
        _ => 0,
    }
}

/// The `text-transform` bits of `style`.
pub(crate) fn text_transform(pool: &StylePool, style: StyleId) -> u8 {
    let value = pool.ext_value(pool.get(style).ext, PropertyId::TextTransform);
    let bit = |item: &ExtValue| match item {
        ExtValue::Keyword(word) => text_transform_bit(word),
        _ => 0,
    };
    match value {
        Some(ExtValue::List { items, .. }) => items.iter().fold(0, |bits, item| bits | bit(item)),
        Some(item) => bit(item),
        None => 0,
    }
}

/// Whether `style` skips its own contents with `content-visibility: hidden`.
pub(crate) fn skips_own_contents(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        pool.ext_value(pool.get(style).ext, PropertyId::ContentVisibility),
        Some(ExtValue::Keyword("hidden"))
    )
}

/// Resolve `color` against the `color` of `style` for `currentcolor`.
fn resolve_color(pool: &StylePool, style: StyleId, color: ColorRef) -> Rgba8 {
    let color = if color == ColorRef::CURRENT {
        pool.paint(pool.get(style).paint).color
    } else {
        color
    };
    Rgba8(pool.color_rgba8(color).0)
}

/// The resolved top, right, bottom and left border colors of `style`.
pub(crate) fn border_colors(pool: &StylePool, style: StyleId) -> [Rgba8; 4] {
    let colors = pool.paint(pool.get(style).paint).border_color;
    colors.map(|color| resolve_color(pool, style, color))
}

/// The top, right, bottom and left border styles of `style`.
pub(crate) fn border_styles(pool: &StylePool, style: StyleId) -> [BorderStyle; 4] {
    pool.paint(pool.get(style).paint).border_style
}

/// The `background-image` URLs of `style` in layer order.
pub(crate) fn background_image_urls(pool: &StylePool, style: StyleId) -> Vec<String> {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    effects
        .background_images
        .iter()
        .filter_map(|image| match image {
            BgImage::Url(url) => Some(url.clone()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sand::cascade::DocumentStyles;
    use style::computed_values::pointer_events::T as StyloPointerEvents;
    use style::values::computed::basic_shape::ClipPath as StyloClipPath;
    use style::values::computed::{
        ContentVisibility as StyloContentVisibility, DirectionProperty, TextTransform as StyloTT,
        Visibility as StyloVisibility,
    };
    use style::values::specified::box_::{Display, DisplayInside as StyloInside, DisplayOutside};
    use wave_dom::sand_dom::styled_by_both;

    fn case(declarations: &str) -> (wave_dom::Document, DocumentStyles, wave_dom::NodeId) {
        let html = format!("<div id=t style=\"{declarations}\"></div>");
        let (doc, styles) = styled_by_both(&html);
        let node = doc.query_selector(doc.root(), "#t").unwrap().unwrap();
        (doc, styles, node)
    }

    fn debug<T: std::fmt::Debug>(value: &T) -> String {
        format!("{value:?}")
    }

    #[test]
    fn display_reads_match_stylo() {
        let cases = [
            "",
            "display: none",
            "display: contents",
            "display: block",
            "display: inline",
            "display: inline-block",
            "display: flow-root",
            "display: flex",
            "display: inline-flex",
            "display: grid",
            "display: inline-grid",
            "display: table",
            "display: inline-table",
            "display: table-row-group",
            "display: table-header-group",
            "display: table-footer-group",
            "display: table-row",
            "display: table-cell",
            "display: table-column",
            "display: table-column-group",
            "display: table-caption",
            "display: list-item",
            "display: flow-root list-item",
            "display: inline list-item",
            "display: inline flow-root list-item",
        ];
        for css in cases {
            let (doc, styles, node) = case(css);
            let id = styles.style_for(node.index() as usize);
            let cv = doc.computed_style(node).unwrap();
            let d = *cv.get_box().get_display();
            let inside = debug(&display_inside(&styles.pool, id));
            assert_eq!(inside, debug(&d.inside()), "{css}");
            let none = d.outside() == DisplayOutside::None && d.inside() == StyloInside::None;
            assert_eq!(display_is_none(&styles.pool, id), none, "{css}");
            let contents = d == Display::Contents;
            assert_eq!(is_display_contents(&styles.pool, id), contents, "{css}");
        }
    }

    #[test]
    fn interaction_and_text_reads_match_stylo() {
        let cases = [
            "",
            "overflow: hidden",
            "overflow-x: scroll; overflow-y: clip",
            "overscroll-behavior-x: contain; overscroll-behavior-y: none",
            "overscroll-behavior: chain",
            "direction: rtl",
            "transform: translateX(2px)",
            "transform: none",
            "text-align: center",
            "text-align: justify",
            "text-align: end",
            "white-space-collapse: preserve",
            "white-space-collapse: preserve-breaks",
            "white-space-collapse: break-spaces",
            "text-transform: uppercase",
            "text-transform: lowercase capitalize",
            "text-transform: full-width uppercase",
            "text-transform: math-auto",
            "pointer-events: none",
            "visibility: hidden",
            "visibility: collapse",
            "content-visibility: hidden",
            "content-visibility: auto",
        ];
        for css in cases {
            let (doc, styles, node) = case(css);
            let id = styles.style_for(node.index() as usize);
            let pool = &styles.pool;
            let cv = doc.computed_style(node).unwrap();
            let ox = debug(&overflow_x(pool, id));
            assert_eq!(ox, debug(cv.get_overflow_x()), "{css}");
            let oy = debug(&overflow_y(pool, id));
            assert_eq!(oy, debug(cv.get_overflow_y()), "{css}");
            let ox = overscroll_behavior_x(pool, id);
            assert_eq!(debug(&ox), debug(cv.get_overscroll_behavior_x()), "{css}");
            let oy = overscroll_behavior_y(pool, id);
            assert_eq!(debug(&oy), debug(cv.get_overscroll_behavior_y()), "{css}");
            let rtl = *cv.get_inherited_box().get_direction() == DirectionProperty::Rtl;
            assert_eq!(direction_is_rtl(pool, id), rtl, "{css}");
            let transform = !cv.get_box().transform.0.is_empty();
            assert_eq!(has_transform(pool, id), transform, "{css}");
            let align = text_align(pool, id);
            assert_eq!(debug(&align), debug(cv.get_text_align()), "{css}");
            let collapse = white_space_collapse(pool, id);
            let expected = &cv.get_inherited_text().white_space_collapse;
            assert_eq!(debug(&collapse), debug(expected), "{css}");
            let tt = cv.get_inherited_text().text_transform;
            let bits = text_transform(pool, id);
            for (bit, flag) in [
                (TEXT_TRANSFORM_UPPERCASE, StyloTT::UPPERCASE),
                (TEXT_TRANSFORM_LOWERCASE, StyloTT::LOWERCASE),
                (TEXT_TRANSFORM_CAPITALIZE, StyloTT::CAPITALIZE),
                (TEXT_TRANSFORM_MATH_AUTO, StyloTT::MATH_AUTO),
                (TEXT_TRANSFORM_FULL_WIDTH, StyloTT::FULL_WIDTH),
                (TEXT_TRANSFORM_FULL_SIZE_KANA, StyloTT::FULL_SIZE_KANA),
            ] {
                assert_eq!(bits & bit != 0, tt.intersects(flag), "{css}");
            }
            let transparent = *cv.get_pointer_events() == StyloPointerEvents::None
                || *cv.get_visibility() != StyloVisibility::Visible;
            assert_eq!(is_hit_test_transparent(pool, id), transparent, "{css}");
            let skipped = *cv.get_content_visibility() == StyloContentVisibility::Hidden;
            assert_eq!(skips_own_contents(pool, id), skipped, "{css}");
        }
    }

    #[test]
    fn clip_border_and_background_reads_match_stylo() {
        for css in [
            "",
            "clip-path: none",
            "clip-path: inset(10px)",
            "clip-path: url(#c)",
        ] {
            let (doc, styles, node) = case(css);
            let id = styles.style_for(node.index() as usize);
            let cv = doc.computed_style(node).unwrap();
            let actual = clip_path(&styles.pool, id);
            let expected = cv.get_clip_path();
            assert_eq!(actual.is_none(), matches!(expected, StyloClipPath::None));
            assert_eq!(
                matches!(actual, Some(ClipPathSpec::Url(_))),
                matches!(expected, StyloClipPath::Url(_)),
                "{css}"
            );
        }
        for css in [
            "",
            "color: blue; border: 2px solid currentcolor",
            "border-top: 1px dashed red; border-right: 2px dotted rgb(1, 2, 3); \
             border-bottom: 3px double #0f0; border-left: 4px solid transparent",
        ] {
            let (doc, styles, node) = case(css);
            let id = styles.style_for(node.index() as usize);
            let cv = doc.computed_style(node).unwrap();
            let border = cv.get_border();
            let current = crate::style_extract::current_color(&cv);
            let expected = [
                border.border_top_color.resolve_to_absolute(&current),
                border.border_right_color.resolve_to_absolute(&current),
                border.border_bottom_color.resolve_to_absolute(&current),
                border.border_left_color.resolve_to_absolute(&current),
            ]
            .map(|color| crate::style_extract::absolute_to_rgba8(&color));
            assert_eq!(border_colors(&styles.pool, id), expected, "{css}");
            let styles_expected = [
                &border.border_top_style,
                &border.border_right_style,
                &border.border_bottom_style,
                &border.border_left_style,
            ];
            let actual = border_styles(&styles.pool, id);
            assert_eq!(debug(&actual), debug(&styles_expected), "{css}");
        }
        for css in [
            "",
            "background-image: none",
            "background-image: url(https://e.test/a.png), url(https://e.test/b.png)",
            "background-image: linear-gradient(red, blue), url(https://e.test/c.png)",
        ] {
            let (doc, styles, node) = case(css);
            let id = styles.style_for(node.index() as usize);
            let cv = doc.computed_style(node).unwrap();
            let expected: Vec<String> = cv
                .get_background()
                .background_image
                .0
                .iter()
                .filter_map(|image| match image {
                    style::values::computed::Image::Url(url) => {
                        url.url().map(|u| u.as_str().to_string())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(background_image_urls(&styles.pool, id), expected, "{css}");
        }
    }
}
