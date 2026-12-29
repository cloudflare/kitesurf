// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS declarations that legacy HTML attributes map to.

use markup5ever::{local_name, LocalName};

use crate::element::ElementData;
use crate::stylo_bridge::own_dir;
use crate::{Document, NodeId};

/// Append `property:value;`.
fn push(css: &mut String, property: &str, value: &str) {
    css.push_str(property);
    css.push(':');
    css.push_str(value);
    css.push(';');
}

/// Append `property:value;` when `raw` parses to a value.
fn push_parsed<T: AsRef<str>>(
    css: &mut String,
    property: &str,
    raw: Option<&str>,
    parse: impl FnOnce(&str) -> Option<T>,
) {
    if let Some(value) = raw.and_then(parse) {
        push(css, property, value.as_ref());
    }
}

/// The declarations `node`'s attributes map to, or `None` when there are none.
pub(crate) fn hint_css(doc: &Document, node: NodeId, el: &ElementData) -> Option<String> {
    if !el.ns().is_html() {
        return svg_hint_css(doc, node, el);
    }
    let hints = Hints {
        doc,
        node,
        name: &**doc.tag_name(el),
    };
    let mut css = String::new();
    hints.dimensions(&mut css);
    hints.spacing(&mut css);
    hints.colors(&mut css);
    hints.alignment(&mut css);
    hints.direction(&mut css);
    match hints.name {
        "table" => hints.table(&mut css),
        "td" | "th" => hints.cell(&mut css),
        "font" => hints.font(&mut css),
        "hr" => hints.rule(&mut css),
        "ol" | "ul" | "li" => hints.list(&mut css),
        "br" => hints.line_break(&mut css),
        "iframe"
            if hints
                .attr("frameborder")
                .is_some_and(|v| parse_leading_integer(v) == 0) =>
        {
            push(&mut css, "border-width", "0");
        }
        "pre" if hints.attr("wrap").is_some() => push(&mut css, "white-space", "pre-wrap"),
        "textarea"
            if hints
                .attr("wrap")
                .is_some_and(|v| v.eq_ignore_ascii_case("off")) =>
        {
            push(&mut css, "white-space", "pre");
        }
        _ => {}
    }
    (!css.is_empty()).then_some(css)
}

/// SVG presentation attributes that map to CSS properties.
fn svg_hint_css(doc: &Document, node: NodeId, el: &ElementData) -> Option<String> {
    if !el.ns().is_svg() {
        return None;
    }
    let mut css = String::new();
    if &**doc.tag_name(el) == "svg" {
        for name in ["width", "height"] {
            let raw = doc.attr(node, &LocalName::from(name));
            push_parsed(&mut css, name, raw, svg_length);
        }
    }
    if let Some(display) = doc.attr(node, &LocalName::from("display")) {
        let value = display.trim();
        let is_keyword = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b' ';
        if !value.is_empty() && value.bytes().all(is_keyword) {
            push(&mut css, "display", value);
        }
    }
    (!css.is_empty()).then_some(css)
}

/// A length or a percentage in SVG, where a bare number counts pixels.
fn svg_length(value: &str) -> Option<String> {
    let value = value.trim();
    let digits = value
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(digits);
    number.parse::<f32>().ok()?;
    match unit {
        "" => Some(format!("{number}px")),
        "%" => Some(value.to_string()),
        _ if unit.bytes().all(|b| b.is_ascii_alphabetic()) => Some(value.to_string()),
        _ => None,
    }
}

/// Table cell, row and column elements.
const TABLE_CELL_PARTS: &[&str] = &[
    "tr", "td", "th", "thead", "tbody", "tfoot", "col", "colgroup",
];

struct Hints<'a> {
    doc: &'a Document,
    node: NodeId,
    name: &'a str,
}

