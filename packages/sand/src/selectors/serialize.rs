// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canonical selector text, as CSSOM serializes selectors.

use std::fmt::Write as _;

use crate::limits::StyleLimits;
use crate::properties::ext::value::{serialize_identifier, serialize_string};
use crate::syntax::{tokenize, unescape_css, Token, TokenKind};

use super::{AnPlusB, PseudoClass, SelectorOp};

/// Canonical CSS text of a selector list.
pub fn serialize_selector_list(src: &str) -> String {
    let mut out = String::new();
    write_selector_list(src, &mut out);
    out
}

/// Writes a selector list as CSSOM serializes it.
pub fn write_selector_list(src: &str, out: &mut String) {
    let tokens = tokens_of(src);
    write_list(src, &tokens, out);
}

/// Canonical CSS text of one complex selector.
pub fn serialize_selector(src: &str) -> String {
    let mut out = String::new();
    write_selector(src, &mut out);
    out
}

/// Writes one complex selector as CSSOM serializes it.
pub fn write_selector(src: &str, out: &mut String) {
    let tokens = tokens_of(src);
    write_complex(src, &tokens, out);
}

fn tokens_of(src: &str) -> Vec<Token> {
    let mut tokens = tokenize(src, &StyleLimits::default());
    tokens.pop();
    tokens
}

fn token_text<'a>(src: &'a str, tok: &Token) -> &'a str {
    tok.span.slice(src)
}

fn is_ws(tok: &Token) -> bool {
    matches!(tok.kind, TokenKind::Whitespace)
}

fn trim_ws(mut tokens: &[Token]) -> &[Token] {
    while tokens.first().is_some_and(is_ws) {
        tokens = &tokens[1..];
    }
    while tokens.last().is_some_and(is_ws) {
        tokens = &tokens[..tokens.len() - 1];
    }
    tokens
}

fn skip_ws(tokens: &[Token], mut index: usize) -> usize {
    while tokens.get(index).is_some_and(is_ws) {
        index += 1;
    }
    index
}

fn write_list(src: &str, tokens: &[Token], out: &mut String) {
    let mut start = 0;
    let mut depth = 0usize;
    for (index, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokenKind::Function | TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RParen | TokenKind::RBracket => depth = depth.saturating_sub(1),
            TokenKind::Comma if depth == 0 => {
                write_complex(src, trim_ws(&tokens[start..index]), out);
                out.push_str(", ");
                start = index + 1;
            }
            _ => {}
        }
    }
    write_complex(src, trim_ws(&tokens[start..]), out);
}

fn is_combinator(tok: &Token) -> Option<&'static str> {
    match tok.kind {
        TokenKind::Delim('>') => Some(">"),
        TokenKind::Delim('+') => Some("+"),
        TokenKind::Delim('~') => Some("~"),
        _ => None,
    }
}

fn compound_end(tokens: &[Token], start: usize) -> usize {
    let mut depth = 0usize;
    let mut index = start;
    while index < tokens.len() {
        match tokens[index].kind {
            TokenKind::Function | TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RParen | TokenKind::RBracket => depth = depth.saturating_sub(1),
            TokenKind::Whitespace if depth == 0 => break,
            TokenKind::Delim('>' | '+' | '~') if depth == 0 => break,
            _ => {}
        }
        index += 1;
    }
    index
}

fn write_complex(src: &str, tokens: &[Token], out: &mut String) {
    let tokens = trim_ws(tokens);
    let mut index = 0;
    let mut pending: Option<&'static str> = None;
    let mut first = true;
    while index < tokens.len() {
        let ws_start = index;
        index = skip_ws(tokens, index);
        if index >= tokens.len() {
            break;
        }
        if let Some(comb) = is_combinator(&tokens[index]) {
            pending = Some(comb);
            index += 1;
            continue;
        }
        let end = compound_end(tokens, index);
        if first {
            if let Some(comb) = pending.take() {
                out.push_str(comb);
                out.push(' ');
            }
        } else if let Some(comb) = pending.take() {
            out.push(' ');
            out.push_str(comb);
            out.push(' ');
        } else if index > ws_start {
            out.push(' ');
        }
        first = false;
        write_compound(src, &tokens[index..end], out);
        index = end;
    }
}

fn write_compound(src: &str, tokens: &[Token], out: &mut String) {
    let mut index = 0;
    while index < tokens.len() {
        let tok = &tokens[index];
        match tok.kind {
            TokenKind::Hash { is_id: true } => {
                let name = token_text(src, tok).trim_start_matches('#');
                out.push('#');
                serialize_identifier(&unescape_css(name), out);
                index += 1;
            }
            TokenKind::Delim('.') => {
                out.push('.');
                index += 1;
                if let Some(next) = tokens.get(index) {
                    write_ident(src, next, out);
                    index += 1;
                }
            }
            TokenKind::LBracket => {
                let close = closing(tokens, index, TokenKind::RBracket);
                write_attr(src, &tokens[index + 1..close], out);
                index = close + 1;
            }
            TokenKind::Colon => index = write_pseudo(src, tokens, index, out),
            TokenKind::Ident | TokenKind::Delim('*') | TokenKind::Delim('|') => {
                index = write_type(src, tokens, index, out);
            }
            _ => {
                out.push_str(token_text(src, tok));
                index += 1;
            }
        }
    }
}

