// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Image value parsing shared by properties that still accept images.

use super::shapes::{function, parse_url, split_tokens, Sep};
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::{closer_delim, opener_closer};
use crate::syntax::TokenKind;
use crate::values::calc::EvalContext;

#[derive(Clone, Debug, PartialEq)]
pub enum BgImage {
    None,
    Url(String),
    Raw(String),
}
#[cold]
#[inline(never)]
pub fn parse_background_images(
    input: &str,
    _ctx: &EvalContext,
    _dark_mode: bool,
    limits: &StyleLimits,
) -> Option<Vec<BgImage>> {
    let trimmed = input.trim_ascii();
    (!trimmed.is_empty()).then_some(())?;
    let mut images = Vec::new();
    for layer in split_tokens(trimmed, Sep::Comma, limits, false)? {
        images.push(bg_layer(layer, limits)?);
    }
    Some(images)
}
pub(crate) fn trim_unescaped_end(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        let mut slashes = 0usize;
        let mut at = end - 1;
        while at > 0 && bytes[at - 1] == b'\\' {
            slashes += 1;
            at -= 1;
        }
        if slashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    s.get(..end).unwrap_or(s)
}
fn wrapped(prefix: &str, body: &str, suffix: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + body.len() + suffix.len());
    out.push_str(prefix);
    out.push_str(body);
    out.push_str(suffix);
    out
}
#[cold]
#[inline(never)]
fn bg_layer(layer: &str, limits: &StyleLimits) -> Option<BgImage> {
    let s = layer.trim_ascii();
    if crate::ascii::eq_ci(s, "none") {
        return Some(BgImage::None);
    }
    if let Some(url) = parse_url(s) {
        return Some(BgImage::Url(url));
    }
    let (name, args) = function(s)?;
    if crate::ascii::eq_ci(name, "image-set") || crate::ascii::eq_ci(name, "-webkit-image-set") {
        return parse_image_set(args, limits);
    }
    None
}
fn has_res_unit(s: &str) -> bool {
    ["dppx", "dpi", "dpcm"].iter().any(|u| s.contains(u))
        || s.as_bytes()
            .windows(2)
            .any(|w| matches!(w, [a, b] if a.is_ascii_digit() && *b == b'x'))
}
fn spaced_op(b: &[u8], i: usize) -> bool {
    i > 0 && b.get(i - 1) == Some(&b' ') && b.get(i + 1) == Some(&b' ')
}
#[cold]
#[inline(never)]
fn is_calc_resolution(inner: &str) -> bool {
    if !has_res_unit(inner) {
        return false;
    }
    let b = inner.as_bytes();
    let (mut depth, mut start, mut i) = (0usize, 0usize, 0usize);
    while i < b.len() {
        let Some(&byte) = b.get(i) else {
            break;
        };
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'+' | b'-' if depth == 0 && spaced_op(b, i) => {
                let Some(p) = inner.get(start..i) else {
                    return false;
                };
                let p = p.trim_ascii();
                if !p.is_empty() && !has_res_unit(p) {
                    return false;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let Some(tail) = inner.get(start..) else {
        return false;
    };
    let tail = tail.trim_ascii();
    tail.is_empty() || has_res_unit(tail)
}
fn is_resolution(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if let Some(inner) = low.strip_prefix("calc(").and_then(|s| s.strip_suffix(')')) {
        return is_calc_resolution(inner);
    }
    ["dppx", "dpi", "dpcm", "x"].iter().any(|suf| {
        low.strip_suffix(suf)
            .and_then(crate::ascii::parse_css_f32)
            .is_some_and(|v| v.is_finite() && v >= 0.0)
    })
}
/// True when `text` is one balanced function token with no bad string or url, so it
/// can be written after a property name without escaping into the next rule.
#[cold]
#[inline(never)]
fn is_complete_function(text: &str, limits: &StyleLimits) -> bool {
    if text.contains('\0') {
        return false;
    }
    crate::syntax::tokenizer::with_tokens(text, limits, |tokens| {
        let Some((eof, body)) = tokens.split_last() else {
            return false;
        };
        if eof.kind != TokenKind::Eof {
            return false;
        }
        let mut stack: Vec<u8> = Vec::new();
        for (index, token) in body.iter().enumerate() {
            match token.kind {
                TokenKind::BadString | TokenKind::BadUrl => return false,
                kind => {
                    if let Some(closer) = opener_closer(kind) {
                        stack.push(closer);
                    } else if let Some(delim) = closer_delim(kind) {
                        if stack.pop() != Some(delim) {
                            return false;
                        }
                    }
                }
            }
            if stack.is_empty() && index + 1 != body.len() {
                return false;
            }
        }
        stack.is_empty()
    })
}
/// True when `tok` is exactly one complete quoted string token; a probe token after it
/// must still be seen, which an unterminated string would swallow.
#[cold]
#[inline(never)]
fn is_single_quoted_str(tok: &str, limits: &StyleLimits) -> bool {
    let mut probe = String::with_capacity(tok.len() + 1);
    probe.push_str(tok);
    probe.push(';');
    crate::syntax::tokenizer::with_tokens(&probe, limits, |tokens| {
        matches!(tokens, [string, semicolon, eof]
            if string.kind == TokenKind::String
                && string.span.start == 0
                && string.span.end as usize == tok.len()
                && semicolon.kind == TokenKind::Semicolon
                && eof.kind == TokenKind::Eof)
    })
}
fn is_image_set_item_image(tok: &str, limits: &StyleLimits) -> bool {
    is_single_quoted_str(tok, limits) || parse_url(tok).is_some()
}
fn is_type_fn(tok: &str, limits: &StyleLimits) -> bool {
    function(tok).is_some_and(|(n, a)| {
        crate::ascii::eq_ci(n, "type") && is_single_quoted_str(a.trim_ascii(), limits)
    })
}
#[cold]
#[inline(never)]
fn parse_image_set(args: &str, limits: &StyleLimits) -> Option<BgImage> {
    let items = split_tokens(args, Sep::Comma, limits, false)?;
    if items.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(args.len() + 16);
    out.push_str("image-set(");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        let toks = split_tokens(item, Sep::Whitespace, limits, false)?;
        let &first = toks.first()?;
        if toks.len() > 3 || !is_image_set_item_image(first, limits) {
            return None;
        }
        if is_single_quoted_str(first, limits) {
            out.push_str("url(");
            out.push_str(first);
            out.push(')');
        } else {
            out.push_str(first);
        }
        let (mut has_res, mut has_type) = (false, false);
        for &tok in toks.get(1..).unwrap_or(&[]) {
            if !has_res && is_resolution(tok) {
                has_res = true;
                out.push(' ');
                out.push_str(&canon_resolution(tok));
            } else if !has_type && is_type_fn(tok, limits) {
                has_type = true;
                out.push(' ');
                out.push_str(tok);
            } else {
                return None;
            }
        }
    }
    out.push(')');
    is_complete_function(&out, limits).then_some(BgImage::Raw(out))
}
fn canon_resolution(tok: &str) -> String {
    let lower = tok.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix('x').filter(|_| !lower.ends_with("dppx")) {
        return wrapped("", num, "dppx");
    }
    tok.to_owned()
}