impl<'a> Hints<'a> {
    fn attr(&self, name: &str) -> Option<&'a str> {
        self.doc.attr(self.node, &LocalName::from(name))
    }

    fn is_image_input(&self) -> bool {
        self.name == "input"
            && self
                .attr("type")
                .is_some_and(|kind| kind.eq_ignore_ascii_case("image"))
    }

    fn push_dimension(&self, css: &mut String, attr: &str, properties: &[&str]) {
        if let Some(value) = self.attr(attr).and_then(validate_html_dimension) {
            for property in properties {
                push(css, property, &value);
            }
        }
    }

    fn dimensions(&self, css: &mut String) {
        let image_input = self.is_image_input();
        let both = image_input
            || matches!(
                self.name,
                "img" | "iframe" | "table" | "td" | "th" | "embed" | "object" | "video" | "marquee"
            );
        if both || matches!(self.name, "hr" | "col" | "colgroup") {
            self.push_dimension(css, "width", &["width"]);
        }
        if both || matches!(self.name, "tr" | "thead" | "tbody" | "tfoot") {
            self.push_dimension(css, "height", &["height"]);
        }
        if image_input || matches!(self.name, "img" | "video" | "canvas") {
            if let Some((width, height)) = html_aspect_ratio_attrs(self.doc, self.node) {
                push(css, "aspect-ratio", &format!("auto {width}/{height}"));
            }
        }
    }

    fn spacing(&self, css: &mut String) {
        if matches!(self.name, "img" | "embed" | "object" | "input" | "marquee") {
            self.push_dimension(css, "hspace", &["margin-left", "margin-right"]);
            self.push_dimension(css, "vspace", &["margin-top", "margin-bottom"]);
        }
        if self.is_image_input() || matches!(self.name, "img" | "object") {
            if let Some(width) = self.attr("border").map(parse_leading_integer) {
                push(css, "border", &format!("{width}px solid"));
            }
        }
        if self.name == "body" {
            // marginwidth/marginheight map to both sides and hide leftmargin/topmargin.
            if self.attr("marginwidth").is_none() {
                self.push_dimension(css, "leftmargin", &["margin-left", "margin-right"]);
            }
            self.push_dimension(css, "marginwidth", &["margin-left", "margin-right"]);
            if self.attr("marginheight").is_none() {
                self.push_dimension(css, "topmargin", &["margin-top", "margin-bottom"]);
            }
            self.push_dimension(css, "marginheight", &["margin-top", "margin-bottom"]);
        }
    }

    fn colors(&self, css: &mut String) {
        let table_part = self.name == "table" || TABLE_CELL_PARTS.contains(&self.name);
        if table_part || matches!(self.name, "body" | "marquee") {
            push_parsed(
                css,
                "background-color",
                self.attr("bgcolor"),
                validate_html_color,
            );
        }
        if table_part || self.name == "body" {
            push_parsed(css, "background-image", self.attr("background"), css_url);
        }
        if self.name == "body" {
            push_parsed(css, "color", self.attr("text"), validate_html_color);
        }
    }

    /// https://html.spec.whatwg.org/multipage/rendering.html#the-align-attribute
    fn alignment(&self, css: &mut String) {
        if TABLE_CELL_PARTS.contains(&self.name) {
            if let Some(value) = self.attr("valign") {
                let lower = value.trim().to_ascii_lowercase();
                if matches!(lower.as_str(), "top" | "middle" | "bottom" | "baseline") {
                    push(css, "vertical-align", &lower);
                }
            }
        }
        let Some(align) = self.attr("align") else {
            return;
        };
        let align = align.trim().to_ascii_lowercase();
        match self.name {
            "table" => match align.as_str() {
                "left" | "right" => push(css, "float", &align),
                "center" => css.push_str("margin-left:auto;margin-right:auto;"),
                _ => {}
            },
            "caption" => {
                if matches!(align.as_str(), "top" | "bottom") {
                    push(css, "caption-side", &align);
                }
            }
            "hr" => match align.as_str() {
                "left" => css.push_str("margin-left:0;margin-right:auto;"),
                "right" => css.push_str("margin-left:auto;margin-right:0;"),
                "center" => css.push_str("margin-left:auto;margin-right:auto;"),
                _ => {}
            },
            "img" | "iframe" | "embed" | "object" => push_replaced_align(css, &align),
            "input" if self.is_image_input() => push_replaced_align(css, &align),
            "marquee" => {}
            _ => self.push_text_align(css, &align),
        }
    }

    fn push_text_align(&self, css: &mut String, align: &str) {
        let aligns_blocks =
            matches!(self.name, "p" | "div") || TABLE_CELL_PARTS.contains(&self.name);
        let value = match (align, aligns_blocks) {
            ("left", true) => "-webkit-left",
            ("right", true) => "-webkit-right",
            ("center" | "middle", true) => "-webkit-center",
            ("left", false) => "left",
            ("right", false) => "right",
            ("center" | "middle", false) | ("absmiddle", true) => "center",
            ("justify", _) => "justify",
            _ => return,
        };
        push(css, "text-align", value);
    }

    fn direction(&self, css: &mut String) {
        if let Some(direction) = own_dir(self.doc, self.node) {
            push(css, "direction", direction);
        }
    }

    fn table(&self, css: &mut String) {
        if let Some(value) = self.attr("border") {
            // A value that is not a number still turns the border on.
            let width = if value.trim().starts_with(|ch: char| ch.is_ascii_digit()) {
                parse_leading_integer(value)
            } else {
                1
            };
            if width > 0 {
                push(css, "border", &format!("{width}px outset"));
            }
        }
        if let Some(color) = self.attr("bordercolor").and_then(validate_html_color) {
            push(css, "border-style", "solid");
            push(css, "border-color", &color);
        }
        if let Some(sides) = self.attr("frame").and_then(frame_sides) {
            push(css, "border-width", "1px");
            push(css, "border-style", sides);
        } else if self.attr("border").is_none() && self.attr("rules").is_some_and(is_rules_keyword)
        {
            push(css, "border-style", "hidden");
        }
        self.push_dimension(css, "cellspacing", &["border-spacing"]);
    }

    fn cell(&self, css: &mut String) {
        if self.attr("nowrap").is_some() {
            push(css, "white-space", "nowrap");
        }
        let padding = table_cellpadding_for(self.doc, self.node);
        push_parsed(css, "padding", padding, validate_html_dimension);
    }

    fn font(&self, css: &mut String) {
        push_parsed(css, "color", self.attr("color"), validate_html_color);
        push_parsed(css, "font-family", self.attr("face"), validate_font_family);
        push_parsed(css, "font-size", self.attr("size"), parse_font_size);
    }

    fn rule(&self, css: &mut String) {
        let color = self.attr("color").and_then(validate_html_color);
        let shade = color.or_else(|| self.attr("noshade").map(|_| "gray".to_owned()));
        if let Some(color) = shade {
            push(css, "border-style", "solid");
            push(css, "border-color", &color);
            push(css, "background-color", &color);
        }
        if let Some(size) = self.attr("size").map(parse_leading_integer) {
            if size <= 1 {
                push(css, "border-bottom-width", "0");
            } else {
                push(css, "height", &format!("{}px", size - 2));
            }
        }
    }

    fn list(&self, css: &mut String) {
        let Some(kind) = self.attr("type") else {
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
        let style = match self.name {
            "ol" => numbering,
            "ul" => bullet,
            _ => numbering.or(bullet),
        };
        if let Some(style) = style {
            push(css, "list-style-type", style);
        }
    }

    fn line_break(&self, css: &mut String) {
        let clear = self.attr("clear").map(str::to_ascii_lowercase);
        match clear.as_deref() {
            Some("all" | "both") => push(css, "clear", "both"),
            Some(side @ ("left" | "right")) => push(css, "clear", side),
            _ => {}
        }
    }
}

