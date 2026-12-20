// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure Annex B HTML wrapper string helpers over UTF-16 code units.

const QUOT: &[u8] = b"&quot;";
const QUOTE: u16 = b'"' as u16;

fn push_ascii(out: &mut Vec<u16>, text: &str) {
    out.extend(text.bytes().map(u16::from));
}

/// Replaces each `"` in an attribute value with `&quot;` per `CreateHTML`.
pub fn escape_attribute(value: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(value.len());
    push_escaped_attribute(&mut out, value);
    out
}

fn push_escaped_attribute(out: &mut Vec<u16>, value: &[u16]) {
    for &unit in value {
        if unit == QUOTE {
            out.extend(QUOT.iter().map(|&byte| u16::from(byte)));
        } else {
            out.push(unit);
        }
    }
}

fn create_html(tag: &str, attribute: Option<(&str, &[u16])>, content: &[u16]) -> Vec<u16> {
    let mut capacity = content.len().saturating_add(tag.len() * 2 + 5);
    if let Some((name, value)) = attribute {
        capacity = capacity.saturating_add(name.len() + value.len().saturating_mul(6) + 4);
    }
    let mut out = Vec::with_capacity(capacity);
    out.push(u16::from(b'<'));
    push_ascii(&mut out, tag);
    if let Some((name, value)) = attribute {
        out.push(u16::from(b' '));
        push_ascii(&mut out, name);
        push_ascii(&mut out, "=\"");
        push_escaped_attribute(&mut out, value);
        out.push(u16::from(b'"'));
    }
    out.push(u16::from(b'>'));
    out.extend_from_slice(content);
    push_ascii(&mut out, "</");
    push_ascii(&mut out, tag);
    out.push(u16::from(b'>'));
    out
}

/// Implements Annex B `String.prototype.anchor`.
pub fn anchor(content: &[u16], name: &[u16]) -> Vec<u16> {
    create_html("a", Some(("name", name)), content)
}

/// Implements Annex B `String.prototype.big`.
pub fn big(content: &[u16]) -> Vec<u16> {
    create_html("big", None, content)
}

/// Implements Annex B `String.prototype.blink`.
pub fn blink(content: &[u16]) -> Vec<u16> {
    create_html("blink", None, content)
}

/// Implements Annex B `String.prototype.bold`.
pub fn bold(content: &[u16]) -> Vec<u16> {
    create_html("b", None, content)
}

/// Implements Annex B `String.prototype.fixed`.
pub fn fixed(content: &[u16]) -> Vec<u16> {
    create_html("tt", None, content)
}

/// Implements Annex B `String.prototype.fontcolor`.
pub fn fontcolor(content: &[u16], color: &[u16]) -> Vec<u16> {
    create_html("font", Some(("color", color)), content)
}

/// Implements Annex B `String.prototype.fontsize`.
pub fn fontsize(content: &[u16], size: &[u16]) -> Vec<u16> {
    create_html("font", Some(("size", size)), content)
}

/// Implements Annex B `String.prototype.italics`.
pub fn italics(content: &[u16]) -> Vec<u16> {
    create_html("i", None, content)
}

/// Implements Annex B `String.prototype.link`.
pub fn link(content: &[u16], url: &[u16]) -> Vec<u16> {
    create_html("a", Some(("href", url)), content)
}

/// Implements Annex B `String.prototype.small`.
pub fn small(content: &[u16]) -> Vec<u16> {
    create_html("small", None, content)
}

/// Implements Annex B `String.prototype.strike`.
pub fn strike(content: &[u16]) -> Vec<u16> {
    create_html("strike", None, content)
}

/// Implements Annex B `String.prototype.sub`.
pub fn sub(content: &[u16]) -> Vec<u16> {
    create_html("sub", None, content)
}

/// Implements Annex B `String.prototype.sup`.
pub fn sup(content: &[u16]) -> Vec<u16> {
    create_html("sup", None, content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }
    fn t(units: &[u16]) -> String {
        String::from_utf16_lossy(units)
    }
    type Wrap = fn(&[u16]) -> Vec<u16>;
    #[test]
    fn simple_wrappers_match_annex_b_tags() {
        let content = u("x");
        let cases: [(Wrap, &str); 9] = [
            (big, "big"),
            (blink, "blink"),
            (bold, "b"),
            (fixed, "tt"),
            (italics, "i"),
            (small, "small"),
            (strike, "strike"),
            (sub, "sub"),
            (sup, "sup"),
        ];
        for (wrap, tag) in cases {
            assert_eq!(t(&wrap(&content)), format!("<{tag}>x</{tag}>"));
        }
        assert_eq!(t(&bold(&[])), "<b></b>");
    }
    #[test]
    fn attribute_wrappers_escape_only_double_quotes() {
        let content = u("x");
        assert_eq!(
            t(&anchor(&content, &u("a\"b&c<d>"))),
            "<a name=\"a&quot;b&c<d>\">x</a>"
        );
        assert_eq!(t(&link(&content, &u("u\"v"))), "<a href=\"u&quot;v\">x</a>");
        assert_eq!(
            t(&fontcolor(&content, &u("red"))),
            "<font color=\"red\">x</font>"
        );
        assert_eq!(t(&fontsize(&content, &u("7"))), "<font size=\"7\">x</font>");
        assert_eq!(escape_attribute(&u("a\"b&<")), u("a&quot;b&<"));
    }
    #[test]
    fn content_surrogates_and_quotes_roundtrip() {
        let content = [0xD800, b'"' as u16, 0xD83D, 0xDE00];
        let wrapped = anchor(&content, &[b'x' as u16]);
        let prefix = u("<a name=\"x\">");
        assert!(wrapped.starts_with(&prefix));
        assert!(wrapped.ends_with(&u("</a>")));
        assert_eq!(
            wrapped.len(),
            prefix.len() + content.len() + u("</a>").len()
        );
        assert_eq!(
            escape_attribute(&[b'"' as u16, 0xD800]),
            vec![
                b'&' as u16,
                b'q' as u16,
                b'u' as u16,
                b'o' as u16,
                b't' as u16,
                b';' as u16,
                0xD800
            ]
        );
    }
}
