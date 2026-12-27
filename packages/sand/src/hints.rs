// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Legacy HTML presentational attributes and SVG presentation attributes as declarations.

use crate::dom::{DomView, NamespaceId, NodeId};
use crate::properties::PropertyId;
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
const BODY_MARGINS: [(&str, &[PropertyId]); 6] = [
    ("marginwidth", &MARGIN_X),
    ("marginheight", &MARGIN_Y),
    ("leftmargin", &[MarginLeft]),
    ("rightmargin", &[MarginRight]),
    ("topmargin", &[MarginTop]),
    ("bottommargin", &[MarginBottom]),
];

// Tags that accept the `align` presentational attribute.
const ALIGN_TAGS: &[&str] = &[
    "div", "p", "h1", "h2", "h3", "h4", "h5", "h6", "table", "tr", "td", "th", "thead", "tbody",
    "tfoot", "col", "colgroup", "caption", "hr", "img", "center",
];

// Tags that accept `width` and `height` presentational hints.
const DIMENSION_TAGS: &[&str] = &[
    "table", "td", "th", "img", "iframe", "canvas", "video", "hr", "col", "colgroup", "embed",
    "object", "marquee",
];

// Canonical spelling of the first `options` entry matching `value` ignoring ASCII case.
fn ci_pick<'a>(value: &str, options: &[&'a str]) -> Option<&'a str> {
    options
        .iter()
        .copied()
        .find(|option| crate::ascii::eq_ci(value, option))
}

/// Whether `name_lower` is an HTML or SVG presentational hint attribute.
pub fn is_presentational_hint_attr(name_lower: &str) -> bool {
    let bytes = name_lower.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    let candidates: &[&str] = match (bytes.len(), first.to_ascii_lowercase()) {
        (3, b'd') => &["dir"],
        (4, b'c') => &["cols"],
        (4, b'f') => &["face", "fill"],
        (4, b'l') => &["link"],
        (4, b'r') => &["rows"],
        (4, b's') => &["size"],
        (4, b't') => &["text", "type"],
        (4, b'w') => &["wrap"],
        (5, b'a') => &["align", "alink"],
        (5, b'c') => &["clear", "color"],
        (5, b'f') => &["frame"],
        (5, b'r') => &["rules"],
        (5, b's') => &["start"],
        (5, b'v') => &["vlink"],
        (5, b'w') => &["width"],
        (6, b'b') => &["border"],
        (6, b'h') => &["height", "hspace"],
        (6, b'n') => &["nowrap"],
        (6, b's') => &["stroke"],
        (6, b'v') => &["valign", "vspace"],
        (7, b'b') => &["bgcolor"],
        (7, b'd') => &["display"],
        (7, b'n') => &["noshade"],
        (7, b'o') => &["opacity"],
        (8, b'o') => &["overflow"],
        (9, b'f') => &["font-size"],
        (9, b't') => &["topmargin"],
        (10, b'f') => &["font-style"],
        (10, b'l') => &["leftmargin"],
        (10, b'v') => &["visibility"],
        (11, b'b') => &["bordercolor"],
        (11, b'c') => &["cellpadding", "cellspacing"],
        (11, b'f') => &["font-family", "font-weight", "frameborder"],
        (11, b'm') => &["marginwidth"],
        (11, b'r') => &["rightmargin"],
        (11, b't') => &["text-anchor"],
        (12, b'b') => &["bottommargin"],
        (12, b'f') => &["fill-opacity"],
        (12, b'm') => &["marginheight"],
        (12, b's') => &["stroke-width"],
        (14, b's') => &["stroke-opacity"],
        _ => return false,
    };
    crate::ascii::eq_ci_any(name_lower, candidates)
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
    direction(dom, node, out);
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

fn is_image_input<D: DomView>(dom: &D, node: NodeId, tag: &str) -> bool {
    tag == "input"
        && dom
            .attr_value(node, "type")
            .is_some_and(|kind| crate::ascii::eq_ci(kind, "image"))
}

#[inline(never)]
fn dimensions<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let image_input = is_image_input(dom, node, tag);
    let supported = image_input || DIMENSION_TAGS.contains(&tag);
    if supported {
        push_dimension(dom, node, out, "width", &[Width]);
    }
    if supported || matches!(tag, "tr" | "thead" | "tbody" | "tfoot") {
        push_dimension(dom, node, out, "height", &[Height]);
    }
    let has_ratio = image_input || matches!(tag, "img" | "video" | "canvas");
    if has_ratio {
        let width = dom.attr_value(node, "width").and_then(positive_integer);
        let height = dom.attr_value(node, "height").and_then(positive_integer);
        if let (Some(width), Some(height)) = (width, height) {
            let mut value = String::from("auto ");
            push_u32(&mut value, width);
            value.push('/');
            push_u32(&mut value, height);
            out.push((AspectRatio, value));
        }
    }
}

