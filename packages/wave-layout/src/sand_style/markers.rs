// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Marker, counter and inline-classification reads from a Sand computed style.

use rustc_hash::FxHashSet;
use sand::computed::{self as sc, bg_filters::BgImage, StyleId, StylePool};
use sand::properties::{ext::ExtValue, PropertyId};
use sand::syntax::unescape_css;
use wave_dom::{element::ElementData, Document, NaturalSize, NodeId};

use super::box_style;
use crate::box_builder::{default_display_for_element, is_replaced_tag, InlineCheck};
use crate::counters::CounterOp;
use crate::style_extract::{BorderCollapse, BoxStyle, DisplayMode, LengthPct};

pub fn computed_inline_check(
    doc: &Document,
    el: &ElementData,
    pool: &StylePool,
    style: StyleId,
) -> InlineCheck {
    let b = pool.get(style);
    let display = b.display;
    if display == sc::DisplayMode::None {
        return InlineCheck::Skip;
    }
    let content_visibility = pool.ext_value(b.ext, PropertyId::ContentVisibility);
    let in_flow = b.position == sc::PositionKind::Static
        && b.float == sc::FloatSide::None
        && !matches!(content_visibility, Some(ExtValue::Keyword("auto")));
    let inline = display == sc::DisplayMode::Inline
        || (is_ruby_display(display)
            && !is_replaced_tag(doc, el)
            && default_display_for_element(doc, el) == DisplayMode::Inline);
    let html_control = el.ns().is_html()
        && matches!(
            &**doc.tag_name(el),
            "button" | "fieldset" | "meter" | "progress" | "legend"
        );
    if in_flow && inline && !html_control {
        return InlineCheck::Inline;
    }
    InlineCheck::Other
}

pub fn element_box_style(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    pool: &StylePool,
    style: StyleId,
) -> BoxStyle {
    let b = pool.get(style);
    let mut out = box_style(pool, style);
    let appearance = pool.ext_value(b.ext, PropertyId::Appearance);
    let has_appearance = !matches!(appearance, None | Some(ExtValue::Keyword("none")));
    if has_appearance && crate::box_builder::is_checkable(doc, node, el) {
        crate::box_builder::apply_native_control_style(&mut out);
    }
    let display = b.display;
    if is_replaced_tag(doc, el) && is_internal_table_or_ruby(display) {
        out.display = DisplayMode::InlineBlock;
    } else if is_ruby_display(display) {
        apply_ruby_display(doc, el, pool, style, &mut out);
    }
    let collapses = out.border_collapse() == BorderCollapse::Collapse;
    if matches!(out.display, DisplayMode::Table | DisplayMode::InlineTable) && collapses {
        out.set_padding([LengthPct::Px(0.0); 4]);
    }
    if b.flags & sc::FLAG_WEBKIT_BOX != 0 {
        out.display = DisplayMode::Flex;
    }
    if out.display == DisplayMode::Inline && el.ns().is_html() {
        out.display = crate::box_builder::inline_display_of(doc, el);
    }
    let flows = !matches!(
        out.display,
        DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid
    );
    if flows && el.ns().is_html() && &**doc.tag_name(el) == "button" {
        crate::box_builder::button_align_content(&mut out);
    }
    out
}

fn apply_ruby_display(
    doc: &Document,
    el: &ElementData,
    pool: &StylePool,
    style: StyleId,
    out: &mut BoxStyle,
) {
    let default = default_display_for_element(doc, el);
    let inside_ruby = pool.get(style).flags & sc::FLAG_IN_RUBY != 0;
    out.display = if default == DisplayMode::Block && inside_ruby {
        DisplayMode::InlineBlock
    } else {
        default
    };
}

fn is_ruby_display(display: sc::DisplayMode) -> bool {
    matches!(
        display,
        sc::DisplayMode::RubyBase
            | sc::DisplayMode::RubyBaseContainer
            | sc::DisplayMode::RubyTextContainer
    )
}

fn is_internal_table_or_ruby(display: sc::DisplayMode) -> bool {
    is_ruby_display(display)
        || matches!(
            display,
            sc::DisplayMode::RubyText
                | sc::DisplayMode::TableRowGroup
                | sc::DisplayMode::TableHeaderGroup
                | sc::DisplayMode::TableFooterGroup
                | sc::DisplayMode::TableRow
                | sc::DisplayMode::TableCell
                | sc::DisplayMode::TableColumn
                | sc::DisplayMode::TableColumnGroup
                | sc::DisplayMode::TableCaption
        )
}

