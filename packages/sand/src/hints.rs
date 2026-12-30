// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Legacy HTML presentational attributes and SVG presentation attributes as declarations.

use crate::cascade::apply::longhand_accepts;
use crate::computed::serialize::{fmt_num, fmt_px};
use crate::computed::shadows_transforms::parse_transform_list;
use crate::dom::{DomView, NamespaceId, NodeId};
use crate::limits::StyleLimits;
use crate::properties::{expand_shorthand, lookup_property, PropertyId, ShorthandId};
use crate::selectors::directionality::own_direction;
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{Token, TokenKind};
use std::cmp::Ordering;
use PropertyId::*;

type Hints = Vec<(PropertyId, String)>;

const MARGIN_X: [PropertyId; 2] = [MarginLeft, MarginRight];
const MARGIN_Y: [PropertyId; 2] = [MarginTop, MarginBottom];
const PADDING_SIDES: [PropertyId; 4] = [PaddingTop, PaddingRight, PaddingBottom, PaddingLeft];
const BORDER_WIDTHS: [PropertyId; 4] = [
    BorderTopWidth,
    BorderRightWidth,
    BorderBottomWidth,
    BorderLeftWidth,
];
const BORDER_STYLES: [PropertyId; 4] = [
    BorderTopStyle,
    BorderRightStyle,
    BorderBottomStyle,
    BorderLeftStyle,
];
const BORDER_COLORS: [PropertyId; 4] = [
    BorderTopColor,
    BorderRightColor,
    BorderBottomColor,
    BorderLeftColor,
];

pub(crate) const PRESENTATIONAL_HINT_ATTRS: &[&str] = &[
    "align",
    "alignment-baseline",
    "background",
    "baseline-shift",
    "bgcolor",
    "border",
    "bordercolor",
    "buffered-rendering",
    "cellpadding",
    "cellspacing",
    "clear",
    "clip",
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "color-rendering",
    "cols",
    "cursor",
    "cx",
    "cy",
    "d",
    "dir",
    "direction",
    "display",
    "dominant-baseline",
    "face",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flood-color",
    "flood-opacity",
    "font-family",
    "font-size",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-weight",
    "frame",
    "frameborder",
    "gradienttransform",
    "height",
    "hidden",
    "hspace",
    "image-rendering",
    "leftmargin",
    "letter-spacing",
    "lighting-color",
    "marginheight",
    "marginwidth",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask",
    "mask-type",
    "noshade",
    "nowrap",
    "opacity",
    "overflow",
    "paint-order",
    "patterntransform",
    "pointer-events",
    "r",
    "rows",
    "rules",
    "rx",
    "ry",
    "shape-rendering",
    "size",
    "start",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text",
    "text-anchor",
    "text-decoration",
    "text-rendering",
    "topmargin",
    "transform",
    "transform-origin",
    "type",
    "unicode-bidi",
    "valign",
    "vector-effect",
    "visibility",
    "vspace",
    "width",
    "word-spacing",
    "wrap",
    "writing-mode",
    "x",
    "y",
];

// SVG presentation attributes, each named after its CSS property.
const SVG_PRESENTATION_ATTRS: &[&str] = &[
    "alignment-baseline",
    "baseline-shift",
    "buffered-rendering",
    "clip",
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "color-rendering",
    "cursor",
    "direction",
    "display",
    "dominant-baseline",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flood-color",
    "flood-opacity",
    "font-family",
    "font-size",
    "font-stretch",
    "font-style",
    "font-weight",
    "image-rendering",
    "letter-spacing",
    "lighting-color",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask-type",
    "opacity",
    "overflow",
    "paint-order",
    "pointer-events",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-rendering",
    "transform",
    "transform-origin",
    "unicode-bidi",
    "vector-effect",
    "visibility",
    "word-spacing",
    "writing-mode",
];

// SVG presentation attributes that are CSS shorthands.
const SVG_SHORTHAND_ATTRS: &[(&str, ShorthandId)] = &[
    ("font-variant", ShorthandId::FontVariant),
    ("mask", ShorthandId::Mask),
    ("overflow", ShorthandId::Overflow),
    ("text-decoration", ShorthandId::TextDecoration),
];

// SVG elements whose `transform` attribute maps to the CSS transform property.
const SVG_TRANSFORM_TAGS: &[&str] = &[
    "a",
    "circle",
    "clippath",
    "defs",
    "ellipse",
    "foreignobject",
    "g",
    "image",
    "line",
    "path",
    "polygon",
    "polyline",
    "rect",
    "svg",
    "switch",
    "symbol",
    "text",
    "use",
];

// Geometry attributes that are CSS properties, per SVG element that owns them.
const SVG_GEOMETRY_ATTRS: &[(&str, &[&str])] = &[
    ("circle", &["cx", "cy", "r"]),
    ("ellipse", &["cx", "cy", "rx", "ry"]),
    ("foreignobject", &["height", "width", "x", "y"]),
    ("image", &["height", "width", "x", "y"]),
    ("mask", &["height", "width", "x", "y"]),
    ("path", &["d"]),
    ("rect", &["height", "rx", "ry", "width", "x", "y"]),
    ("svg", &["height", "width", "x", "y"]),
    ("symbol", &["height", "width", "x", "y"]),
    ("use", &["x", "y"]),
];

