// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Quirks-mode value rewrites and relative URL resolution at declaration indexing.

use std::borrow::Cow;

use super::rule_index::UrlResolver;
use crate::computed::shapes::parse_url;
use crate::limits::StyleLimits;
use crate::properties::ext::value::serialize_string;
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{unescape_css, Token, TokenKind};

/// Rewriting inputs for one declaration block; both off is a no-op.
#[derive(Clone, Copy, Default)]
pub(crate) struct Context<'a> {
    pub quirks: bool,
    pub resolve_url: Option<UrlResolver<'a>>,
}

impl<'a> Context<'a> {
    pub(crate) fn new(
        quirks: bool,
        own: Option<UrlResolver<'a>>,
        fallback: Option<UrlResolver<'a>>,
    ) -> Self {
        Self {
            quirks,
            resolve_url: own.or(fallback),
        }
    }
}

const LENGTH_NAMES: [&str; 34] = [
    "background-position",
    "border-bottom-width",
    "border-left-width",
    "border-right-width",
    "border-top-width",
    "bottom",
    "font-size",
    "height",
    "left",
    "letter-spacing",
    "margin-bottom",
    "margin-left",
    "margin-right",
    "margin-top",
    "mask-position",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "padding-bottom",
    "padding-left",
    "padding-right",
    "padding-top",
    "right",
    "text-indent",
    "top",
    "vertical-align",
    "width",
    "word-spacing",
    "border-spacing",
    "border-width",
    "margin",
    "padding",
    "-webkit-mask-position",
];

const COLOR_NAMES: [&str; 7] = [
    "background-color",
    "border-bottom-color",
    "border-left-color",
    "border-right-color",
    "border-top-color",
    "border-color",
    "color",
];

fn name_in(name: &str, names: &[&str]) -> bool {
    names.iter().any(|entry| name.eq_ignore_ascii_case(entry))
}

fn contains_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn has_image_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.contains(&b'(') && (contains_ci(bytes, b"url(") || contains_ci(bytes, b"image-set("))
}

/// Rewrites one declaration value; borrows unless a token changes.
pub(crate) fn rewrite_decl<'a>(name: &str, value: &'a str, ctx: Context<'_>) -> Cow<'a, str> {
    if value.is_empty() {
        return Cow::Borrowed(value);
    }
    let length = ctx.quirks && name_in(name, &LENGTH_NAMES);
    let clip = ctx.quirks && name.eq_ignore_ascii_case("clip");
    let color = ctx.quirks && name_in(name, &COLOR_NAMES);
    let url = ctx.resolve_url.is_some() && has_image_token(value);
    if !length && !clip && !color && !url {
        return Cow::Borrowed(value);
    }
    let edits = with_tokens(value, &StyleLimits::default(), |tokens| {
        collect_edits(value, tokens, length, clip, color, url, ctx.resolve_url)
    });
    if edits.is_empty() {
        return Cow::Borrowed(value);
    }
    Cow::Owned(apply_edits(value, &edits))
}

/// Rewrites every declaration value in a block, preserving all other source text.
pub(crate) fn rewrite_block<'a>(
    text: &'a str,
    limits: &StyleLimits,
    ctx: Context<'_>,
) -> Cow<'a, str> {
    if !ctx.quirks && ctx.resolve_url.is_none() {
        return Cow::Borrowed(text);
    }
    if !ctx.quirks && !has_image_token(text) {
        return Cow::Borrowed(text);
    }
    let decls = crate::syntax::parse_declaration_list(text, limits);
    let mut edits = Vec::new();
    for decl in &decls {
        let name = decl.name_span.slice(text);
        let value = decl.value_span.slice(text);
        if let Cow::Owned(rewritten) = rewrite_decl(name, value, ctx) {
            edits.push((
                decl.value_span.start as usize,
                decl.value_span.end as usize,
                rewritten,
            ));
        }
    }
    if edits.is_empty() {
        return Cow::Borrowed(text);
    }
    Cow::Owned(apply_edits(text, &edits))
}