fn write_ident(src: &str, tok: &Token, out: &mut String) {
    serialize_identifier(&unescape_css(token_text(src, tok)), out);
}

fn write_string_token(src: &str, tok: &Token, out: &mut String) {
    let raw = token_text(src, tok);
    let inner = raw.get(1..raw.len().saturating_sub(1)).unwrap_or("");
    serialize_string(&unescape_css(inner), out);
}

fn write_prefix(src: &str, tokens: &[Token], index: usize, out: &mut String) -> (usize, bool) {
    let next = tokens.get(index + 1).map(|tok| tok.kind);
    match tokens.get(index).map(|tok| tok.kind) {
        Some(TokenKind::Delim('|')) => {
            out.push('|');
            (index + 1, true)
        }
        Some(TokenKind::Delim('*')) if next == Some(TokenKind::Delim('|')) => {
            out.push_str("*|");
            (index + 2, true)
        }
        Some(TokenKind::Ident)
            if next == Some(TokenKind::Delim('|'))
                && matches!(
                    tokens.get(index + 2).map(|tok| tok.kind),
                    Some(TokenKind::Ident | TokenKind::Delim('*'))
                ) =>
        {
            write_ident(src, &tokens[index], out);
            out.push('|');
            (index + 2, true)
        }
        _ => (index, false),
    }
}

fn write_type(src: &str, tokens: &[Token], index: usize, out: &mut String) -> usize {
    let (index, prefixed) = write_prefix(src, tokens, index, out);
    let tok = &tokens[index];
    if matches!(tok.kind, TokenKind::Delim('*')) {
        if prefixed || index + 1 == tokens.len() {
            out.push('*');
        }
    } else {
        write_ident(src, tok, out);
    }
    index + 1
}

fn closing(tokens: &[Token], open: usize, close: TokenKind) -> usize {
    let mut depth = 0usize;
    for (index, tok) in tokens.iter().enumerate().skip(open) {
        if tok.kind == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return index;
            }
        } else if matches!(
            tok.kind,
            TokenKind::Function | TokenKind::LParen | TokenKind::LBracket
        ) {
            depth += 1;
        }
    }
    tokens.len()
}

fn write_attr(src: &str, tokens: &[Token], out: &mut String) {
    let tokens = trim_ws(tokens);
    out.push('[');
    let (mut index, _) = write_prefix(src, tokens, 0, out);
    if let Some(tok) = tokens.get(index) {
        write_ident(src, tok, out);
        index += 1;
    }
    index = skip_ws(tokens, index);
    if index >= tokens.len() {
        out.push(']');
        return;
    }
    let op = token_text(src, &tokens[index]);
    out.push_str(op);
    if op != "=" {
        index += 1;
        out.push_str(token_text(src, &tokens[index]));
    }
    index = skip_ws(tokens, index + 1);
    let tok = &tokens[index];
    if matches!(tok.kind, TokenKind::String) {
        write_string_token(src, tok, out);
    } else {
        serialize_string(&unescape_css(token_text(src, tok)), out);
    }
    index = skip_ws(tokens, index + 1);
    if let Some(flag) = tokens.get(index) {
        let flag = unescape_css(token_text(src, flag)).to_ascii_lowercase();
        if flag == "i" || flag == "s" {
            out.push(' ');
            out.push_str(&flag);
        }
    }
    out.push(']');
}

fn write_pseudo(src: &str, tokens: &[Token], index: usize, out: &mut String) -> usize {
    let mut cursor = index + 1;
    let double = matches!(
        tokens.get(cursor).map(|tok| tok.kind),
        Some(TokenKind::Colon)
    );
    cursor += usize::from(double);
    let Some(tok) = tokens.get(cursor) else {
        out.push(':');
        return index + 1;
    };
    let functional = matches!(tok.kind, TokenKind::Function);
    let raw = token_text(src, tok);
    let raw = if functional {
        raw.strip_suffix('(').unwrap_or(raw)
    } else {
        raw
    };
    let name = unescape_css(raw).to_ascii_lowercase();
    let legacy = !double
        && matches!(
            name.as_str(),
            "before" | "after" | "first-line" | "first-letter"
        );
    out.push_str(if double || legacy { "::" } else { ":" });
    out.push_str(&name);
    if !functional {
        return cursor + 1;
    }
    let close = closing(tokens, cursor, TokenKind::RParen);
    let inner = trim_ws(&tokens[cursor + 1..close]);
    out.push('(');
    let list = if double {
        matches!(name.as_str(), "slotted" | "cue")
    } else {
        matches!(
            name.as_str(),
            "is" | "where" | "not" | "has" | "-webkit-any" | "host" | "host-context"
        )
    };
    if list {
        write_list(src, inner, out);
    } else if !double && name.starts_with("nth-") {
        write_nth(src, inner, out);
    } else {
        write_generic(src, inner, out);
    }
    out.push(')');
    close + 1
}