fn positive_integer(raw: &str) -> Option<u32> {
    let value = raw.trim_ascii();
    let digits = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    let number = value.parse::<u32>().ok().filter(|n| *n > 0);
    digits.then_some(number).flatten()
}

fn push_u32(out: &mut String, value: u32) {
    if value == 0 {
        out.push('0');
        return;
    }
    let mut buf = [0u8; 10];
    let mut n = value;
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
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
) {
    let Some(value) = dom.attr_value(node, attr).and_then(validate_dimension) else {
        return;
    };
    push_all(out, props, &value);
}

fn validate_dimension(raw: &str) -> Option<String> {
    let value = raw.trim_ascii();
    let bytes = value.as_bytes();
    if value.is_empty()
        || !bytes.first().is_some_and(u8::is_ascii_digit)
        || value
            .bytes()
            .any(|b| matches!(b, b';' | b'{' | b'}' | b':'))
    {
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
    let mut out = String::with_capacity(number.len() + unit.len());
    out.push_str(number);
    out.push_str(unit);
    Some(out)
}

#[inline(never)]
fn spacing<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let spaced = [
        "img", "table", "embed", "object", "iframe", "input", "marquee",
    ];
    if spaced.contains(&tag) {
        push_dimension(dom, node, out, "hspace", &MARGIN_X);
        push_dimension(dom, node, out, "vspace", &MARGIN_Y);
    }
    if tag == "body" {
        for &(attr, props) in &BODY_MARGINS {
            push_dimension(dom, node, out, attr, props);
        }
    }
    if is_image_input(dom, node, tag) || matches!(tag, "img" | "object") {
        if let Some(width) = dom.attr_value(node, "border").map(parse_leading_integer) {
            let value = px_u32(width);
            push_all(out, &BORDER_WIDTHS, &value);
            push_all(out, &BORDER_STYLES, "solid");
        }
    }
}

#[inline(never)]
fn colors<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let bg_tags = [
        "body", "table", "thead", "tbody", "tfoot", "tr", "td", "th", "col", "colgroup", "marquee",
    ];
    if bg_tags.contains(&tag) {
        if let Some(color) = dom.attr_value(node, "bgcolor").and_then(validate_color) {
            out.push((BackgroundColor, color));
        }
    }
    if tag == "body" {
        if let Some(color) = dom.attr_value(node, "text").and_then(validate_color) {
            out.push((Color, color));
        }
    }
}

fn validate_color(raw: &str) -> Option<String> {
    let value = raw.trim_ascii();
    if value.is_empty() {
        return None;
    }
    if let Some(hex) = value.strip_prefix('#') {
        let valid = matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit());
        return valid.then(|| value.to_ascii_lowercase());
    }
    let hex = value.len() == 6 && value.bytes().all(|b| b.is_ascii_hexdigit());
    if hex {
        let mut out = String::with_capacity(7);
        out.push('#');
        out.extend(value.bytes().map(|b| b.to_ascii_lowercase() as char));
        return Some(out);
    }
    let named = value.bytes().all(|b| b.is_ascii_alphabetic())
        && crate::values::parse_color(value, false).is_some();
    named.then(|| value.to_ascii_lowercase())
}