// Tags that accept the `align` presentational attribute.
const TABLE_CELL_PARTS: &[&str] = &[
    "tr", "td", "th", "thead", "tbody", "tfoot", "col", "colgroup",
];
const ALIGN_TAGS: &[&str] = &[
    "div", "p", "h1", "h2", "h3", "h4", "h5", "h6", "table", "tr", "td", "th", "thead", "tbody",
    "tfoot", "col", "colgroup", "caption", "hr", "img", "input", "center",
];
const DIMENSION_TAGS: &[&str] = &[
    "table", "td", "th", "img", "iframe", "video", "hr", "col", "colgroup", "embed", "object",
    "marquee",
];
const HEIGHT_EXTRA_TAGS: &[&str] = &["tr", "thead", "tbody", "tfoot"];
const ZERO_REJECT_TAGS: &[&str] = &["table", "td", "th", "tr", "thead", "tbody", "tfoot"];
const RATIO_TAGS: &[&str] = &["img", "video"];
const SPACED_TAGS: &[&str] = &["img", "embed", "object", "input", "marquee"];
const BGCOLOR_TAGS: &[&str] = &[
    "body", "table", "thead", "tbody", "tfoot", "tr", "td", "th", "col", "colgroup", "marquee",
];
const BACKGROUND_TAGS: &[&str] = &[
    "body", "table", "thead", "tbody", "tfoot", "tr", "td", "th", "col", "colgroup",
];
const VALIGN_TAGS: &[&str] = &[
    "tr", "td", "th", "thead", "tbody", "tfoot", "col", "colgroup", "img",
];
const REPLACED_TAGS: &[&str] = &["img", "iframe", "embed", "object"];
const BORDER_TAGS: &[&str] = &["img", "object"];
const RULES_KEYWORDS: &[&str] = &["none", "groups", "rows", "cols", "all"];
const REPLACED_FLOAT: &[&str] = &["left", "right"];
const REPLACED_VALIGN: &[(&str, &str)] = &[
    ("top", "top"),
    ("texttop", "text-top"),
    ("middle", "middle"),
    ("center", "middle"),
    ("absmiddle", "middle"),
    ("abscenter", "middle"),
    ("bottom", "baseline"),
    ("absbottom", "bottom"),
];
const FRAME_SIDES: &[(&str, [bool; 4])] = &[
    ("void", [false; 4]),
    ("above", [true, false, false, false]),
    ("below", [false, false, true, false]),
    ("hsides", [true, false, true, false]),
    ("vsides", [false, true, false, true]),
    ("lhs", [false, false, false, true]),
    ("rhs", [false, true, false, false]),
    ("box", [true; 4]),
    ("border", [true; 4]),
];
const CLEAR_VALUES: &[(&str, &str)] = &[
    ("left", "left"),
    ("right", "right"),
    ("all", "both"),
    ("both", "both"),
];
const LIST_BULLETS: &[&str] = &["disc", "circle", "square", "none"];
const LIST_NUMBERING: &[(&str, &str)] = &[
    ("a", "lower-alpha"),
    ("A", "upper-alpha"),
    ("i", "lower-roman"),
    ("I", "upper-roman"),
    ("1", "decimal"),
];

fn cmp_ci(a: &str, b: &str) -> Ordering {
    a.bytes()
        .map(|b| b.to_ascii_lowercase())
        .cmp(b.bytes().map(|b| b.to_ascii_lowercase()))
}

// Canonical spelling of the first `options` entry matching `value` ignoring ASCII case.
fn ci_pick<'a>(value: &str, options: &[&'a str]) -> Option<&'a str> {
    options
        .iter()
        .copied()
        .find(|option| crate::ascii::eq_ci(value, option))
}

// Descriptor table lookup ignoring ASCII case.
fn ci_lookup<T: Copy>(value: &str, table: &[(&str, T)]) -> Option<T> {
    table
        .iter()
        .find(|(key, _)| crate::ascii::eq_ci(value, key))
        .map(|&(_, out)| out)
}

/// Hash table of the hint attribute names: one plus the index of the name, zero if empty.
static HINT_SLOTS: [u8; 256] = {
    let mut slots = [0u8; 256];
    let mut index = 0;
    while index < PRESENTATIONAL_HINT_ATTRS.len() {
        let mut slot = name_slot(PRESENTATIONAL_HINT_ATTRS[index].as_bytes());
        while slots[slot] != 0 {
            slot = (slot + 1) & 255;
        }
        index += 1;
        slots[slot] = index as u8;
    }
    slots
};

/// The factors leave most slots of common names such as class, id, href and style empty.
const fn name_slot(name: &[u8]) -> usize {
    let first = (name[0] | 0x20) as usize;
    let middle = (name[name.len() / 2] | 0x20) as usize;
    let last = (name[name.len() - 1] | 0x20) as usize;
    (first * 17 + middle * 5 + last * 23 + name.len() * 17) & 255
}