fn push_replaced_align(css: &mut String, align: &str) {
    let vertical = match align {
        "left" | "right" => {
            push(css, "float", align);
            "top"
        }
        "top" => "top",
        "texttop" => "text-top",
        "middle" | "center" | "absmiddle" | "abscenter" => "middle",
        "bottom" => "baseline",
        "absbottom" => "bottom",
        _ => return,
    };
    push(css, "vertical-align", vertical);
}

/// Border styles for the sides a table's `frame` attribute shows, in `border-style` order.
fn frame_sides(value: &str) -> Option<&'static str> {
    Some(match value.to_ascii_lowercase().as_str() {
        "void" => "hidden",
        "above" => "solid hidden hidden",
        "below" => "hidden hidden solid",
        "hsides" => "solid hidden",
        "vsides" => "hidden solid",
        "lhs" => "hidden hidden hidden solid",
        "rhs" => "hidden solid hidden hidden",
        "box" | "border" => "solid",
        _ => return None,
    })
}

fn is_rules_keyword(value: &str) -> bool {
    ["none", "groups", "rows", "cols", "all"]
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword))
}

/// Digits at the start of `raw` as an integer, or 0 when there are none.
fn parse_leading_integer(raw: &str) -> u32 {
    let value = raw.trim_start();
    let end = value
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(value.len());
    value[..end].parse().unwrap_or(0)
}

