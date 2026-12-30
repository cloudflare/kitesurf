// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Marker, counter and inline-classification reads from a Sand computed style.

use rustc_hash::FxHashSet;
use sand::cascade::DocumentStyles;
use sand::computed::{self as sc, bg_filters::BgImage, StyleId, StylePool};
use sand::properties::{ext::ExtValue, PropertyId};
use sand::selectors::PseudoElement;
use sand::syntax::unescape_css;
use wave_dom::element::NamespaceId;
use wave_dom::{element::ElementData, Document, NaturalSize, NodeId};

use super::box_style;
use super::box_inputs::pseudo_style as pseudo_style_id;
use super::counter_styles::{parse_counter_style_ref, CounterStyleRef, SandAuthorCounterStyles};
use crate::box_builder::markers::marker_style_from_box;
use crate::box_builder::{default_display_for_element, is_replaced_tag, InlineCheck};
use crate::counters::{CounterOp, MarkerStyle};
use crate::style_extract::{BorderCollapse, BoxStyle, DisplayMode, LengthPct, ListStyleType};

pub fn computed_inline_check(
    doc: &Document,
    el: &ElementData,
    pool: &StylePool,
    style: StyleId,
) -> InlineCheck {
    let b = pool.get(style);
    let display = b.display;
    if display == sc::DisplayMode::None || crate::box_builder::hides_no_box(doc, el) {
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

/// Whether an inline box has a filter or backdrop filter, even one that changes no pixels.
pub fn is_filtered_inline(pool: &StylePool, style: StyleId) -> bool {
    let b = pool.get(style);
    let effects = pool.effects(pool.paint(b.paint).effects);
    let filtered = !effects.filters.is_empty()
        || !super::is_none(pool.ext_value(b.ext, PropertyId::BackdropFilter));
    filtered && box_style(pool, style, None).display.is_inline_element()
}

/// Whether an inline box is positioned relatively.
pub fn is_relative_inline(pool: &StylePool, style: StyleId) -> bool {
    pool.get(style).position == sc::PositionKind::Relative
        && box_style(pool, style, None).display.is_inline_element()
}

pub fn element_box_style(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    pool: &StylePool,
    style: StyleId,
    fonts: Option<&wave_text::fonts::FontRegistry>,
) -> BoxStyle {
    let b = pool.get(style);
    let mut out = box_style(pool, style, fonts);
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
    match style_quotes(pool, style) {
        Quotes::Auto => chars.extend("\u{201C}\u{201D}\u{2018}\u{2019}".chars()),
        Quotes::QuoteList(pairs) => {
            for (open, close) in pairs {
                chars.extend(open.chars().chain(close.chars()));
            }
        }
    }
}

/// The `quotes` property: `auto` is not the same as an empty list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Quotes {
    Auto,
    QuoteList(Vec<(String, String)>),
}

pub fn style_quotes(pool: &StylePool, style: StyleId) -> Quotes {
    let ext = pool.get(style).ext;
    match pool.ext_value(ext, PropertyId::Quotes) {
        None | Some(ExtValue::Keyword("auto")) => Quotes::Auto,
        Some(ExtValue::Keyword("none")) => Quotes::QuoteList(Vec::new()),
        _ => Quotes::QuoteList(super::box_inputs::quotes(pool, style)),
    }
}

pub fn element_quotes(styles: &DocumentStyles, pool: &StylePool, node: NodeId) -> Quotes {
    style_quotes(pool, styles.style_for(node.index() as usize))
}

pub fn pseudo_quotes(
    styles: &DocumentStyles,
    pool: &StylePool,
    node: NodeId,
    pseudo: PseudoElement,
) -> Quotes {
    if matches!(
        pseudo,
        PseudoElement::Before | PseudoElement::After | PseudoElement::Marker
    ) {
        if let Some(style) = styles.pseudo_style_for(node.index() as usize, pseudo) {
            return style_quotes(pool, style);
        }
    }
    element_quotes(styles, pool, node)
}

pub fn pseudo_style(
    styles: &DocumentStyles,
    pool: &StylePool,
    node: NodeId,
    pseudo: PseudoElement,
) -> Option<BoxStyle> {
    let style = pseudo_style_id(styles, node, pseudo)?;
    Some(box_style(pool, style, None))
}

pub fn pseudo_counter_ops(
    styles: &DocumentStyles,
    pool: &StylePool,
    node: NodeId,
    pseudo: PseudoElement,
) -> Vec<CounterOp> {
    match pseudo_style_id(styles, node, pseudo) {
        Some(style) => counter_ops_from_computed(pool, style),
        None => Vec::new(),
    }
}

/// A MathML element whose display keeps the MathML inside value lays out only MathML children.
pub fn is_math_container(
    doc: &Document,
    styles: &DocumentStyles,
    pool: &StylePool,
    node: NodeId,
) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    if el.ns() != NamespaceId::MathMl
        || matches!(&**doc.tag_name(el), "mi" | "mn" | "mo" | "ms" | "mtext")
    {
        return false;
    }
    let display = pool.get(styles.style_for(node.index() as usize)).display;
    display == sc::DisplayMode::Inline
        || matches!(display, sc::DisplayMode::Math | sc::DisplayMode::BlockMath)
}

#[allow(dead_code)]
pub(crate) fn marker_style_from_computed(
    pool: &StylePool,
    style: StyleId,
    scope: NodeId,
    author: &mut SandAuthorCounterStyles<'_>,
) -> MarkerStyle {
    match list_style_type(pool, style) {
        ListStyle::None => MarkerStyle::None,
        ListStyle::Text(text) => MarkerStyle::Text(text),
        ListStyle::Counter(text) => {
            let value = parse_counter_style_ref(&text);
            match (author.find(&value, scope), &value) {
                (Some(style), _) => MarkerStyle::Author(style),
                (None, CounterStyleRef::Name(name)) => MarkerStyle::from_name(name),
                (None, CounterStyleRef::Symbols { .. }) => MarkerStyle::None,
            }
        }
    }
}

#[allow(clippy::too_many_arguments, dead_code)]
pub(crate) fn marker_style_for(
    styles: &DocumentStyles,
    pool: &StylePool,
    node: NodeId,
    pseudo: Option<PseudoElement>,
    scope: NodeId,
    fallback: ListStyleType,
    author: &mut SandAuthorCounterStyles<'_>,
) -> MarkerStyle {
    let style = match pseudo {
        Some(pseudo) => styles.pseudo_style_for(node.index() as usize, pseudo),
        None => Some(styles.style_for(node.index() as usize)),
    };
    let Some(style) = style else {
        return marker_style_from_box(fallback);
    };
    marker_style_from_computed(pool, style, scope, author)
}

#[cfg(test)]
mod tests;