fn write_generic(src: &str, tokens: &[Token], out: &mut String) {
    let mut wrote = false;
    let mut space = false;
    for tok in trim_ws(tokens) {
        if is_ws(tok) {
            space = true;
            continue;
        }
        if space && wrote {
            out.push(' ');
        }
        space = false;
        wrote = true;
        match tok.kind {
            TokenKind::Ident => write_ident(src, tok, out),
            TokenKind::String => write_string_token(src, tok, out),
            _ => out.push_str(token_text(src, tok)),
        }
    }
}

fn write_nth(src: &str, tokens: &[Token], out: &mut String) {
    let tokens = trim_ws(tokens);
    let of_at = tokens.iter().position(|tok| {
        matches!(tok.kind, TokenKind::Ident)
            && unescape_css(token_text(src, tok)).eq_ignore_ascii_case("of")
    });
    let split = of_at.unwrap_or(tokens.len());
    let anb = trim_ws(&tokens[..split]);
    match parse_anb(src, anb) {
        Some(value) => write_anb(value, out),
        None => write_generic(src, anb, out),
    }
    if let Some(index) = of_at {
        out.push_str(" of ");
        write_list(src, trim_ws(&tokens[index + 1..]), out);
    }
}

fn parse_anb(src: &str, tokens: &[Token]) -> Option<AnPlusB> {
    let first = tokens.first()?;
    let last = tokens.last()?;
    let text = src.get(first.span.start as usize..last.span.end as usize)?;
    let input = format!(":nth-child({text})");
    let list = super::parse_selector_list(&input, &StyleLimits::default()).ok()?;
    let selector = list.selectors.first()?;
    selector.ops.iter().find_map(|op| match op {
        SelectorOp::Pseudo(PseudoClass::Nth(nth)) => Some(nth.anb),
        _ => None,
    })
}

fn write_anb(anb: AnPlusB, out: &mut String) {
    if anb.a == 0 {
        let _ = write!(out, "{}", anb.b);
        return;
    }
    match anb.a {
        1 => out.push('n'),
        -1 => out.push_str("-n"),
        a => {
            let _ = write!(out, "{a}n");
        }
    }
    if anb.b != 0 {
        let _ = write!(out, "{:+}", anb.b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::StyleLimits;
    use crate::selectors::{parse_selector_list_with_namespaces, NamespaceMap};

    #[test]
    fn serializes_canonical_selector_text_and_round_trips() {
        let limits = StyleLimits::default();
        let namespaces =
            NamespaceMap::from_declarations(None, &[("ns".to_string(), "urn:ns".to_string())]);
        let cases = [
            ("*", "*"),
            ("div.foo#bar", "div.foo#bar"),
            ("div > p + a ~ span", "div > p + a ~ span"),
            ("div p", "div p"),
            ("[att]", "[att]"),
            ("[att=val]", "[att=\"val\"]"),
            ("[att~=val]", "[att~=\"val\"]"),
            ("[att|=val]", "[att|=\"val\"]"),
            ("[att^=val]", "[att^=\"val\"]"),
            ("[att$=val]", "[att$=\"val\"]"),
            ("[att*=val]", "[att*=\"val\"]"),
            ("[att=\"val\" i]", "[att=\"val\" i]"),
            ("a:hover:focus", "a:hover:focus"),
            (":not(.a, .b)", ":not(.a, .b)"),
            (":where(.a)", ":where(.a)"),
            (":nth-child(odd)", ":nth-child(2n+1)"),
            (":nth-child(even of .a, .b)", ":nth-child(2n of .a, .b)"),
            (":nth-child(+3n-0)", ":nth-child(3n)"),
            (":nth-child(2n+1 of .foo)", ":nth-child(2n+1 of .foo)"),
            (":nth-of-type(-n+3)", ":nth-of-type(-n+3)"),
            ("p::before", "p::before"),
            ("p:before", "p::before"),
            ("p::first-letter", "p::first-letter"),
            ("::part(foo)", "::part(foo)"),
            ("::part(a b)", "::part(a b)"),
            ("::part(foo)::before", "::part(foo)::before"),
            ("::cue(b)", "::cue(b)"),
            ("::slotted(x)", "::slotted(x)"),
            (":has(> .a)", ":has(> .a)"),
            (":has(> a)", ":has(> a)"),
            (":has(.a)", ":has(.a)"),
            (":is(.a, .b)", ":is(.a, .b)"),
            (":lang(en)", ":lang(en)"),
            (":dir(rtl)", ":dir(rtl)"),
            ("ns|a", "ns|a"),
            ("*|*", "*|*"),
            ("*.a", ".a"),
            (".a\\:b", ".a\\:b"),
            (".\\31 a", ".\\31 a"),
            ("#\\31 23", "#\\31 23"),
        ];
        for (input, expected) in cases {
            parse_selector_list_with_namespaces(input, &limits, &namespaces).expect(input);
            let text = serialize_selector_list(input);
            assert_eq!(text, expected, "{input}");
            parse_selector_list_with_namespaces(&text, &limits, &namespaces).expect(&text);
            assert_eq!(serialize_selector_list(&text), text, "{input}");
        }
    }
}
