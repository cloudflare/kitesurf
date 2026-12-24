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
const DIMENSION_TAGS: &[&str] = &[
    "table", "td", "th", "img", "iframe", "canvas", "video", "hr", "col", "colgroup", "embed",
    "object",
];
const ALIGN_TAGS: &[&str] = &[
    "div", "p", "h1", "h2", "h3", "h4", "h5", "h6", "table", "tr", "td", "th", "caption", "hr",
    "img",
];

/// Collect the presentational hints declared by `node`'s attributes.
pub fn collect_presentational_hints<D: DomView>(
    dom: &D,
    node: NodeId,
) -> Vec<(PropertyId, String)> {
    let mut out = Vec::new();
    if !dom.is_element(node) {
        return out;
    }
    match dom.namespace(node) {
        NamespaceId::Html => collect_html_hints(dom, node, &mut out),
        NamespaceId::Svg => collect_svg_hints(dom, node, &mut out),
        _ => {}
    }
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
        "iframe" => iframe_hints(dom, node, out),
        _ => {}
    }
}

fn push_all(out: &mut Hints, props: &[PropertyId], value: &str) {
    for &prop in props {
        out.push((prop, value.to_owned()));
    }
}

fn is_image_input<D: DomView>(dom: &D, node: NodeId, tag: &str) -> bool {
    tag == "input"
        && dom
            .attr_value(node, "type")
            .is_some_and(|kind| kind.eq_ignore_ascii_case("image"))
}

fn supports_dimensions<D: DomView>(dom: &D, node: NodeId, tag: &str) -> bool {
    DIMENSION_TAGS.contains(&tag) || is_image_input(dom, node, tag)
}

fn dimensions<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    if !supports_dimensions(dom, node, tag) {
        return;
    }
    push_dimension(dom, node, out, "width", &[Width]);
    push_dimension(dom, node, out, "height", &[Height]);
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
    let value = raw.trim();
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
    number.parse::<f32>().ok()?;
    let unit = if value.get(end..) == Some("%") {
        "%"
    } else {
        "px"
    };
    Some(format!("{number}{unit}"))
}

fn spacing<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    if !matches!(tag, "img" | "table" | "embed" | "object" | "iframe") {
        return;
    }
    push_dimension(dom, node, out, "hspace", &MARGIN_X);
    push_dimension(dom, node, out, "vspace", &MARGIN_Y);
}

fn colors<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let has_bgcolor = matches!(
        tag,
        "body" | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th"
    );
    if has_bgcolor {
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
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(hex) = value.strip_prefix('#') {
        let valid = matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit());
        return valid.then(|| value.to_ascii_lowercase());
    }
    let hex = value.len() == 6 && value.bytes().all(|b| b.is_ascii_hexdigit());
    if hex {
        return Some(format!("#{}", value.to_ascii_lowercase()));
    }
    let named = value.bytes().all(|b| b.is_ascii_alphabetic())
        && crate::values::parse_color(value, false).is_some();
    named.then(|| value.to_ascii_lowercase())
}

fn align_value(align: &str) -> Option<&'static str> {
    Some(match align {
        "left" => "left",
        "right" => "right",
        "center" | "middle" => "center",
        "justify" => "justify",
        _ => return None,
    })
}

fn alignment<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let Some(raw) = dom.attr_value(node, "align") else {
        return;
    };
    if !ALIGN_TAGS.contains(&tag) {
        return;
    }
    let align = raw.trim().to_ascii_lowercase();
    let Some(value) = align_value(&align) else {
        return;
    };
    if matches!(tag, "table" | "img") && matches!(align.as_str(), "left" | "right") {
        out.push((Float, value.to_owned()));
    } else {
        out.push((TextAlign, value.to_owned()));
    }
}

fn direction<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let Some(raw) = dom.attr_value(node, "dir") else {
        return;
    };
    let value = raw.trim().to_ascii_lowercase();
    if matches!(value.as_str(), "ltr" | "rtl") {
        out.push((Direction, value));
    }
}

fn table_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    if let Some(raw) = dom.attr_value(node, "border") {
        let width = parse_border_width(raw);
        if width > 0 {
            let value = format!("{width}px");
            push_all(out, &BORDER_WIDTHS, &value);
            push_all(out, &BORDER_STYLES, "solid");
        }
    }
    push_dimension(dom, node, out, "cellspacing", &[BorderSpacing]);
}