/// Whether `name` is an HTML or SVG presentational hint attribute. Runs for every attribute
/// of the page.
pub fn is_presentational_hint_attr(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut slot = name_slot(name.as_bytes());
    while HINT_SLOTS[slot] != 0 {
        let known = PRESENTATIONAL_HINT_ATTRS[usize::from(HINT_SLOTS[slot]) - 1];
        if known.len() == name.len() && crate::ascii::eq_ci(known, name) {
            return true;
        }
        slot = (slot + 1) & 255;
    }
    false
}

fn contains_ci(table: &[&str], name: &str) -> bool {
    table.binary_search_by(|probe| cmp_ci(probe, name)).is_ok()
}

/// Append the presentational hints declared by `node`'s attributes to `out`.
pub fn collect_presentational_hints_into<D: DomView>(
    dom: &D,
    node: NodeId,
    out: &mut Vec<(PropertyId, String)>,
) {
    if !dom.is_element(node) {
        return;
    }
    let tag = dom.tag_name(node).unwrap_or("");
    let implied = matches!(tag, "td" | "th" | "bdi");
    if !implied && !dom.has_any_attr_matching(node, is_presentational_hint_attr) {
        return;
    }
    match dom.namespace(node) {
        NamespaceId::Html => collect_html_hints(dom, node, out),
        NamespaceId::Svg => collect_svg_hints(dom, node, out),
        _ => {}
    }
}

/// Collect the presentational hints declared by `node`'s attributes.
pub fn collect_presentational_hints<D: DomView>(
    dom: &D,
    node: NodeId,
) -> Vec<(PropertyId, String)> {
    let mut out = Vec::new();
    collect_presentational_hints_into(dom, node, &mut out);
    out
}

fn collect_html_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let tag = dom.tag_name(node).unwrap_or("");
    dimensions(dom, node, tag, out);
    spacing(dom, node, tag, out);
    colors(dom, node, tag, out);
    alignment(dom, node, tag, out);
    hidden_hints(dom, node, tag, out);
    direction(dom, node, tag, out);
    white_space_hints(dom, node, tag, out);
    match tag {
        "table" => table_hints(dom, node, out),
        "td" | "th" => cell_hints(dom, node, out),
        "font" => font_hints(dom, node, out),
        "hr" => rule_hints(dom, node, out),
        "ol" | "ul" | "li" => list_hints(dom, node, tag, out),
        "br" => line_break_hints(dom, node, out),
        "iframe" => iframe_hints(dom, node, out),
        _ => {}
    }
}

#[inline(never)]
fn push_hint(out: &mut Hints, prop: PropertyId, value: &str) {
    out.push((prop, value.to_owned()));
}

#[inline(never)]
fn push_hints(out: &mut Hints, items: &[(PropertyId, &str)]) {
    out.reserve(items.len());
    for &(prop, value) in items {
        out.push((prop, value.to_owned()));
    }
}

#[inline(never)]
fn push_all(out: &mut Hints, props: &[PropertyId], value: &str) {
    out.reserve(props.len());
    for &prop in props {
        out.push((prop, value.to_owned()));
    }
}

fn push_shorthand(shorthand: ShorthandId, raw: &str, out: &mut Hints) {
    let limits = StyleLimits::default();
    let Some(decls) = expand_shorthand(shorthand, raw, &limits) else {
        return;
    };
    out.reserve(decls.len());
    for decl in decls {
        out.push((decl.property, decl.value));
    }
}

fn push_attr<D: DomView>(
    dom: &D,
    node: NodeId,
    out: &mut Hints,
    attr: &str,
    prop: PropertyId,
    validate: fn(&str) -> Option<String>,
) {
    if let Some(value) = dom.attr_value(node, attr).and_then(validate) {
        out.push((prop, value));
    }
}

fn is_image_input<D: DomView>(dom: &D, node: NodeId, tag: &str) -> bool {
    tag == "input"
        && dom
            .attr_value(node, "type")
            .is_some_and(|kind| crate::ascii::eq_ci(kind, "image"))
}

#[inline(never)]
fn dimensions<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    if tag == "canvas" {
        canvas_dimensions(dom, node, out);
        return;
    }
    let image_input = is_image_input(dom, node, tag);
    let supported = image_input || DIMENSION_TAGS.contains(&tag);
    let validate = if ZERO_REJECT_TAGS.contains(&tag) {
        validate_dimension_nonzero
    } else {
        validate_dimension
    };
    if supported {
        push_dimension(dom, node, out, "width", &[Width], validate);
    }
    if tag != "hr" && (supported || HEIGHT_EXTRA_TAGS.contains(&tag)) {
        push_dimension(dom, node, out, "height", &[Height], validate);
    }
    if image_input || RATIO_TAGS.contains(&tag) {
        let width = dom.attr_value(node, "width").and_then(absolute_dimension);
        let height = dom.attr_value(node, "height").and_then(absolute_dimension);
        if let (Some(width), Some(height)) = (width, height) {
            let mut value = String::from("auto ");
            value.push_str(&fmt_num(width));
            value.push('/');
            value.push_str(&fmt_num(height));
            out.push((AspectRatio, value));
        }
    }
}

