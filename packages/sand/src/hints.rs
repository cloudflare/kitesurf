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
const BODY_MARGINS: [(&str, &[PropertyId]); 4] = [
    ("marginwidth", &MARGIN_X),
    ("marginheight", &MARGIN_Y),
    ("leftmargin", &MARGIN_X),
    ("topmargin", &MARGIN_Y),
];

// Sorted case-insensitively so the binary search stays O(log n).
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
const ALIGN_TAGS: &[&str] = &[
    "div", "p", "h1", "h2", "h3", "h4", "h5", "h6", "table", "tr", "td", "th", "thead", "tbody",
    "tfoot", "col", "colgroup", "caption", "hr", "img", "center",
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
const ALIGN_OPTIONS: &[&str] = &[
    "left",
    "right",
    "center",
    "middle",
    "top",
    "bottom",
    "absmiddle",
    "justify",
];
const ALIGN_TEXT: &[(&str, &str)] = &[
    ("left", "-webkit-left"),
    ("right", "-webkit-right"),
    ("center", "-webkit-center"),
    ("middle", "-webkit-center"),
    ("absmiddle", "-webkit-center"),
    ("justify", "justify"),
];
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

/// Whether `name_lower` is an HTML or SVG presentational hint attribute.
pub fn is_presentational_hint_attr(name_lower: &str) -> bool {
    may_be_hint_attr(name_lower) && contains_ci(PRESENTATIONAL_HINT_ATTRS, name_lower)
}

fn contains_ci(table: &[&str], name: &str) -> bool {
    table.binary_search_by(|probe| cmp_ci(probe, name)).is_ok()
}

/// Bit masks of the hint attribute name lengths, indexed by `name_slot`.
static HINT_NAME_LENS: [u32; 64] = {
    let mut lens = [0; 64];
    let mut index = 0;
    while index < PRESENTATIONAL_HINT_ATTRS.len() {
        let name = PRESENTATIONAL_HINT_ATTRS[index].as_bytes();
        lens[name_slot(name[0], name[name.len() - 1])] |= 1 << name.len();
        index += 1;
    }
    lens
};

/// The factor keeps common names such as class, id, href and style out of the used slots.
const fn name_slot(first: u8, last: u8) -> usize {
    ((first | 0x20).wrapping_mul(27) ^ (last | 0x20)) as usize & 63
}

/// Runs for every attribute of the page, so most names must fail on one table lookup.
fn may_be_hint_attr(name: &str) -> bool {
    let bytes = name.as_bytes();
    let (Some(&first), Some(&last)) = (bytes.first(), bytes.last()) else {
        return false;
    };
    let lens = HINT_NAME_LENS[name_slot(first, last)];
    bytes.len() < 32 && lens >> bytes.len() & 1 != 0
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
    let cell = matches!(tag, "td" | "th");
    if !cell && !dom.has_any_attr_matching(node, is_presentational_hint_attr) {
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

fn canvas_dimensions<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let parse = |attr: &str| {
        dom.attr_value(node, attr)
            .and_then(parse_html_nonnegative_integer)
    };
    let width = parse("width");
    let height = parse("height");
    if let Some(width) = width {
        push_hint(out, Width, &px_u32(width));
    }
    if let Some(height) = height {
        push_hint(out, Height, &px_u32(height));
    }
    if let (Some(width), Some(height)) = (width, height) {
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
    let digit = bytes.first().is_some_and(u8::is_ascii_digit);
    if !digit || bytes.iter().any(|b| matches!(b, b';' | b'{' | b'}' | b':')) {
        return None;
    }
    let end = value
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(value.len());
    let number = value.get(..end)?;
    // Digit-and-dot text starting with a digit is a valid f32 iff it holds one dot.
    if number.bytes().filter(|byte| *byte == b'.').count() > 1 {
        return None;
    }
    let unit = if value.get(end..) == Some("%") {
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
        for &(attr, props) in &BODY_MARGINS {
            if let Some(value) = dom
                .attr_value(node, attr)
                .and_then(parse_html_nonnegative_integer)
            {
                push_all(out, props, &px_u32(value));
            }
        }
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
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    (!value.is_empty()).then(|| format!("url(\"{escaped}\")"))
}

fn validate_color(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let value = raw.trim_ascii();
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
        if let Some(raw) = dom.attr_value(node, "valign") {
            let value = raw.trim_ascii();
            if longhand_accepts(VerticalAlign, value, &StyleLimits::default()) {
                push_vertical_align(out, value);
            }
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
    let align = ci_pick(raw.trim_ascii(), ALIGN_OPTIONS);
    match (tag, align) {
        ("table", Some(side @ ("left" | "right"))) => push_hint(out, Float, side),
        ("table", Some("center" | "middle")) | ("hr", Some("center" | "middle")) => {
            push_all(out, &MARGIN_X, "auto")
        }
        ("caption", Some(side @ ("top" | "bottom"))) => push_hint(out, CaptionSide, side),
        ("hr", Some("left")) => push_margin_x(out, "0", "auto"),
        ("hr", Some("right")) => push_margin_x(out, "auto", "0"),
        (_, Some(side)) => {
            if let Some(value) = ci_lookup(side, ALIGN_TEXT) {
                push_hint(out, TextAlign, value);
            }
        }
        (_, None) => {}
    }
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
    let Some(raw) = dom.attr_value(node, "dir") else {
        return;
    };
    let value = raw.trim_ascii();
    if let Some(value) = ci_pick(value, &["ltr", "rtl"]) {
        push_hint(out, Direction, value);
        return;
    }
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
    if tag == "body" {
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
    let framed = dom.attr_value(node, "frame");
    let framed = framed.is_some_and(|value| push_frame(out, value));
    if is_rules_keyword_attr(dom, node) {
        push_hint(out, BorderCollapse, "collapse");
        if !framed && width == 0 {
            push_all(out, &BORDER_STYLES, "hidden");
        }
    }
    if let Some(raw) = dom
        .attr_value(node, "bordercolor")
        .filter(|raw| !raw.is_empty())
    {
        if width > 0 && !framed {
            push_all(out, &BORDER_STYLES, "solid");
        }
        if let Some(color) = validate_color(raw) {
            push_all(out, &BORDER_COLORS, &color);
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
    let Some(raw) = table_cellpadding(dom, node) else {
        return;
    };
    let padding = px_u32(parse_string_to_int_loose(raw));
    push_all(out, &PADDING_SIDES, &padding);
}

const CELLPADDING_WALK_STEPS: usize = 8;

fn table_cellpadding<D: DomView>(dom: &D, node: NodeId) -> Option<&str> {
    let mut current = dom.parent_in_tree(node);
    for _ in 0..CELLPADDING_WALK_STEPS {
        let id = current?;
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
    if let Some(raw) = dom.attr_value(node, "color") {
        push_all(out, &BORDER_STYLES, "solid");
        if let Some(color) = validate_color(raw) {
            push_all(out, &BORDER_COLORS, &color);
            out.push((BackgroundColor, color));
        }
    } else if dom.has_attr(node, "noshade") {
        push_all(out, &BORDER_STYLES, "solid");
        push_all(out, &BORDER_COLORS, "gray");
        push_hint(out, BackgroundColor, "gray");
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
        if !may_be_hint_attr(name) {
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
    if prop == D {
        return svg_path_value(value);
    }
    if !takes_svg_length(prop) {
        return Some(value.to_owned());
    }
    Some(match crate::ascii::parse_css_f32(value) {
        Some(number) => fmt_px(number),
        None => value.to_owned(),
    })
}

/// Wrap SVG path data in the `path("...")` form of the CSS `d` property.
fn svg_path_value(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(value.len() + 8);
    out.push_str("path(\"");
    for ch in value.chars() {
        match ch {
            '"' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' | '\r' => out.push_str("\\a "),
            _ => out.push(ch),
        }
    }
    out.push_str("\")");
    Some(out)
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
mod tests {
    use super::*;
    use crate::dom::TestDom;

    fn hint(dom: &TestDom, node: NodeId, prop: PropertyId) -> Option<String> {
        collect_presentational_hints(dom, node)
            .into_iter()
            .rfind(|(id, _)| *id == prop)
            .map(|(_, value)| value)
    }

    fn assert_hint(dom: &TestDom, node: NodeId, prop: PropertyId, expected: &str) {
        assert_eq!(hint(dom, node, prop).as_deref(), Some(expected));
    }

    fn check(tag: &str, attrs: &[(&str, &str)], expected: &[(PropertyId, &str)]) {
        let mut dom = TestDom::new();
        let node = element(&mut dom, tag, attrs);
        for &(prop, value) in expected {
            assert_hint(&dom, node, prop, value);
        }
    }

    fn element(dom: &mut TestDom, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let node = dom.create_element(tag);
        for (name, value) in attrs {
            dom.set_attr(node, name, value);
        }
        node
    }

    #[test]
    fn presentational_hint_attr_names() {
        for &attr in PRESENTATIONAL_HINT_ATTRS {
            assert!(is_presentational_hint_attr(attr), "{attr}");
            let upper = attr.to_ascii_uppercase();
            assert!(is_presentational_hint_attr(&upper), "{upper}");
        }
        let plain = [
            "",
            "class",
            "id",
            "href",
            "src",
            "style",
            "data-x",
            "aria-label",
            "role",
            "name",
            "value",
            "title",
            "alt",
            "rel",
            "target",
            "tabindex",
        ];
        for attr in plain {
            assert!(!is_presentational_hint_attr(attr), "{attr}");
        }
        for attr in ["class", "id", "href", "src", "style", "title", "value"] {
            assert!(!may_be_hint_attr(attr), "{attr}");
        }
        assert!(SVG_PRESENTATION_ATTRS.is_sorted());
        for attr in SVG_PRESENTATION_ATTRS {
            assert!(is_presentational_hint_attr(attr), "{attr}");
        }
    }

    #[test]
    fn table_and_cell_hints() {
        let mut dom = TestDom::new();
        let attrs = [
            ("border", "2"),
            ("cellspacing", "5"),
            ("cellpadding", "7"),
            ("bgcolor", "ff0000"),
        ];
        let table = element(&mut dom, "table", &attrs);
        let cell = element(&mut dom, "td", &[("width", "50%")]);
        dom.append_child(table, cell);
        assert_hint(&dom, table, BorderTopWidth, "2px");
        assert_hint(&dom, table, BorderTopStyle, "outset");
        assert_hint(&dom, table, BorderSpacing, "5px");
        assert_hint(&dom, table, BackgroundColor, "#ff0000");
        assert_hint(&dom, cell, Width, "50%");
        assert_hint(&dom, cell, PaddingLeft, "7px");
    }

    #[test]
    fn table_and_cell_parsers() {
        check("table", &[("border", "+5")], &[(BorderTopWidth, "5px")]);
        check("table", &[("border", " 5 ")], &[(BorderTopWidth, "5px")]);
        check(
            "table",
            &[("rules", "rows")],
            &[(BorderCollapse, "collapse"), (BorderTopStyle, "hidden")],
        );
        check(
            "table",
            &[("border", "0"), ("rules", "rows")],
            &[(BorderTopStyle, "hidden")],
        );
        check(
            "table",
            &[("border", "5"), ("rules", "rows")],
            &[(BorderTopWidth, "5px"), (BorderTopStyle, "outset")],
        );
        check(
            "table",
            &[("border", "1"), ("bordercolor", "transparent")],
            &[(BorderTopStyle, "solid")],
        );
        check("table", &[("width", "0")], &[]);
        check("table", &[("cellspacing", "5%")], &[]);
        check("td", &[("width", "0")], &[]);
        check("td", &[("height", "0%")], &[]);
        let mut dom = TestDom::new();
        let table = element(&mut dom, "table", &[("bordercolor", "red")]);
        assert_eq!(hint(&dom, table, BorderTopStyle), None);
        assert_hint(&dom, table, BorderTopColor, "red");
        for (value, expected) in [
            ("", "1px"),
            ("1.5", "1px"),
            ("+5", "5px"),
            ("bogus", "0px"),
            ("5%", "5px"),
        ] {
            let parent = element(&mut dom, "table", &[("cellpadding", value)]);
            let cell = element(&mut dom, "td", &[]);
            dom.append_child(parent, cell);
            assert_hint(&dom, cell, PaddingLeft, expected);
        }
    }

    #[test]
    fn image_font_and_dir_hints() {
        let mut dom = TestDom::new();
        let img_attrs = [("width", "10"), ("hspace", "4"), ("align", "left")];
        let img = element(&mut dom, "img", &img_attrs);
        let font_attrs = [("color", "red"), ("face", "Arial"), ("size", "4")];
        let font = element(&mut dom, "font", &font_attrs);
        let dir = element(&mut dom, "div", &[("dir", "rtl")]);
        assert_hint(&dom, img, Width, "10px");
        assert_hint(&dom, img, MarginLeft, "4px");
        assert_hint(&dom, img, Float, "left");
        assert_hint(&dom, font, Color, "red");
        assert_hint(&dom, font, FontFamily, "Arial");
        assert_hint(&dom, font, FontSize, "18px");
        assert_hint(&dom, dir, Direction, "rtl");
    }

    #[test]
    fn body_color_and_svg_hints() {
        let mut dom = TestDom::new();
        let body = element(&mut dom, "body", &[("text", "#abc"), ("bgcolor", "white")]);
        let svg_attrs = [("width", "100"), ("height", "50%"), ("display", "block")];
        let svg = element(&mut dom, "svg", &svg_attrs);
        dom.set_namespace(svg, NamespaceId::Svg);
        let text = dom.create_text("hi");
        assert!(collect_presentational_hints(&dom, text).is_empty());
        assert_hint(&dom, body, Color, "#abc");
        assert_hint(&dom, body, BackgroundColor, "white");
        assert_hint(&dom, svg, Width, "100px");
        assert_hint(&dom, svg, Height, "50%");
        assert_hint(&dom, svg, Display, "block");
    }

    #[test]
    fn body_background_hidden_and_dir_hints() {
        check(
            "body",
            &[("marginwidth", "5%")],
            &[(MarginLeft, "5px"), (MarginRight, "5px")],
        );
        check(
            "body",
            &[("marginwidth", "1.5")],
            &[(MarginLeft, "1px"), (MarginRight, "1px")],
        );
        check(
            "body",
            &[("marginwidth", "+5")],
            &[(MarginLeft, "5px"), (MarginRight, "5px")],
        );
        check(
            "body",
            &[("leftmargin", "1")],
            &[(MarginLeft, "1px"), (MarginRight, "1px")],
        );
        check(
            "body",
            &[("topmargin", "3")],
            &[(MarginTop, "3px"), (MarginBottom, "3px")],
        );
        let mut dom = TestDom::new();
        let body = element(
            &mut dom,
            "body",
            &[("rightmargin", "2"), ("bottommargin", "4")],
        );
        assert_eq!(hint(&dom, body, MarginRight), None);
        assert_eq!(hint(&dom, body, MarginBottom), None);
        let background = element(&mut dom, "body", &[("background", r#" a"b\c.png "#)]);
        assert_hint(&dom, background, BackgroundImage, r#"url("a\"b\\c.png")"#);
        let blank = element(&mut dom, "body", &[("background", "  ")]);
        assert_eq!(hint(&dom, blank, BackgroundImage), None);
        let hidden = element(&mut dom, "div", &[("hidden", "")]);
        assert_hint(&dom, hidden, Display, "none");
        let until = element(&mut dom, "div", &[("hidden", "UNTIL-FOUND")]);
        assert_hint(&dom, until, ContentVisibility, "hidden");
        assert_eq!(hint(&dom, until, Display), None);
        let embed = element(&mut dom, "embed", &[("hidden", "")]);
        assert_hint(&dom, embed, Width, "0px");
        assert_hint(&dom, embed, Height, "0px");
        assert_eq!(hint(&dom, embed, Display), None);
        let auto = element(&mut dom, "div", &[("dir", "auto")]);
        assert_hint(&dom, auto, UnicodeBidi, "isolate");
        let search = element(&mut dom, "input", &[("type", "SEARCH"), ("dir", "auto")]);
        assert_hint(&dom, search, UnicodeBidi, "plaintext");
        let bdo = element(&mut dom, "bdo", &[("dir", "auto")]);
        assert_eq!(hint(&dom, bdo, UnicodeBidi), None);
        let bad = element(&mut dom, "body", &[("dir", "bogus")]);
        assert_hint(&dom, bad, Direction, "ltr");
        let font = element(&mut dom, "font", &[("face", "'Arial'")]);
        assert_hint(&dom, font, FontFamily, "'Arial'");
        let bad_font = element(&mut dom, "font", &[("face", "Arial;")]);
        assert_eq!(hint(&dom, bad_font, FontFamily), None);
        let rule = element(&mut dom, "hr", &[("color", ""), ("noshade", "")]);
        assert_hint(&dom, rule, BorderTopStyle, "solid");
        assert_eq!(hint(&dom, rule, BorderTopColor), None);
        assert_eq!(hint(&dom, rule, BackgroundColor), None);
        let height = element(&mut dom, "hr", &[("height", "100")]);
        assert_eq!(hint(&dom, height, Height), None);
        let size = element(&mut dom, "hr", &[("size", "+3")]);
        assert_hint(&dom, size, Height, "1px");
    }

    #[test]
    fn added_presentational_hints() {
        check(
            "body",
            &[("marginwidth", "10")],
            &[(MarginLeft, "10px"), (MarginRight, "10px")],
        );
        check(
            "body",
            &[("marginheight", "4")],
            &[(MarginTop, "4px"), (MarginBottom, "4px")],
        );
        check(
            "body",
            &[("leftmargin", "1")],
            &[(MarginLeft, "1px"), (MarginRight, "1px")],
        );
        check(
            "body",
            &[("topmargin", "3")],
            &[(MarginTop, "3px"), (MarginBottom, "3px")],
        );
        check(
            "center",
            &[("align", "center")],
            &[(TextAlign, "-webkit-center")],
        );
        check("col", &[("bgcolor", "#abc")], &[(BackgroundColor, "#abc")]);
        check("tr", &[("height", "30")], &[(Height, "30px")]);
        let mut dom = TestDom::new();
        let attrs = [("frame", "hsides"), ("bordercolor", "red")];
        let table = element(&mut dom, "table", &attrs);
        assert_hint(&dom, table, BorderRightStyle, "hidden");
        assert_hint(&dom, table, BorderTopColor, "red");
        check("table", &[("rules", "rows")], &[(BorderTopStyle, "hidden")]);
        check(
            "td",
            &[("nowrap", "")],
            &[(WhiteSpaceCollapse, "collapse"), (TextWrapMode, "nowrap")],
        );
        check("td", &[("valign", "bottom")], &[(VerticalAlign, "bottom")]);
        check("td", &[("valign", "middle")], &[(VerticalAlign, "middle")]);
        check("hr", &[("noshade", "")], &[(BackgroundColor, "gray")]);
        check("hr", &[("align", "left")], &[(MarginLeft, "0")]);
        check("br", &[("clear", "left")], &[(Clear, "left")]);
        check("br", &[("clear", "all")], &[(Clear, "both")]);
        check("table", &[("align", "center")], &[(MarginLeft, "auto")]);
        let caption = element(&mut dom, "caption", &[("align", "bottom")]);
        assert_hint(&dom, caption, CaptionSide, "bottom");
        check("img", &[("border", "3")], &[(BorderLeftWidth, "3px")]);
        let img = element(&mut dom, "img", &[("width", "20"), ("height", "10")]);
        assert_hint(&dom, img, AspectRatio, "auto 20/10");
        check("img", &[("align", "middle")], &[(VerticalAlign, "middle")]);
        check("img", &[("align", "left")], &[(VerticalAlign, "top")]);
        check("input", &[("vspace", "1")], &[(MarginTop, "1px")]);
        let input = element(&mut dom, "input", &[("type", "image"), ("border", "2")]);
        assert_hint(&dom, input, BorderTopWidth, "2px");
    }

    #[test]
    fn legacy_and_named_colors() {
        check("td", &[("bgcolor", "fff")], &[(BackgroundColor, "#0f0f0f")]);
        check("td", &[("bgcolor", "#fff")], &[(BackgroundColor, "#fff")]);
        check(
            "td",
            &[("bgcolor", "#abcd")],
            &[(BackgroundColor, "#abcd00")],
        );
        let mut dom = TestDom::new();
        let cell = element(&mut dom, "td", &[("bgcolor", "transparent")]);
        assert_eq!(hint(&dom, cell, BackgroundColor), None);
        let spaced = element(&mut dom, "td", &[("bgcolor", "  ff0000 ")]);
        assert_hint(&dom, spaced, BackgroundColor, "#ff0000");
    }

    #[test]
    fn svg_presentation_attributes() {
        let mut dom = TestDom::new();
        let attrs = [
            ("fill", "red"),
            ("stroke-width", "2"),
            ("font-size", "12"),
            ("x", "5"),
            ("display", "none"),
        ];
        let rect = element(&mut dom, "rect", &attrs);
        dom.set_namespace(rect, NamespaceId::Svg);
        assert_hint(&dom, rect, Fill, "red");
        assert_hint(&dom, rect, StrokeWidth, "2px");
        assert_hint(&dom, rect, FontSize, "12px");
        assert_hint(&dom, rect, X, "5px");
        assert_hint(&dom, rect, Display, "none");
        for tag in ["text", "marker", "pattern", "filter"] {
            let node = element(&mut dom, tag, &[("x", "5"), ("width", "5")]);
            dom.set_namespace(node, NamespaceId::Svg);
            assert_eq!(hint(&dom, node, X), None, "{tag}");
            assert_eq!(hint(&dom, node, Width), None, "{tag}");
        }
        let circle = element(&mut dom, "circle", &[("cx", "3")]);
        dom.set_namespace(circle, NamespaceId::Svg);
        assert_hint(&dom, circle, Cx, "3px");
        let url = element(&mut dom, "rect", &[("fill", "url(#a)")]);
        dom.set_namespace(url, NamespaceId::Svg);
        assert_hint(&dom, url, Fill, "url(#a)");
        let current = element(&mut dom, "rect", &[("fill", "currentColor")]);
        dom.set_namespace(current, NamespaceId::Svg);
        assert_hint(&dom, current, Fill, "currentColor");
        let group = element(&mut dom, "g", &[("cx", "5")]);
        dom.set_namespace(group, NamespaceId::Svg);
        assert_eq!(hint(&dom, group, Cx), None);
        let div = element(&mut dom, "div", &[("fill", "red")]);
        assert_eq!(hint(&dom, div, Fill), None);
    }

    #[test]
    fn svg_transform_attributes() {
        let mut dom = TestDom::new();
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "g",
                "transform",
                "translate(10,20)",
                "translate(10px, 20px)",
            ),
            (
                "g",
                "transform",
                "rotate(45 10 10)",
                "translate(10px, 10px) rotate(45deg) translate(-10px, -10px)",
            ),
            (
                "g",
                "transform",
                "matrix(1 0 0 1 5 5)",
                "matrix(1, 0, 0, 1, 5, 5)",
            ),
            (
                "g",
                "transform",
                "scale(2)skewX(10)",
                "scale(2) skewX(10deg)",
            ),
            ("g", "transform", "translate(10, 0)", "translate(10px, 0px)"),
            ("g", "transform", "scale(2,2)", "scale(2, 2)"),
            (
                "g",
                "transform",
                "translate (10 20)",
                "translate(10px, 20px)",
            ),
            ("g", "transform", "translate(10px,20px)", ""),
            ("g", "transform", "translate(10 20 30)", ""),
            (
                "linearGradient",
                "gradientTransform",
                "rotate(45)",
                "rotate(45deg)",
            ),
            ("pattern", "patternTransform", "scale(2)", "scale(2)"),
            ("rect", "gradientTransform", "rotate(45)", ""),
            ("linearGradient", "transform", "scale(2)", ""),
        ];
        for &(tag, attr, value, expected) in cases {
            let node = element(&mut dom, tag, &[(attr, value)]);
            dom.set_namespace(node, NamespaceId::Svg);
            let got = hint(&dom, node, Transform).unwrap_or_default();
            assert_eq!(got, expected, "{tag} {attr}={value}");
        }
    }

    #[test]
    fn svg_shorthand_and_path_attributes() {
        let mut dom = TestDom::new();
        let path = element(&mut dom, "path", &[("d", "M 0 0 L 10 10")]);
        dom.set_namespace(path, NamespaceId::Svg);
        assert_hint(&dom, path, D, "path(\"M 0 0 L 10 10\")");
        let dash = element(&mut dom, "path", &[("stroke-dasharray", "5 10")]);
        dom.set_namespace(dash, NamespaceId::Svg);
        assert_hint(&dom, dash, StrokeDasharray, "5 10");
        let overflow = element(&mut dom, "g", &[("overflow", "hidden")]);
        dom.set_namespace(overflow, NamespaceId::Svg);
        assert_hint(&dom, overflow, OverflowX, "hidden");
        assert_hint(&dom, overflow, OverflowY, "hidden");
        let mask = element(&mut dom, "g", &[("mask", "url(#a)")]);
        dom.set_namespace(mask, NamespaceId::Svg);
        assert_hint(&dom, mask, MaskImage, "url(#a)");
        let variant = element(&mut dom, "text", &[("font-variant", "small-caps")]);
        dom.set_namespace(variant, NamespaceId::Svg);
        assert_hint(&dom, variant, FontVariantCaps, "small-caps");
        assert_hint(&dom, variant, FontVariantLigatures, "normal");
        let decoration = element(&mut dom, "text", &[("text-decoration", "underline red")]);
        dom.set_namespace(decoration, NamespaceId::Svg);
        assert_hint(&dom, decoration, TextDecorationLine, "underline");
        assert_hint(&dom, decoration, TextDecorationColor, "red");
        let rendering = element(&mut dom, "path", &[("color-rendering", "optimizeSpeed")]);
        dom.set_namespace(rendering, NamespaceId::Svg);
        if let Some(prop) = lookup_property("color-rendering") {
            assert_hint(&dom, rendering, prop, "optimizeSpeed");
        }
        let buffered = element(&mut dom, "path", &[("buffered-rendering", "dynamic")]);
        dom.set_namespace(buffered, NamespaceId::Svg);
        if let Some(prop) = lookup_property("buffered-rendering") {
            assert_hint(&dom, buffered, prop, "dynamic");
        }
    }

    #[test]
    fn image_aspect_ratio_dimensions() {
        let mut dom = TestDom::new();
        let img = element(&mut dom, "img", &[("width", "100px"), ("height", "50px")]);
        assert_hint(&dom, img, AspectRatio, "auto 100/50");
        assert_hint(&dom, img, Width, "100px");
        let percent = element(&mut dom, "img", &[("width", "50%"), ("height", "10")]);
        assert_eq!(hint(&dom, percent, AspectRatio), None);
        let zero = element(&mut dom, "img", &[("width", "0"), ("height", "10")]);
        assert_hint(&dom, zero, AspectRatio, "auto 0/10");
        let canvas = element(&mut dom, "canvas", &[("width", "5%"), ("height", "10%")]);
        assert_hint(&dom, canvas, Width, "5px");
        assert_hint(&dom, canvas, AspectRatio, "auto 5/10");
        let valign = element(&mut dom, "img", &[("valign", "text-top")]);
        assert_hint(&dom, valign, VerticalAlign, "text-top");
        let table = element(&mut dom, "table", &[("hspace", "5")]);
        assert_eq!(hint(&dom, table, MarginLeft), None);
    }
}