fn apply_edits(text: &str, edits: &[(usize, usize, String)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    for (start, end, replacement) in edits {
        if *start < pos || *end > text.len() {
            continue;
        }
        out.push_str(text.get(pos..*start).unwrap_or(""));
        out.push_str(replacement);
        pos = *end;
    }
    out.push_str(text.get(pos..).unwrap_or(""));
    out
}

fn collect_edits(
    text: &str,
    tokens: &[Token],
    length: bool,
    clip: bool,
    color: bool,
    url: bool,
    resolve_url: Option<UrlResolver<'_>>,
) -> Vec<(usize, usize, String)> {
    let skip_quirks = (length || clip || color)
        && tokens
            .iter()
            .any(|token| is_function(text, *token, "var") || is_function(text, *token, "attr"));
    let mut edits = Vec::new();
    let mut depth = 0usize;
    let mut rect_depth = None;
    let mut image_sets: Vec<(usize, bool)> = Vec::new();
    let mut i = 0usize;
    while let Some(&token) = tokens.get(i) {
        let kind = token.kind;
        if kind == TokenKind::Eof {
            break;
        }
        if kind == TokenKind::Whitespace {
            i += 1;
            continue;
        }
        let raw = token.span.slice(text);
        let (start, end) = (token.span.start as usize, token.span.end as usize);
        let at_image_set = image_sets.last().is_some_and(|&(d, _)| d == depth);
        let expect_image = image_sets.last().is_some_and(|&(_, expect)| expect);
        if at_image_set && kind != TokenKind::Comma {
            if let Some(entry) = image_sets.last_mut() {
                entry.1 = false;
            }
        }
        if color && !skip_quirks && depth == 0 {
            let ident = kind == TokenKind::Ident;
            if let Some(replacement) = rewrite_color_token(raw, ident) {
                edits.push((start, end, replacement));
            }
        }
        match kind {
            TokenKind::Url => {
                if url {
                    if let Some(replacement) = rewrite_url(raw, resolve_url) {
                        edits.push((start, end, replacement));
                    }
                }
            }
            TokenKind::Function => {
                let name = function_name(raw);
                if let Some((close, close_end, replacement)) =
                    url_function_edit(text, tokens, i, resolve_url)
                {
                    edits.push((start, close_end, replacement));
                    i = close + 1;
                    continue;
                }
                depth += 1;
                if name.eq_ignore_ascii_case("image-set")
                    || name.eq_ignore_ascii_case("-webkit-image-set")
                {
                    image_sets.push((depth, true));
                } else if clip && name.eq_ignore_ascii_case("rect") {
                    rect_depth = Some(depth);
                }
            }
            TokenKind::LParen => depth += 1,
            TokenKind::RParen => {
                if image_sets.last().is_some_and(|&(d, _)| d == depth) {
                    image_sets.pop();
                }
                if rect_depth == Some(depth) {
                    rect_depth = None;
                }
                depth = depth.saturating_sub(1);
            }
            TokenKind::Comma => {
                if at_image_set {
                    if let Some(entry) = image_sets.last_mut() {
                        entry.1 = true;
                    }
                }
            }
            TokenKind::String => {
                if at_image_set && expect_image && url {
                    if let Some(replacement) = rewrite_image_string(raw, resolve_url) {
                        edits.push((start, end, replacement));
                    }
                }
            }
            TokenKind::Number { .. } => {
                let in_rect = rect_depth == Some(depth);
                if !skip_quirks && ((length && depth == 0) || (clip && in_rect)) {
                    let mut new_value = String::with_capacity(raw.len() + 2);
                    new_value.push_str(raw);
                    new_value.push_str("px");
                    edits.push((start, end, new_value));
                }
            }
            _ => {}
        }
        i += 1;
    }
    edits
}

fn is_function(text: &str, token: Token, name: &str) -> bool {
    token.kind == TokenKind::Function
        && function_name(token.span.slice(text)).eq_ignore_ascii_case(name)
}

fn function_name(raw: &str) -> Cow<'_, str> {
    let name = raw.strip_suffix('(').unwrap_or(raw);
    unescape_css(name)
}