pub fn marker_image_size(doc: &Document, pool: &StylePool, style: StyleId) -> Option<NaturalSize> {
    let ext = pool.get(style).ext;
    let Some(ExtValue::Image(image)) = pool.ext_value(ext, PropertyId::ListStyleImage) else {
        return None;
    };
    match image.as_ref() {
        BgImage::Url(url) => doc.marker_image_size(url),
        BgImage::LinearGradient { .. }
        | BgImage::RadialGradient { .. }
        | BgImage::ConicGradient { .. } => Some(NaturalSize::default()),
        BgImage::Raw(text) if starts_with_ci(text, "image(") => Some(NaturalSize::default()),
        _ => None,
    }
}

fn starts_with_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

pub fn counter_ops_from_computed(pool: &StylePool, style: StyleId) -> Vec<CounterOp> {
    let ext = pool.get(style).ext;
    let ext_value = |prop| pool.ext_value(ext, prop);
    let mut ops = Vec::new();
    for (name, value, reversed) in counter_pairs(ext_value(PropertyId::CounterReset), 0) {
        ops.push(CounterOp::Reset {
            name,
            value,
            reversed,
        });
    }
    for (name, delta, _) in counter_pairs(ext_value(PropertyId::CounterIncrement), 1) {
        ops.push(CounterOp::Increment { name, delta });
    }
    for (name, value, _) in counter_pairs(ext_value(PropertyId::CounterSet), 0) {
        ops.push(CounterOp::Set { name, value });
    }
    ops
}

fn counter_pairs(value: Option<&ExtValue>, default: i32) -> Vec<(String, i32, bool)> {
    let Some(ExtValue::List { items, .. }) = value else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    let mut items = items.iter().peekable();
    while let Some(item) = items.next() {
        let Some((name, reversed)) = counter_name(item) else {
            continue;
        };
        let amount = match items.peek() {
            Some(ExtValue::Integer(value)) => {
                let value = *value;
                items.next();
                value
            }
            _ if reversed => i32::MIN,
            _ => default,
        };
        pairs.push((name.to_owned(), amount, reversed));
    }
    pairs
}