/// The size attributes of a canvas set its bitmap, so only the ratio is a style.
fn canvas_dimensions<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let parse = |attr: &str| {
        dom.attr_value(node, attr)
            .and_then(parse_html_nonnegative_integer)
    };
    if let (Some(width), Some(height)) = (parse("width"), parse("height")) {
        out.push((AspectRatio, format!("auto {width}/{height}")));
    }
}

/// HTML's dimension rules: a leading number is absolute unless `%` or `*` follows.
fn absolute_dimension(raw: &str) -> Option<f32> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while bytes.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
        i += 1;
    }
    let start = i;
    if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    let value = crate::ascii::parse_css_f32(&raw[start..i])?;
    if matches!(bytes.get(i), Some(b'%' | b'*')) {
        return None;
    }
    (value >= 0.0 && value.is_finite()).then_some(value)
}

fn push_u32(out: &mut String, mut value: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for &b in &buf[i..] {
        out.push(b as char);
    }
}

fn px_u32(value: u32) -> String {
    let mut out = String::new();
    push_u32(&mut out, value);
    out.push_str("px");
    out
}

fn push_dimension<D: DomView>(
    dom: &D,
    node: NodeId,
    out: &mut Hints,
    attr: &str,
    props: &[PropertyId],
    validate: fn(&str) -> Option<String>,
) {
    let Some(value) = dom.attr_value(node, attr).and_then(validate) else {
        return;
    };
    push_all(out, props, &value);
}

fn validate_dimension_nonzero(raw: &str) -> Option<String> {
    let value = validate_dimension(raw)?;
    let number = value
        .strip_suffix("px")
        .or_else(|| value.strip_suffix('%'))?;
    let nonzero = crate::ascii::parse_css_f32(number).is_some_and(|v| v != 0.0);
    nonzero.then_some(value)
}

fn validate_dimension(raw: &str) -> Option<String> {
    let value = raw.trim_ascii();
    let bytes = value.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit)
        || bytes.iter().any(|b| matches!(b, b';' | b'{' | b'}' | b':'))
    {
        return None;
    }
    let mut index = 0;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    if bytes.get(index) == Some(&b'.') {
        let mut end = index + 1;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if end > index + 1 {
            index = end;
        }
    }
    let number = value.get(..index)?;
    let unit = if bytes.get(index) == Some(&b'%') {
        "%"
    } else {
        "px"
    };
    Some([number, unit].concat())
}

#[inline(never)]
fn spacing<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    if SPACED_TAGS.contains(&tag) {
        push_dimension(dom, node, out, "hspace", &MARGIN_X, validate_dimension);
        push_dimension(dom, node, out, "vspace", &MARGIN_Y, validate_dimension);
    }
    if tag == "body" {
        if !dom.has_attr(node, "marginwidth") {
            push_body_margin(dom, node, out, "leftmargin", &MARGIN_X);
        }
        push_body_margin(dom, node, out, "marginwidth", &MARGIN_X);
        if !dom.has_attr(node, "marginheight") {
            push_body_margin(dom, node, out, "topmargin", &MARGIN_Y);
        }
        push_body_margin(dom, node, out, "marginheight", &MARGIN_Y);
    }
    if is_image_input(dom, node, tag) || BORDER_TAGS.contains(&tag) {
        if let Some(raw) = dom.attr_value(node, "border") {
            let width = parse_html_nonnegative_integer(raw).unwrap_or(0);
            let value = px_u32(width);
            push_all(out, &BORDER_WIDTHS, &value);
            push_all(out, &BORDER_STYLES, "solid");
        }
    }
}

fn push_body_margin<D: DomView>(
    dom: &D,
    node: NodeId,
    out: &mut Hints,
    attr: &str,
    props: &[PropertyId],
) {
    if let Some(value) = dom
        .attr_value(node, attr)
        .and_then(parse_html_nonnegative_integer)
    {
        push_all(out, props, &px_u32(value));
    }
}

#[inline(never)]
fn colors<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    if BGCOLOR_TAGS.contains(&tag) {
        push_attr(dom, node, out, "bgcolor", BackgroundColor, validate_color);
    }
    if BACKGROUND_TAGS.contains(&tag) {
        push_attr(
            dom,
            node,
            out,
            "background",
            BackgroundImage,
            validate_background_image,
        );
    }
    if tag == "body" {
        push_attr(dom, node, out, "text", Color, validate_color);
    }
}