fn align_value(align: &str) -> Option<&'static str> {
    Some(match align {
        "left" => "left",
        "right" => "right",
        "center" | "middle" | "absmiddle" => "center",
        "justify" => "justify",
        _ => return None,
    })
}

fn align_tag(tag: &str) -> bool {
    ALIGN_TAGS.contains(&tag)
}

#[inline(never)]
fn alignment<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let valign_tag = matches!(
        tag,
        "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" | "col" | "colgroup"
    );
    if valign_tag {
        let value = dom
            .attr_value(node, "valign")
            .map(str::trim_ascii)
            .and_then(|raw| ci_pick(raw, &["top", "middle", "bottom", "baseline"]));
        if let Some(value) = value {
            push_hint(out, VerticalAlign, value);
        }
    }
    let replaced =
        is_image_input(dom, node, tag) || matches!(tag, "img" | "iframe" | "embed" | "object");
    if !replaced && !align_tag(tag) {
        return;
    }
    let Some(raw) = dom.attr_value(node, "align") else {
        return;
    };
    if replaced {
        push_replaced_align(raw, out);
        return;
    }
    let options = [
        "left",
        "right",
        "center",
        "middle",
        "top",
        "bottom",
        "absmiddle",
        "justify",
    ];
    let align = ci_pick(raw.trim_ascii(), &options);
    match (tag, align) {
        ("table", Some(side @ ("left" | "right"))) => push_hint(out, Float, side),
        ("table", Some("center" | "middle")) => push_all(out, &MARGIN_X, "auto"),
        ("caption", Some(side @ ("top" | "bottom"))) => push_hint(out, CaptionSide, side),
        ("hr", Some("left")) => push_margin_x(out, "0", "auto"),
        ("hr", Some("right")) => push_margin_x(out, "auto", "0"),
        ("hr", Some("center" | "middle")) => push_all(out, &MARGIN_X, "auto"),
        (_, Some(side)) => {
            if let Some(value) = align_value(side) {
                push_hint(out, TextAlign, value);
            }
        }
        (_, None) => {}
    }
}

fn push_margin_x(out: &mut Hints, left: &str, right: &str) {
    push_hints(out, &[(MarginLeft, left), (MarginRight, right)]);
}

fn push_replaced_align(raw: &str, out: &mut Hints) {
    let value = raw.trim_ascii();
    if let Some(side) = ci_pick(value, &["left", "right"]) {
        push_hints(out, &[(Float, side), (VerticalAlign, "top")]);
        return;
    }
    let options = [
        "top",
        "texttop",
        "middle",
        "center",
        "absmiddle",
        "abscenter",
        "bottom",
        "absbottom",
    ];
    let vertical = ci_pick(value, &options);
    let mapped = match vertical {
        Some("top") => "top",
        Some("texttop") => "text-top",
        Some("middle" | "center" | "absmiddle" | "abscenter") => "middle",
        Some("bottom") => "baseline",
        Some("absbottom") => "bottom",
        _ => return,
    };
    push_hint(out, VerticalAlign, mapped);
}

fn direction<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let Some(raw) = dom.attr_value(node, "dir") else {
        return;
    };
    if let Some(value) = ci_pick(raw.trim_ascii(), &["ltr", "rtl"]) {
        push_hint(out, Direction, value);
    }
}