fn url_function_edit(
    text: &str,
    tokens: &[Token],
    start: usize,
    resolve_url: Option<UrlResolver<'_>>,
) -> Option<(usize, usize, String)> {
    let token = *tokens.get(start)?;
    let name = function_name(token.span.slice(text));
    if !name.eq_ignore_ascii_case("url") {
        return None;
    }
    let (close, slice) = url_call(text, tokens, start)?;
    let replacement = rewrite_url(slice, resolve_url)?;
    let close_end = tokens.get(close)?.span.end as usize;
    Some((close, close_end, replacement))
}

fn url_call<'a>(text: &'a str, tokens: &[Token], start: usize) -> Option<(usize, &'a str)> {
    let first = tokens.get(start)?;
    let mut i = start + 1;
    while let Some(token) = tokens.get(i) {
        match token.kind {
            TokenKind::RParen => {
                let slice = text.get(first.span.start as usize..token.span.end as usize)?;
                return Some((i, slice));
            }
            TokenKind::Eof => return None,
            _ => i += 1,
        }
    }
    None
}

fn resolve_absolute(resolve: UrlResolver<'_>, url: &str) -> Option<String> {
    if url.is_empty() || url.starts_with('#') {
        return None;
    }
    resolve(url)
}

fn rewrite_url(token: &str, resolve: Option<UrlResolver<'_>>) -> Option<String> {
    let resolve = resolve?;
    let url = parse_url(token)?;
    let absolute = resolve_absolute(resolve, &url)?;
    let mut out = String::from("url(");
    serialize_string(&absolute, &mut out);
    out.push(')');
    Some(out)
}

fn decode_string_token(raw: &str) -> Option<Cow<'_, str>> {
    let quote = *raw.as_bytes().first()?;
    if !matches!(quote, b'"' | b'\'') || raw.as_bytes().last() != Some(&quote) {
        return None;
    }
    let inner = raw.get(1..raw.len().checked_sub(1)?)?;
    Some(unescape_css(inner))
}

fn rewrite_image_string(raw: &str, resolve: Option<UrlResolver<'_>>) -> Option<String> {
    let resolve = resolve?;
    let url = decode_string_token(raw)?;
    let absolute = resolve_absolute(resolve, &url)?;
    let mut out = String::new();
    serialize_string(&absolute, &mut out);
    Some(out)
}

fn is_exponent_number(bytes: &[u8]) -> bool {
    let Some(pos) = bytes.iter().position(|&b| b == b'e' || b == b'E') else {
        return false;
    };
    pos > 0
        && pos + 1 < bytes.len()
        && bytes[..pos].iter().all(u8::is_ascii_digit)
        && bytes[pos + 1..].iter().all(u8::is_ascii_digit)
}