fn validate_background_image(raw: &str) -> Option<String> {
    let value = raw.trim_ascii();
    if value.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(value.len() + 7);
    out.push_str("url(\"");
    for ch in value.chars().filter(|ch| !ch.is_control()) {
        if matches!(ch, '"' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push_str("\")");
    Some(out)
}

/// The HTML presentational colour validation, exposed for the wave-dom twin.
pub fn validate_html_color(raw: &str) -> Option<String> {
    validate_color(raw)
}

fn validate_color(raw: &str) -> Option<String> {
    let value = raw.trim_ascii();
    if value.is_empty() {
        return None;
    }
    if crate::ascii::eq_ci(value, "transparent") {
        return None;
    }
    let hashed = value.strip_prefix('#');
    let digits = hashed.unwrap_or(value);
    let hex_len = digits.len() == 6 || (hashed.is_some() && digits.len() == 3);
    if hex_len && digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = String::with_capacity(digits.len() + 1);
        out.push('#');
        out.extend(digits.bytes().map(|b| b.to_ascii_lowercase() as char));
        return Some(out);
    }
    let named = !value.is_empty()
        && value.bytes().all(|b| b.is_ascii_alphabetic())
        && !crate::ascii::eq_ci(value, "currentcolor");
    if named {
        let eval = crate::values::calc::EvalContext::default();
        let limits = crate::limits::StyleLimits::default();
        if crate::values::color::parse_specified_color(value, false, &eval, &limits).is_some() {
            return Some(value.to_ascii_lowercase());
        }
    }
    Some(legacy_color(value))
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// HTML's rules for parsing a legacy color value, returned as `#rrggbb`.
fn legacy_color(value: &str) -> String {
    let mut expanded = String::with_capacity(value.len());
    for ch in value.chars() {
        if u32::from(ch) > 0xFFFF {
            expanded.push_str("00");
        } else {
            expanded.push(ch);
        }
    }
    let end = expanded
        .char_indices()
        .nth(128)
        .map_or(expanded.len(), |(index, _)| index);
    let mut chars = expanded[..end].chars().peekable();
    if chars.peek() == Some(&'#') {
        chars.next();
    }
    let mut digits = String::with_capacity(132);
    for ch in chars {
        if ch.is_ascii_hexdigit() {
            digits.push(ch.to_ascii_lowercase());
        } else {
            digits.push('0');
        }
    }
    while !digits.len().is_multiple_of(3) {
        digits.push('0');
    }
    let length = digits.len() / 3;
    let bytes = digits.as_bytes();
    let mut start = length.saturating_sub(8);
    let mut width = length.min(8);
    while width > 2 && (0..3).all(|part| bytes[part * length + start] == b'0') {
        start += 1;
        width -= 1;
    }
    let take = width.min(2);
    let mut out = String::with_capacity(7);
    out.push('#');
    for part in 0..3 {
        let base = part * length + start;
        let mut value = 0u8;
        for &byte in &bytes[base..base + take] {
            value = value * 16 + hex_digit(byte);
        }
        out.push(HEX_DIGITS[(value >> 4) as usize] as char);
        out.push(HEX_DIGITS[(value & 0x0f) as usize] as char);
    }
    out
}

fn hex_digit(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    }
}

#[inline(never)]
fn alignment<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    if VALIGN_TAGS.contains(&tag) {
        let keywords = ["top", "middle", "bottom", "baseline"];
        if let Some(value) = dom
            .attr_value(node, "valign")
            .and_then(|raw| ci_pick(raw.trim_ascii(), &keywords))
        {
            push_vertical_align(out, value);
        }
    }
    let replaced = is_image_input(dom, node, tag) || REPLACED_TAGS.contains(&tag);
    if !replaced && !ALIGN_TAGS.contains(&tag) {
        return;
    }
    let Some(raw) = dom.attr_value(node, "align") else {
        return;
    };
    if replaced {
        push_replaced_align(raw, out);
        return;
    }
    let align = raw.trim_ascii().to_ascii_lowercase();
    match (tag, align.as_str()) {
        ("table", side @ ("left" | "right")) => push_hint(out, Float, side),
        ("table", "center") => push_all(out, &MARGIN_X, "auto"),
        ("table", _) => {}
        ("caption", side @ ("top" | "bottom")) => push_hint(out, CaptionSide, side),
        ("caption", _) => {}
        ("hr", "left") => push_margin_x(out, "0", "auto"),
        ("hr", "right") => push_margin_x(out, "auto", "0"),
        ("hr", "center") => push_all(out, &MARGIN_X, "auto"),
        ("hr", _) => {}
        _ => push_text_align(out, tag, &align),
    }
}

fn push_text_align(out: &mut Hints, tag: &str, align: &str) {
    let blocks = matches!(tag, "p" | "div") || TABLE_CELL_PARTS.contains(&tag);
    let value = match (align, blocks) {
        ("left", true) => "-webkit-left",
        ("right", true) => "-webkit-right",
        ("center" | "middle", true) => "-webkit-center",
        ("left", false) => "left",
        ("right", false) => "right",
        ("center" | "middle", false) | ("absmiddle", true) => "center",
        ("justify", _) => "justify",
        _ => return,
    };
    push_hint(out, TextAlign, value);
}

fn push_margin_x(out: &mut Hints, left: &str, right: &str) {
    push_hints(out, &[(MarginLeft, left), (MarginRight, right)]);
}

fn push_vertical_align(out: &mut Hints, value: &str) {
    push_hint(out, VerticalAlign, value);
}

fn push_replaced_align(raw: &str, out: &mut Hints) {
    let value = raw.trim_ascii();
    if let Some(side) = ci_pick(value, REPLACED_FLOAT) {
        push_hint(out, Float, side);
        push_vertical_align(out, "top");
        return;
    }
    if let Some(mapped) = ci_lookup(value, REPLACED_VALIGN) {
        push_vertical_align(out, mapped);
    }
}