#[inline(never)]
fn table_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    if let Some(raw) = dom.attr_value(node, "border") {
        let width = parse_border_width(raw);
        if width > 0 {
            let value = px_u32(width);
            push_all(out, &BORDER_WIDTHS, &value);
            push_all(out, &BORDER_STYLES, "outset");
        }
    }
    if let Some(color) = dom.attr_value(node, "bordercolor").and_then(validate_color) {
        push_all(out, &BORDER_STYLES, "solid");
        push_all(out, &BORDER_COLORS, &color);
    }
    let framed = dom.attr_value(node, "frame");
    let framed = framed.is_some_and(|value| push_frame(out, value));
    if !framed && !dom.has_attr(node, "border") && is_rules_keyword_attr(dom, node) {
        push_all(out, &BORDER_STYLES, "hidden");
    }
    push_dimension(dom, node, out, "cellspacing", &[BorderSpacing]);
}

fn push_frame(out: &mut Hints, raw: &str) -> bool {
    let options = [
        "void", "above", "below", "hsides", "vsides", "lhs", "rhs", "box", "border",
    ];
    let frame = ci_pick(raw.trim_ascii(), &options);
    let sides = match frame {
        Some("void") => [false; 4],
        Some("above") => [true, false, false, false],
        Some("below") => [false, false, true, false],
        Some("hsides") => [true, false, true, false],
        Some("vsides") => [false, true, false, true],
        Some("lhs") => [false, false, false, true],
        Some("rhs") => [false, true, false, false],
        Some(_) => [true; 4],
        None => return false,
    };
    push_all(out, &BORDER_WIDTHS, "1px");
    for (&prop, shown) in BORDER_STYLES.iter().zip(sides) {
        let style = if shown { "solid" } else { "hidden" };
        push_hint(out, prop, style);
    }
    true
}

fn is_rules_keyword_attr<D: DomView>(dom: &D, node: NodeId) -> bool {
    let keywords = ["none", "groups", "rows", "cols", "all"];
    dom.attr_value(node, "rules")
        .is_some_and(|value| crate::ascii::eq_ci_any(value, &keywords))
}

fn parse_border_width(raw: &str) -> u32 {
    let first = raw.trim_ascii_start().as_bytes().first().copied();
    if first.is_some_and(|byte| byte.is_ascii_digit()) {
        parse_leading_integer(raw)
    } else {
        1
    }
}

fn push_white_space(out: &mut Hints, collapse: &str, mode: &str) {
    push_hints(out, &[(WhiteSpaceCollapse, collapse), (TextWrapMode, mode)]);
}

fn cell_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    if dom.has_attr(node, "nowrap") {
        push_white_space(out, "collapse", "nowrap");
    }
    let Some(padding) = table_cellpadding(dom, node).and_then(validate_dimension) else {
        return;
    };
    push_all(out, &PADDING_SIDES, &padding);
}

fn table_cellpadding<D: DomView>(dom: &D, node: NodeId) -> Option<&str> {
    let mut current = dom.parent(node);
    while let Some(id) = current {
        let is_table = dom.namespace(id) == NamespaceId::Html
            && dom
                .tag_name(id)
                .is_some_and(|tag| crate::ascii::eq_ci(tag, "table"));
        if is_table {
            return dom.attr_value(id, "cellpadding");
        }
        current = dom.parent(id);
    }
    None
}

#[inline(never)]
fn font_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    if let Some(color) = dom.attr_value(node, "color").and_then(validate_color) {
        out.push((Color, color));
    }
    if let Some(face) = dom.attr_value(node, "face").and_then(validate_font_family) {
        out.push((FontFamily, face));
    }
    if let Some(size) = dom.attr_value(node, "size").and_then(font_size) {
        push_hint(out, FontSize, size);
    }
}

fn validate_font_family(raw: &str) -> Option<String> {
    let value = raw.trim_ascii();
    if value.is_empty() {
        return None;
    }
    let safe = value
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, ' ' | ',' | '-' | '_' | '.'));
    safe.then(|| value.to_owned())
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
    let color = dom.attr_value(node, "color").and_then(validate_color);
    let color = color.or_else(|| dom.has_attr(node, "noshade").then(|| "gray".to_owned()));
    if let Some(color) = color {
        push_all(out, &BORDER_STYLES, "solid");
        push_all(out, &BORDER_COLORS, &color);
        out.push((BackgroundColor, color));
    }
    if let Some(size) = dom.attr_value(node, "size").map(parse_leading_integer) {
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
    let value = raw.trim_ascii();
    if let Some(side) = ci_pick(value, &["left", "right"]) {
        push_hint(out, Clear, side);
    } else if ci_pick(value, &["all", "both"]).is_some() {
        push_hint(out, Clear, "both");
    }
}