fn parse_border_width(raw: &str) -> u32 {
    if raw.trim_start().starts_with(|ch: char| ch.is_ascii_digit()) {
        parse_leading_integer(raw)
    } else {
        1
    }
}

fn cell_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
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
                .is_some_and(|tag| tag.eq_ignore_ascii_case("table"));
        if is_table {
            return dom.attr_value(id, "cellpadding");
        }
        current = dom.parent(id);
    }
    None
}

fn font_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    if let Some(color) = dom.attr_value(node, "color").and_then(validate_color) {
        out.push((Color, color));
    }
    if let Some(face) = dom.attr_value(node, "face").and_then(validate_font_family) {
        out.push((FontFamily, face));
    }
    if let Some(size) = dom.attr_value(node, "size").and_then(font_size) {
        out.push((FontSize, size.to_owned()));
    }
}

fn validate_font_family(raw: &str) -> Option<String> {
    let value = raw.trim();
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
    let value = raw.trim();
    let digits = value.trim_start_matches(['+', '-']);
    if value.len() - digits.len() > 1 || !digits.starts_with(|ch: char| ch.is_ascii_digit()) {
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

fn rule_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    if let Some(color) = dom.attr_value(node, "color").and_then(validate_color) {
        push_all(out, &BORDER_STYLES, "solid");
        push_all(out, &BORDER_COLORS, &color);
        out.push((BackgroundColor, color));
    }
    if let Some(size) = dom.attr_value(node, "size").map(parse_leading_integer) {
        if size <= 1 {
            out.push((BorderBottomWidth, "0px".to_owned()));
        } else {
            out.push((Height, format!("{}px", size - 2)));
        }
    }
}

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
        .find(|name| kind.eq_ignore_ascii_case(name));
    let style = match tag {
        "ol" => numbering,
        "ul" => bullet,
        _ => numbering.or(bullet),
    };
    if let Some(style) = style {
        out.push((ListStyleType, style.to_owned()));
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

fn white_space_hints<D: DomView>(dom: &D, node: NodeId, tag: &str, out: &mut Hints) {
    let value = match tag {
        "pre" if dom.has_attr(node, "wrap") => "pre-wrap",
        "textarea"
            if dom
                .attr_value(node, "wrap")
                .is_some_and(|value| value.eq_ignore_ascii_case("off")) =>
        {
            "pre"
        }
        _ => return,
    };
    out.push((WhiteSpace, value.to_owned()));
}

fn collect_svg_hints<D: DomView>(dom: &D, node: NodeId, out: &mut Hints) {
    let tag = dom.tag_name(node).unwrap_or("");
    if tag.eq_ignore_ascii_case("svg") {
        for (attr, prop) in [("width", Width), ("height", Height)] {
            if let Some(value) = dom.attr_value(node, attr).and_then(svg_length) {
                out.push((prop, value));
            }
        }
    }
    if let Some(display) = dom.attr_value(node, "display") {
        let value = display.trim();
        let valid = !value.is_empty()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b' ');
        if valid {
            out.push((Display, value.to_owned()));
        }
    }
}

fn svg_length(value: &str) -> Option<String> {
    let value = value.trim();
    let digits = value
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(digits);
    number.parse::<f32>().ok()?;
    match unit {
        "" => Some(format!("{number}px")),
        "%" => Some(value.to_owned()),
        _ if unit.bytes().all(|b| b.is_ascii_alphabetic()) => Some(value.to_owned()),
        _ => None,
    }
}

fn parse_leading_integer(raw: &str) -> u32 {
    let value = raw.trim_start();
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
            .find(|(id, _)| *id == prop)
            .map(|(_, value)| value)
    }

    fn assert_hint(dom: &TestDom, node: NodeId, prop: PropertyId, expected: &str) {
        assert_eq!(hint(dom, node, prop).as_deref(), Some(expected));
    }

    fn element(dom: &mut TestDom, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let node = dom.create_element(tag);
        for (name, value) in attrs {
            dom.set_attr(node, name, value);
        }
        node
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
        assert_hint(&dom, table, BorderTopStyle, "solid");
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
}