fn hidden_hints<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let Some(raw) = dom.attr_value(node, "hidden") else {
        return;
    };
    if tag == "embed" {
        push_all(out, &[Width, Height], "0px");
    } else if crate::ascii::eq_ci(raw.trim_ascii(), "until-found") {
        push_hint(out, ContentVisibility, "hidden");
    } else {
        push_hint(out, Display, "none");
    }
}

fn direction<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let own = own_direction(dom, node);
    if let Some(rtl) = own {
        push_hint(out, Direction, if rtl { "rtl" } else { "ltr" });
    }
    let Some(value) = dom.attr_value(node, "dir") else {
        return;
    };
    if crate::ascii::eq_ci(value, "auto") {
        if matches!(tag, "bdo" | "textarea" | "pre") {
            return;
        }
        let plaintext = tag == "input"
            && dom.attr_value(node, "type").is_some_and(|kind| {
                crate::ascii::eq_ci_any(kind, &["search", "tel", "url", "email"])
            });
        let bidi = if plaintext { "plaintext" } else { "isolate" };
        push_hint(out, UnicodeBidi, bidi);
        return;
    }
    if own.is_none() && tag == "body" {
        push_hint(out, Direction, "ltr");
    }
}

#[inline(never)]
fn table_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let border = dom.attr_value(node, "border");
    let width = border.map(parse_border_width).unwrap_or(0);
    if width > 0 {
        let value = px_u32(width);
        push_all(out, &BORDER_WIDTHS, &value);
        push_all(out, &BORDER_STYLES, "outset");
    }
    if let Some(color) = dom.attr_value(node, "bordercolor").and_then(validate_color) {
        push_all(out, &BORDER_STYLES, "solid");
        push_all(out, &BORDER_COLORS, &color);
    }
    let framed = dom
        .attr_value(node, "frame")
        .is_some_and(|value| push_frame(out, value));
    if is_rules_keyword_attr(dom, node) {
        push_hint(out, BorderCollapse, "collapse");
        if !framed && border.is_none() {
            push_all(out, &BORDER_STYLES, "hidden");
        }
    }
    if let Some(value) = dom
        .attr_value(node, "cellspacing")
        .and_then(validate_cellspacing)
    {
        push_all(out, &[BorderSpacing], &value);
    }
}

fn push_frame(out: &mut Hints, raw: &str) -> bool {
    let Some(sides) = ci_lookup(raw.trim_ascii(), FRAME_SIDES) else {
        return false;
    };
    push_all(out, &BORDER_WIDTHS, "1px");
    for (&prop, shown) in BORDER_STYLES.iter().zip(sides) {
        let style = if shown { "solid" } else { "hidden" };
        push_hint(out, prop, style);
    }
    true
}

fn is_rules_keyword_attr<D: DomView>(dom: &D, node: NodeId) -> bool {
    dom.attr_value(node, "rules")
        .is_some_and(|value| crate::ascii::eq_ci_any(value, RULES_KEYWORDS))
}

fn parse_border_width(raw: &str) -> u32 {
    parse_html_nonnegative_integer(raw).unwrap_or(1)
}

fn validate_cellspacing(raw: &str) -> Option<String> {
    validate_dimension(raw).filter(|value| !value.ends_with('%'))
}

fn push_white_space(out: &mut Hints, collapse: &str, mode: &str) {
    push_hints(out, &[(WhiteSpaceCollapse, collapse), (TextWrapMode, mode)]);
}

fn cell_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    if dom.has_attr(node, "nowrap") {
        push_white_space(out, "collapse", "nowrap");
    }
    if let Some(padding) = table_cellpadding(dom, node).and_then(validate_dimension) {
        push_all(out, &PADDING_SIDES, &padding);
    }
}

pub(crate) fn table_cellpadding<D: DomView>(dom: &D, node: NodeId) -> Option<&str> {
    let mut current = dom.parent_in_tree(node);
    while let Some(id) = current {
        let is_table = dom.namespace(id) == NamespaceId::Html
            && dom
                .tag_name(id)
                .is_some_and(|tag| crate::ascii::eq_ci(tag, "table"));
        if is_table {
            return dom.attr_value(id, "cellpadding");
        }
        current = dom.parent_in_tree(id);
    }
    None
}

#[inline(never)]
fn font_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    push_attr(dom, node, out, "color", Color, validate_color);
    push_attr(dom, node, out, "face", FontFamily, validate_font_family);
    if let Some(size) = dom.attr_value(node, "size").and_then(font_size) {
        push_hint(out, FontSize, size);
    }
}

fn validate_font_family(raw: &str) -> Option<String> {
    let value = raw.trim_ascii();
    let limits = StyleLimits::default();
    longhand_accepts(FontFamily, value, &limits).then(|| value.to_owned())
}

fn font_size(raw: &str) -> Option<&'static str> {
    const SIZES: [&str; 7] = ["10px", "13px", "16px", "18px", "24px", "32px", "48px"];
    const DEFAULT: i64 = 3;
    let value = raw.trim_ascii();
    let digits = value.trim_start_matches(['+', '-']);
    let starts_digit = digits.as_bytes().first().is_some_and(u8::is_ascii_digit);
    if value.len() - digits.len() > 1 || !starts_digit {
        return None;
    }
    let number = i64::from(parse_leading_integer(digits));
    let size = match value.as_bytes().first().copied() {
        Some(b'+') => DEFAULT + number,
        Some(b'-') => DEFAULT - number,
        _ => number,
    };
    SIZES.get((size.clamp(1, 7) - 1) as usize).copied()
}