#[inline(never)]
fn list_hints<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let Some(kind) = dom.attr_value(node, "type") else {
        return;
    };
    let numbering = match kind {
        "a" => Some("lower-alpha"),
        "A" => Some("upper-alpha"),
        "i" => Some("lower-roman"),
        "I" => Some("upper-roman"),
        "1" => Some("decimal"),
        _ => None,
    };
    let bullet = ["disc", "circle", "square", "none"]
        .into_iter()
        .find(|name| crate::ascii::eq_ci(kind, name));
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
    if crate::ascii::eq_ci(tag, "svg") {
        for (attr, prop) in [("width", Width), ("height", Height)] {
            if let Some(value) = dom.attr_value(node, attr).and_then(svg_length) {
                out.push((prop, value));
            }
        }
    }
    if let Some(display) = dom.attr_value(node, "display") {
        let value = display.trim_ascii();
        let valid = !value.is_empty()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b' ');
        if valid {
            push_hint(out, Display, value);
        }
    }
}

fn svg_length(value: &str) -> Option<String> {
    let value = value.trim_ascii();
    let digits = value
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(digits);
    number.parse::<f32>().ok()?;
    match unit {
        "" => {
            let mut out = String::with_capacity(number.len() + 2);
            out.push_str(number);
            out.push_str("px");
            Some(out)
        }
        "%" => Some(value.to_owned()),
        _ if unit.bytes().all(|b| b.is_ascii_alphabetic()) => Some(value.to_owned()),
        _ => None,
    }
}

fn parse_leading_integer(raw: &str) -> u32 {
    let value = raw.trim_ascii_start();
    let end = value
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(value.len());
    value[..end].parse().unwrap_or(0)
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
        let hints = [
            "width",
            "height",
            "hspace",
            "vspace",
            "marginwidth",
            "marginheight",
            "leftmargin",
            "rightmargin",
            "topmargin",
            "bottommargin",
            "cellpadding",
            "cellspacing",
            "bgcolor",
            "text",
            "link",
            "vlink",
            "alink",
            "border",
            "bordercolor",
            "valign",
            "align",
            "dir",
            "nowrap",
            "size",
            "color",
            "face",
            "noshade",
            "type",
            "start",
            "clear",
            "frameborder",
            "frame",
            "rules",
            "wrap",
            "cols",
            "rows",
            "fill",
            "stroke",
            "stroke-width",
            "opacity",
            "fill-opacity",
            "stroke-opacity",
            "display",
            "visibility",
            "font-size",
            "font-family",
            "font-weight",
            "font-style",
            "text-anchor",
            "overflow",
        ];
        for attr in hints {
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
    fn added_presentational_hints() {
        check("body", &[("marginwidth", "10")], &[(MarginLeft, "10px")]);
        check("body", &[("marginheight", "4")], &[(MarginTop, "4px")]);
        check("body", &[("leftmargin", "1")], &[(MarginLeft, "1px")]);
        check("body", &[("rightmargin", "2")], &[(MarginRight, "2px")]);
        check("body", &[("topmargin", "3")], &[(MarginTop, "3px")]);
        check("body", &[("bottommargin", "4")], &[(MarginBottom, "4px")]);
        check("center", &[("align", "center")], &[(TextAlign, "center")]);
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
        check("input", &[("vspace", "1")], &[(MarginTop, "1px")]);
        let input = element(&mut dom, "input", &[("type", "image"), ("border", "2")]);
        assert_hint(&dom, input, BorderTopWidth, "2px");
    }
}