fn counter_name(value: &ExtValue) -> Option<(&str, bool)> {
    match value {
        ExtValue::Ident(name) => Some((name.as_ref(), false)),
        ExtValue::Func {
            name: "reversed",
            args,
        } => match args.as_ref() {
            ExtValue::Ident(name) => Some((name.as_ref(), true)),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListStyle {
    None,
    Text(String),
    Counter(String),
}

pub fn list_style_type(pool: &StylePool, style: StyleId) -> ListStyle {
    let rare = pool.rare_layout(pool.get(style).rare_layout);
    if rare.list_style_name.is_empty() {
        return match rare.list_style_type {
            sc::ListStyleType::None => ListStyle::None,
            other => ListStyle::Counter(other.as_str().to_owned()),
        };
    }
    let text = pool.atom_text(rare.list_style_name);
    if text.starts_with('"') || text.starts_with('\'') {
        return ListStyle::Text(super::text_font::unquote_css_string(text));
    }
    if starts_with_ci(text, "symbols(") {
        return ListStyle::Counter(text.to_owned());
    }
    ListStyle::Counter(unescape_css(text).into_owned())
}

pub fn add_quotes(pool: &StylePool, style: StyleId, chars: &mut FxHashSet<char>) {
    let ext = pool.get(style).ext;
    match pool.ext_value(ext, PropertyId::Quotes) {
        None | Some(ExtValue::Keyword("auto")) => {
            chars.extend("\u{201C}\u{201D}\u{2018}\u{2019}".chars());
        }
        _ => {
            for (open, close) in super::box_inputs::quotes(pool, style) {
                chars.extend(open.chars().chain(close.chars()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        add_quotes, computed_inline_check, counter_ops_from_computed, element_box_style,
        list_style_type, marker_image_size, ListStyle,
    };
    use rustc_hash::FxHashSet;
    use sand::cascade::DocumentStyles;
    use style::counter_style::CounterStyle;
    use wave_dom::{Document, NaturalSize, NodeId};

    fn both(css: &str, body: &str) -> (Document, DocumentStyles, NodeId) {
        let html = format!("<style>{css}</style>{body}");
        let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
        let node = doc
            .query_selector(doc.root(), "#x")
            .expect("selector")
            .expect("node");
        (doc, styles, node)
    }

    #[test]
    fn inline_and_box_style_match_stylo() {
        for (css, body) in [
            ("", "<div id=x>t</div>"),
            ("#x{display:block}", "<span id=x>t</span>"),
            ("", "<input id=x type=checkbox>"),
            ("#x{appearance:none}", "<input id=x type=checkbox>"),
            ("#x{display:ruby-base}", "<div id=x>t</div>"),
            ("#x{display:ruby-base}", "<ruby><div id=x>t</div></ruby>"),
        ] {
            let (doc, styles, node) = both(css, body);
            let el = doc.element(node).expect("element");
            let computed = doc.computed_style(node).expect("stylo");
            let style = styles.style_for(node.index() as usize);
            let expected = crate::box_builder::computed_inline_check(&doc, el, &computed);
            let actual = computed_inline_check(&doc, el, &styles.pool, style);
            assert!(actual == expected, "{css} {body}");
            let expected = crate::box_builder::element_box_style(&doc, node, el, &computed);
            let actual = element_box_style(&doc, node, el, &styles.pool, style);
            let key = |s: &crate::style_extract::BoxStyle| {
                (
                    s.display,
                    s.padding(),
                    s.border,
                    s.flex_direction(),
                    s.align_content(),
                )
            };
            assert_eq!(key(&actual), key(&expected), "{css} {body}");
        }
    }

    #[test]
    fn marker_reads_match_stylo() {
        for css in [
            "",
            "li{list-style-type:none}",
            "li{list-style-type:'>> '}",
            "li{list-style-type:symbols(cyclic 'p' 'q')}",
            "li{quotes:'«' '»'}",
        ] {
            let (doc, styles, node) = both(css, "<ul><li id=x>item</li></ul>");
            let computed = doc.computed_style(node).expect("stylo");
            let style = styles.style_for(node.index() as usize);
            let mut expected = FxHashSet::default();
            crate::marker_chars::add_quotes(computed.get_quotes(), &mut expected);
            let mut actual = FxHashSet::default();
            add_quotes(&styles.pool, style, &mut actual);
            assert_eq!(actual, expected, "{css}");
            let sand = list_style_type(&styles.pool, style);
            match &computed.get_list().list_style_type.0 {
                CounterStyle::None => assert_eq!(sand, ListStyle::None, "{css}"),
                CounterStyle::String(text) => {
                    let expected = ListStyle::Text(text.as_ref().to_owned());
                    assert_eq!(sand, expected, "{css}");
                }
                CounterStyle::Name(name) => {
                    assert_eq!(sand, ListStyle::Counter(name.0.to_string()), "{css}");
                }
                CounterStyle::Symbols { .. } => {
                    let ok = matches!(&sand, ListStyle::Counter(text)
                        if text.starts_with("symbols("));
                    assert!(ok, "{css}: {sand:?}");
                }
            }
        }
    }

    #[test]
    fn marker_image_size_matches_stylo() {
        let mut size = NaturalSize::default();
        size.width = Some(10.0);
        for css in [
            "",
            "li{list-style-image:url(https://a/a.png)}",
            "li{list-style-image:url(https://a/b.png)}",
            "li{list-style-image:linear-gradient(red,red)}",
        ] {
            let (mut doc, styles, node) = both(css, "<ul><li id=x>item</li></ul>");
            assert!(doc.set_marker_image_size("https://a/a.png", size));
            let computed = doc.computed_style(node).expect("stylo");
            let expected = crate::box_builder::marker_image_size(&doc, &computed);
            let style = styles.style_for(node.index() as usize);
            let actual = marker_image_size(&doc, &styles.pool, style);
            assert_eq!(actual, expected, "{css}");
        }
    }

    #[test]
    fn counter_ops_match_stylo() {
        for css in [
            "",
            "div{counter-reset:a}",
            "div{counter-reset:reversed(a)}",
            "div{counter-increment:none}",
        ] {
            let (doc, styles, node) = both(css, "<div id=x>t</div>");
            let computed = doc.computed_style(node).expect("stylo");
            let expected = crate::box_builder::counter_ops_from_computed(&computed);
            let style = styles.style_for(node.index() as usize);
            let actual = counter_ops_from_computed(&styles.pool, style);
            assert_eq!(actual, expected, "{css}");
        }
    }
}