#[inline(never)]
fn rule_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let color = dom
        .attr_value(node, "color")
        .and_then(validate_color)
        .or_else(|| dom.has_attr(node, "noshade").then(|| "gray".to_owned()));
    if let Some(color) = color {
        push_all(out, &BORDER_STYLES, "solid");
        push_all(out, &BORDER_COLORS, &color);
        out.push((BackgroundColor, color));
    }
    if let Some(size) = dom.attr_value(node, "size").map(parse_string_to_int_loose) {
        if size <= 1 {
            push_hint(out, BorderBottomWidth, "0px");
        } else {
            out.push((Height, px_u32(size - 2)));
        }
    }
}

#[inline(never)]
fn line_break_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let Some(raw) = dom.attr_value(node, "clear") else {
        return;
    };
    if let Some(side) = ci_lookup(raw.trim_ascii(), CLEAR_VALUES) {
        push_hint(out, Clear, side);
    }
}

#[inline(never)]
fn list_hints<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let Some(kind) = dom.attr_value(node, "type") else {
        return;
    };
    let numbering = LIST_NUMBERING
        .iter()
        .find(|(key, _)| *key == kind)
        .map(|&(_, style)| style);
    let bullet = ci_pick(kind, LIST_BULLETS);
    let style = match tag {
        "ol" => numbering,
        "ul" => bullet,
        _ => numbering.or(bullet),
    };
    if let Some(style) = style {
        push_hint(out, ListStyleType, style);
    }
}

fn iframe_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let zero = dom
        .attr_value(node, "frameborder")
        .is_some_and(|value| parse_leading_integer(value) == 0);
    if zero {
        push_all(out, &BORDER_WIDTHS, "0px");
    }
}

#[inline(never)]
fn white_space_hints<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let (collapse, mode) = match tag {
        "pre" if dom.has_attr(node, "wrap") => ("preserve", "wrap"),
        "textarea"
            if dom
                .attr_value(node, "wrap")
                .is_some_and(|value| crate::ascii::eq_ci(value, "off")) =>
        {
            ("preserve", "nowrap")
        }
        _ => return,
    };
    push_white_space(out, collapse, mode);
}

#[inline(never)]
fn collect_svg_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let tag = dom.tag_name(node).unwrap_or("");
    let geometry = ci_lookup(tag, SVG_GEOMETRY_ATTRS).unwrap_or(&[]);
    dom.for_each_attr_name(node, |name| {
        if !is_presentational_hint_attr(name) {
            return;
        }
        let Some(raw) = dom.attr_value(node, name) else {
            return;
        };
        if let Some(&(_, shorthand)) = SVG_SHORTHAND_ATTRS
            .iter()
            .find(|(attr, _)| crate::ascii::eq_ci(name, attr))
        {
            push_shorthand(shorthand, raw, out);
            return;
        }
        if crate::ascii::eq_ci(name, "gradienttransform") {
            if ci_pick(tag, &["lineargradient", "radialgradient"]).is_some() {
                push_svg_transform(raw, out);
            }
            return;
        }
        if crate::ascii::eq_ci(name, "patterntransform") {
            if crate::ascii::eq_ci(tag, "pattern") {
                push_svg_transform(raw, out);
            }
            return;
        }
        if crate::ascii::eq_ci(name, "transform") {
            if SVG_TRANSFORM_TAGS
                .iter()
                .any(|supported| crate::ascii::eq_ci(tag, supported))
            {
                push_svg_transform(raw, out);
            }
            return;
        }
        let Some(prop) = svg_attr_property(name, geometry) else {
            return;
        };
        let Some(value) = svg_attr_value(prop, raw) else {
            return;
        };
        out.push((prop, value));
    });
}

fn push_svg_transform(raw: &str, out: &mut Hints) {
    if let Some(value) = svg_transform_value(raw) {
        out.push((Transform, value));
    }
}

/// Convert an SVG transform attribute value into a CSS transform list.
fn svg_transform_value(raw: &str) -> Option<String> {
    if raw.contains("/*") {
        return None;
    }
    let limits = StyleLimits::default();
    let out = with_tokens(raw, &limits, |tokens| svg_transform_tokens(raw, tokens))?;
    parse_transform_list(&out, &crate::values::calc::EvalContext::default(), &limits)?;
    Some(out)
}