fn rewrite_color_token(raw: &str, ident: bool) -> Option<String> {
    let bytes = raw.as_bytes();
    if ident {
        if bytes.len() != 3 && bytes.len() != 6 {
            return None;
        }
        if !bytes.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let mut out = String::with_capacity(7);
        out.push('#');
        if bytes.len() == 3 {
            for &byte in bytes {
                out.push(byte as char);
                out.push(byte as char);
            }
        } else {
            out.push_str(raw);
        }
        return Some(out);
    }
    if !bytes.first().is_some_and(u8::is_ascii_digit) || bytes.len() > 6 {
        return None;
    }
    if !bytes.iter().all(u8::is_ascii_hexdigit) || is_exponent_number(bytes) {
        return None;
    }
    let mut out = String::with_capacity(7);
    out.push('#');
    for _ in 0..(6 - bytes.len()) {
        out.push('0');
    }
    out.push_str(raw);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quirks(name: &str, value: &str) -> String {
        let ctx = Context {
            quirks: true,
            resolve_url: None,
        };
        rewrite_decl(name, value, ctx).into_owned()
    }

    fn resolved(name: &str, value: &str) -> String {
        let resolve = |url: &str| Some(format!("https://ex.com/{url}"));
        let resolve: UrlResolver<'_> = &resolve;
        let ctx = Context {
            quirks: false,
            resolve_url: Some(resolve),
        };
        rewrite_decl(name, value, ctx).into_owned()
    }

    #[test]
    fn unitless_lengths_become_px_for_listed_names_only() {
        assert_eq!(quirks("width", "10"), "10px");
        assert_eq!(quirks("margin", "0 10"), "0px 10px");
        assert_eq!(quirks("height", "-1.5e2"), "-1.5e2px");
        assert_eq!(quirks("font-size", "12"), "12px");
        assert_eq!(quirks("background-position", "10 20"), "10px 20px");
        assert_eq!(quirks("border-width", "2"), "2px");
        assert_eq!(quirks("border", "5 solid"), "5 solid");
        assert_eq!(quirks("line-height", "10"), "10");
        assert_eq!(quirks("margin-block", "10"), "10");
        assert_eq!(quirks("width", "10px"), "10px");
        assert_eq!(quirks("width", "10%"), "10%");
        assert_eq!(quirks("width", "calc(1 + 2)"), "calc(1 + 2)");
    }

    #[test]
    fn clip_rewrites_only_rect_arguments() {
        assert_eq!(
            quirks("clip", "rect(0, 10, 20, 30)"),
            "rect(0px, 10px, 20px, 30px)"
        );
        assert_eq!(quirks("clip", "10"), "10");
        assert_eq!(
            quirks("clip", "rect(calc(1 + 2), 10, 20, 30)"),
            "rect(calc(1 + 2), 10px, 20px, 30px)"
        );
    }

    #[test]
    fn hashless_colors_follow_chrome() {
        assert_eq!(quirks("color", "123"), "#000123");
        assert_eq!(quirks("color", "1234"), "#001234");
        assert_eq!(quirks("color", "1"), "#000001");
        assert_eq!(quirks("color", "12a"), "#00012a");
        assert_eq!(quirks("color", "0ff"), "#0000ff");
        assert_eq!(quirks("color", "abc"), "#aabbcc");
        assert_eq!(quirks("color", "000001"), "#000001");
        assert_eq!(quirks("border-color", "123 456"), "#000123 #000456");
        assert_eq!(quirks("background-color", "abc"), "#aabbcc");
        for rejected in ["12345678", "1e3", "1e3456", "12e456", "1.5", "fffff", "-12"] {
            assert_eq!(quirks("color", rejected), rejected, "{rejected}");
        }
        assert_eq!(quirks("background", "123"), "123");
    }

    #[test]
    fn quirks_skip_substitution_values() {
        assert_eq!(quirks("width", "var(--w)"), "var(--w)");
        assert_eq!(quirks("color", "123 var(--c)"), "123 var(--c)");
        assert_eq!(quirks("color", "attr(data-c)"), "attr(data-c)");
    }

    #[test]
    fn urls_resolve_in_tokens_and_image_set_strings() {
        assert_eq!(
            resolved("background-image", "url(a.png)"),
            "url(\"https://ex.com/a.png\")"
        );
        assert_eq!(
            resolved("background-image", "URL('a.png')"),
            "url(\"https://ex.com/a.png\")"
        );
        assert_eq!(resolved("background-image", "url()"), "url()");
        assert_eq!(resolved("background-image", "url(#x)"), "url(#x)");
        assert_eq!(
            resolved("background-image", "image-set(\"a.png\" 1x, url(b.png) 2x)"),
            "image-set(\"https://ex.com/a.png\" 1x, url(\"https://ex.com/b.png\") 2x)"
        );
        assert_eq!(
            resolved(
                "background-image",
                "image-set(\"a.png\" 1x type(\"image/png\"))"
            ),
            "image-set(\"https://ex.com/a.png\" 1x type(\"image/png\"))"
        );
        assert_eq!(
            resolved("--u", "url(a.png)"),
            "url(\"https://ex.com/a.png\")"
        );
        assert_eq!(resolved("content", "\"url(a.png)\""), "\"url(a.png)\"");
        assert_eq!(
            resolved("background-image", "url(a.png) /* url(b.png) */"),
            "url(\"https://ex.com/a.png\") /* url(b.png) */"
        );
    }

    #[test]
    fn context_without_features_borrows() {
        let value = "url(a.png)";
        let borrowed = rewrite_decl("background-image", value, Context::default());
        assert!(matches!(borrowed, Cow::Borrowed(_)));
    }
}
