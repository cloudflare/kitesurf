// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS that Stylo's Servo build mishandles: legacy vendor pseudo-element rewrites applied before
//! Stylo parses a sheet, and the `@counter-style` rules it drops.

use cssparser::{
    AtRuleParser, BasicParseErrorKind, CowRcStr, ParseError, Parser, ParserState,
    QualifiedRuleParser, StyleSheetParser,
};
use style::counter_style::parse_counter_style_name_definition;

const THUMB_PSEUDOS: [&str; 2] = ["::-webkit-slider-thumb", "::-moz-range-thumb"];
const COUNTER_STYLE_AT_RULE: &[u8] = b"counter-style";
const MAX_COUNTER_STYLE_RULES: usize = 256;

/// Returns `None` when the sheet needs no rewrite, otherwise the original CSS with
/// synthesized `accent-color` rules appended.
pub fn rewrite_legacy_widget_pseudo_rules(css: &str) -> Option<String> {
    if !THUMB_PSEUDOS.iter().any(|pseudo| css.contains(pseudo)) {
        return None;
    }
    let mut extra = String::new();
    let bytes = css.as_bytes();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                let selector = css[seg_start..i].trim();
                if selector.starts_with('@') {
                    seg_start = i + 1;
                    i += 1;
                    continue;
                }
                let body_start = i + 1;
                let Some(rel_end) = css[body_start..].find('}') else {
                    break;
                };
                let body = &css[body_start..body_start + rel_end];
                process_rule(selector, body, &mut extra);
                i = body_start + rel_end + 1;
                seg_start = i;
            }
            b'}' => {
                seg_start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if extra.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(css.len() + extra.len());
    out.push_str(css);
    out.push_str(&extra);
    Some(out)
}

fn process_rule(selector_list: &str, body: &str, extra: &mut String) {
    let mut stripped: Vec<String> = Vec::new();
    for sel in selector_list.split(',') {
        let sel = sel.trim();
        for pseudo in THUMB_PSEUDOS {
            if let Some(pos) = sel.find(pseudo) {
                let mut s = String::with_capacity(sel.len());
                s.push_str(&sel[..pos]);
                s.push_str(&sel[pos + pseudo.len()..]);
                let s = s.trim();
                if !s.is_empty() {
                    stripped.push(s.to_string());
                }
                break;
            }
        }
    }
    if stripped.is_empty() {
        return;
    }
    let Some(color) = extract_background_color(body) else {
        return;
    };
    extra.push('\n');
    extra.push_str(&stripped.join(", "));
    extra.push_str(" { accent-color: ");
    extra.push_str(color);
    extra.push_str("; }");
}

/// Pull a usable color out of a thumb rule body.
fn extract_background_color(body: &str) -> Option<&str> {
    let mut shorthand: Option<&str> = None;
    for decl in body.split(';') {
        let Some((prop, value)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop.trim();
        let value = value.trim().trim_end_matches("!important").trim();
        if value.is_empty() {
            continue;
        }
        if prop.eq_ignore_ascii_case("background-color") {
            return Some(value);
        }
        if prop.eq_ignore_ascii_case("background")
            && !value.contains("url(")
            && !value.contains("gradient")
            && !value.contains(' ')
        {
            shorthand = Some(value);
        }
    }
    shorthand
}

/// The top-level `@counter-style` rules of `css` in source order: the target of a rule that only
/// says `system: extends <name>`, or `None` to tombstone a rule with anything else.
pub(crate) fn counter_style_aliases(css: &str) -> Box<[(String, Option<String>)]> {
    let mentioned = css.split('@').skip(1).any(|after| {
        after
            .as_bytes()
            .get(..COUNTER_STYLE_AT_RULE.len())
            .is_some_and(|name| name.eq_ignore_ascii_case(COUNTER_STYLE_AT_RULE))
    });
    if !mentioned {
        return Box::default();
    }
    let mut input = Parser::new(css);
    let mut rules = AliasRuleParser;
    StyleSheetParser::new(&mut input, &mut rules)
        .flatten()
        .take(MAX_COUNTER_STYLE_RULES)
        .collect()
}

struct AliasRuleParser;

impl<'i> AtRuleParser<'i> for AliasRuleParser {
    type Prelude = String;
    type AtRule = (String, Option<String>);
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<String, ParseError<()>> {
        let invalid = || ParseError::from_basic_kind(BasicParseErrorKind::AtRuleInvalid);
        if !name.eq_ignore_ascii_case("counter-style") {
            return Err(invalid());
        }
        let name = parse_counter_style_name_definition(input).map_err(|_| invalid())?;
        Ok(name.0.to_string())
    }

    fn parse_block(
        &mut self,
        name: String,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::AtRule, ParseError<()>> {
        let base = input.try_parse(parse_extends_only).ok();
        while input.next().is_ok() {}
        Ok((name, base))
    }
}

impl QualifiedRuleParser<'_> for AliasRuleParser {
    type Prelude = ();
    type QualifiedRule = (String, Option<String>);
    type Error = ();
}

fn parse_extends_only(input: &mut Parser<'_>) -> Result<String, ParseError<()>> {
    input.expect_ident_matching("system")?;
    input.expect_colon()?;
    input.expect_ident_matching("extends")?;
    let base = input.expect_ident()?.to_string();
    let _ = input.try_parse(|input| input.expect_semicolon());
    input.expect_exhausted()?;
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::counter_style_aliases;

    #[test]
    fn counter_style_aliases_keep_extends_rules_and_tombstone_the_rest() {
        let rules = counter_style_aliases(
            r#"@counter-style my-circle { system: extends circle; }
            @COUNTER-STYLE Lower-Roman{SYSTEM:EXTENDS Upper-Roman}
            @counter-style suffixed { system: extends decimal; suffix: ") "; }
            @counter-style starred { system: cyclic; symbols: "*"; }
            @media all { @counter-style nested { system: extends disc; } }
            p::before { content: "@counter-style quoted { system: extends disc }"; }
            /* @counter-style commented { system: extends disc; } */
            @counter-style decimal { system: extends disc; }
            @counter-style after { system: extends square }"#,
        );
        let alias = |name: &str, base: Option<&str>| (name.to_owned(), base.map(str::to_owned));
        assert_eq!(
            *rules,
            [
                alias("my-circle", Some("circle")),
                alias("lower-roman", Some("Upper-Roman")),
                alias("suffixed", None),
                alias("starred", None),
                alias("after", Some("square")),
            ]
        );
        assert!(counter_style_aliases("ol { list-style: disc }").is_empty());
    }
}