fn svg_transform_tokens(raw: &str, tokens: &[Token]) -> Option<String> {
    let mut out = String::new();
    let mut first = true;
    let mut after_comma = false;
    let mut i = 0;
    while let Some(&token) = tokens.get(i) {
        i += 1;
        let name = match token.kind {
            TokenKind::Whitespace => continue,
            TokenKind::Eof => break,
            TokenKind::Comma => {
                if first || after_comma {
                    return None;
                }
                after_comma = true;
                continue;
            }
            TokenKind::Function => token.span.slice(raw).strip_suffix('(')?,
            TokenKind::Ident => {
                while matches!(
                    tokens.get(i).map(|token| token.kind),
                    Some(TokenKind::Whitespace)
                ) {
                    i += 1;
                }
                if tokens.get(i).map(|token| token.kind) != Some(TokenKind::LParen) {
                    return None;
                }
                i += 1;
                token.span.slice(raw)
            }
            _ => return None,
        };
        if !name.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            return None;
        }
        let numbers = svg_numbers(raw, tokens, &mut i)?;
        let text = svg_transform_function(name, &numbers)?;
        if !first {
            out.push(' ');
        }
        out.push_str(&text);
        first = false;
        after_comma = false;
    }
    if first || after_comma {
        return None;
    }
    Some(out)
}

fn svg_numbers(raw: &str, tokens: &[Token], i: &mut usize) -> Option<Vec<f32>> {
    let mut out = Vec::new();
    let mut after_comma = false;
    loop {
        let token = *tokens.get(*i)?;
        *i += 1;
        match token.kind {
            TokenKind::Whitespace => {}
            TokenKind::Comma => {
                if out.is_empty() || after_comma {
                    return None;
                }
                after_comma = true;
            }
            TokenKind::Number { .. } => {
                let value = crate::ascii::parse_css_f32(token.span.slice(raw))?;
                if !value.is_finite() {
                    return None;
                }
                out.push(value);
                after_comma = false;
            }
            TokenKind::RParen if !after_comma => return Some(out),
            _ => return None,
        }
    }
}

fn svg_list(numbers: &[f32], suffix: &str) -> String {
    let mut out = String::new();
    for (index, number) in numbers.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(&fmt_num(*number));
        out.push_str(suffix);
    }
    out
}

fn svg_transform_function(name: &str, numbers: &[f32]) -> Option<String> {
    Some(match name {
        "matrix" => format!("matrix({})", svg_list(numbers, "")),
        "translate" => format!("translate({})", svg_list(numbers, "px")),
        "scale" => format!("scale({})", svg_list(numbers, "")),
        "rotate" if numbers.len() == 3 => {
            let (angle, cx, cy) = (numbers[0], numbers[1], numbers[2]);
            if cx == 0.0 && cy == 0.0 {
                return Some(format!("rotate({}deg)", fmt_num(angle)));
            }
            format!(
                "translate({}, {}) rotate({}deg) translate({}, {})",
                fmt_px(cx),
                fmt_px(cy),
                fmt_num(angle),
                fmt_px(-cx),
                fmt_px(-cy)
            )
        }
        "rotate" => format!("rotate({})", svg_list(numbers, "deg")),
        "skewX" => format!("skewX({})", svg_list(numbers, "deg")),
        "skewY" => format!("skewY({})", svg_list(numbers, "deg")),
        _ => return None,
    })
}

fn svg_attr_property(name: &str, geometry: &[&str]) -> Option<PropertyId> {
    let presentation = contains_ci(SVG_PRESENTATION_ATTRS, name);
    let owned = geometry.iter().any(|attr| crate::ascii::eq_ci(name, attr));
    if !presentation && !owned {
        return None;
    }
    lookup_property(name)
}

/// SVG attribute mode accepts unitless lengths, which are user units (pixels).
fn svg_attr_value(prop: PropertyId, raw: &str) -> Option<String> {
    let value = raw.trim_ascii();
    if !takes_svg_length(prop) {
        return Some(value.to_owned());
    }
    Some(match crate::ascii::parse_css_f32(value) {
        Some(number) => fmt_px(number),
        None => value.to_owned(),
    })
}

fn takes_svg_length(prop: PropertyId) -> bool {
    matches!(
        prop,
        X | Y
            | Cx
            | Cy
            | R
            | Rx
            | Ry
            | Width
            | Height
            | FontSize
            | LetterSpacing
            | WordSpacing
            | BaselineShift
            | TransformOrigin
            | StrokeWidth
            | StrokeDashoffset
    )
}

fn parse_leading_integer(raw: &str) -> u32 {
    let value = raw.trim_ascii_start();
    let end = value
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(value.len());
    value[..end].parse().unwrap_or(0)
}

fn parse_html_integer(raw: &str) -> Option<(u64, bool)> {
    let value = raw.trim_ascii_start();
    let (negative, digits) = match value.as_bytes().first() {
        Some(b'-') => (true, &value[1..]),
        Some(b'+') => (false, &value[1..]),
        _ => (false, value),
    };
    let end = digits
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 {
        return None;
    }
    let mut number: u64 = 0;
    for &byte in &digits.as_bytes()[..end] {
        number = number
            .saturating_mul(10)
            .saturating_add(u64::from(byte - b'0'));
    }
    Some((number, negative))
}

fn parse_html_nonnegative_integer(raw: &str) -> Option<u32> {
    let (value, negative) = parse_html_integer(raw)?;
    (!negative && value <= u64::from(u32::MAX)).then_some(value as u32)
}

fn parse_string_to_int_loose(raw: &str) -> u32 {
    if raw.is_empty() {
        return 1;
    }
    match parse_html_integer(raw) {
        Some((value, false)) => value.min(65535) as u32,
        _ => 0,
    }
}
#[cfg(test)]
mod tests;