/// `raw` as a quoted CSS `url()`, or `None` when it is empty.
fn css_url(raw: &str) -> Option<String> {
    let url = raw.trim();
    if url.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(url.len() + 7);
    out.push_str("url(\"");
    for ch in url.chars().filter(|ch| !ch.is_control()) {
        if matches!(ch, '"' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push_str("\")");
    Some(out)
}

/// https://html.spec.whatwg.org/multipage/rendering.html#rules-for-parsing-a-legacy-font-size
fn parse_font_size(raw: &str) -> Option<&'static str> {
    const SIZES: [&str; 7] = ["10px", "13px", "16px", "18px", "24px", "32px", "48px"];
    const DEFAULT: i64 = 3;
    let value = raw.trim();
    let digits = value.trim_start_matches(['+', '-']);
    if value.len() - digits.len() > 1 || !digits.starts_with(|ch: char| ch.is_ascii_digit()) {
        return None;
    }
    let number = i64::from(parse_leading_integer(digits));
    let size = match value.as_bytes()[0] {
        b'+' => DEFAULT + number,
        b'-' => DEFAULT - number,
        _ => number,
    };
    Some(SIZES[(size.clamp(1, 7) - 1) as usize])
}

fn html_aspect_ratio_attrs(doc: &Document, node: NodeId) -> Option<(u64, u64)> {
    let width = doc
        .attr(node, &local_name!("width"))
        .and_then(parse_positive_integer_attr)?;
    let height = doc
        .attr(node, &local_name!("height"))
        .and_then(parse_positive_integer_attr)?;
    Some((width, height))
}

fn parse_positive_integer_attr(raw: &str) -> Option<u64> {
    let value = raw.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let parsed: u64 = value.parse().ok()?;
    (parsed > 0).then_some(parsed)
}

fn validate_html_dimension(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty()
        || value
            .bytes()
            .any(|byte| matches!(byte, b';' | b'{' | b'}' | b':'))
    {
        return None;
    }
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == 0 {
        return None;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        let mut end = index + 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end > index + 1 {
            index = end;
        }
    }
    let number = &value[..index];
    let percent = bytes.get(index) == Some(&b'%');
    let mut out = String::with_capacity(number.len() + 3);
    out.push_str(number);
    out.push_str(if percent { "%" } else { "px" });
    Some(out)
}

fn validate_html_color(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    let color = style::servo::attr::parse_legacy_color(value).ok()?;
    let lower = value.to_ascii_lowercase();
    let simple_hex = value.strip_prefix('#').is_some_and(|digits| {
        matches!(digits.len(), 3 | 6) && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    });
    if simple_hex {
        return Some(lower);
    }
    if value.bytes().all(|byte| byte.is_ascii_alphabetic())
        && cssparser::color::parse_named_color(&lower).is_ok()
    {
        return Some(lower);
    }
    if value
        .bytes()
        .any(|byte| byte.is_ascii_whitespace() || (byte.is_ascii_punctuation() && byte != b'#'))
    {
        return None;
    }
    use style_traits::ToCss as _;
    Some(color.to_css_string())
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

pub(crate) fn table_cellpadding_for(doc: &Document, node: NodeId) -> Option<&str> {
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(id) = current {
        if let Some(el) = doc.element(id) {
            if el.ns().is_html() && &**doc.tag_name(el) == "table" {
                return doc.attr(id, &local_name!("cellpadding"));
            }
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body_hints(attrs: &str) -> String {
        let doc = Document::from_html(&format!("<!doctype html><body id=b {attrs}>"));
        let body = doc.get_element_by_id("b").expect("body");
        hint_css(&doc, body, doc.element(body).expect("element")).unwrap_or_default()
    }

    #[test]
    fn body_margin_attributes_map_like_chrome() {
        let attrs = r#"leftmargin="40" topmargin="10" rightmargin="20" bottommargin="30""#;
        let chrome = "margin-left:40px;margin-right:40px;margin-top:10px;margin-bottom:10px;";
        assert_eq!(body_hints(attrs), chrome);
        let attrs = r#"marginwidth="12" leftmargin="40" marginheight="6" topmargin="10""#;
        let wide = "margin-left:12px;margin-right:12px;margin-top:6px;margin-bottom:6px;";
        assert_eq!(body_hints(attrs), wide);
        assert_eq!(
            body_hints(r#"leftmargin="40""#),
            "margin-left:40px;margin-right:40px;"
        );
    }
}
