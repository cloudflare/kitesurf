// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Editable CSSOM rule tree with insert, delete and cssText serialization.

use std::fmt::Write;

use crate::at_rules::descriptors::{DescriptorBlock, DescriptorKind};
use crate::at_rules::page;
use crate::computed::shapes::{split_tokens, Sep};
use crate::cssom::declaration_block::DeclarationBlock;
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::declaration_value;
use crate::selectors::parse_selector_list;
use crate::syntax::tokenizer::{normalize_value, tokenize, unescape_css};
use crate::syntax::{parse_stylesheet, AtRule, Rule, StyleRule, Stylesheet, TokenKind};
use crate::values::color::serialize::push_f32_css;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum AtRuleKind {
    Media,
    Supports,
    Container,
    LayerBlock,
    LayerStatement,
    Scope,
    StartingStyle,
    Keyframes,
    FontFace,
    Page,
    Property,
    CounterStyle,
    Namespace,
    Import,
}

const KEYWORDS: [&str; 14] = [
    "@media",
    "@supports",
    "@container",
    "@layer",
    "@layer",
    "@scope",
    "@starting-style",
    "@keyframes",
    "@font-face",
    "@page",
    "@property",
    "@counter-style",
    "@namespace",
    "@import",
];

impl AtRuleKind {
    fn keyword(self) -> &'static str {
        KEYWORDS[self as usize]
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuleBlock {
    None,
    Text(String),
    Rules(RuleList),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CssRule {
    Style {
        selector: String,
        declarations: String,
        nested: RuleList,
        source_line: u32,
        source_column: u32,
    },
    At {
        kind: AtRuleKind,
        prelude: String,
        block: RuleBlock,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InsertError {
    Syntax,
    IndexSize,
    Hierarchy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoveError {
    IndexSize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuleList(Vec<CssRule>);

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Top,
    Nested,
    NestedStyle,
    Keyframes,
}

impl RuleList {
    pub fn parse(css: &str, limits: &StyleLimits) -> Self {
        let sheet = parse_stylesheet(css, limits);
        convert_list(&sheet.rules, &sheet, css, limits, Mode::Top)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&CssRule> {
        self.0.get(index)
    }

    pub fn insert(
        &mut self,
        index: usize,
        text: &str,
        limits: &StyleLimits,
    ) -> Result<(), InsertError> {
        if index > self.0.len() {
            return Err(InsertError::IndexSize);
        }
        let mut parsed = Self::parse(text, limits).0;
        if parsed.len() != 1 {
            return Err(InsertError::Syntax);
        }
        let rule = parsed.remove(0);
        if !hierarchy_allows(&self.0, index, &rule) {
            return Err(InsertError::Hierarchy);
        }
        self.0.insert(index, rule);
        Ok(())
    }

    pub fn remove(&mut self, index: usize) -> Result<(), RemoveError> {
        if index >= self.0.len() {
            return Err(RemoveError::IndexSize);
        }
        self.0.remove(index);
        Ok(())
    }
}

impl CssRule {
    pub fn nested(&self) -> Option<&RuleList> {
        match self {
            Self::Style { nested, .. } => Some(nested),
            Self::At {
                block: RuleBlock::Rules(rules),
                ..
            } => Some(rules),
            _ => None,
        }
    }

    pub fn css_text(&self) -> String {
        match self {
            Self::Style {
                selector,
                declarations,
                nested,
                ..
            } => block_text(selector, declarations, nested),
            Self::At {
                kind,
                prelude,
                block,
            } => at_text(kind.keyword(), prelude, block),
        }
    }
}

fn block_text(head: &str, declarations: &str, rules: &RuleList) -> String {
    if rules.0.is_empty() && declarations.is_empty() {
        return format!("{head} {{ }}");
    }
    if rules.0.is_empty() {
        return format!("{head} {{ {declarations} }}");
    }
    let mut out = format!("{head} {{");
    if !declarations.is_empty() {
        let _ = write!(out, "\n  {declarations}");
    }
    for rule in &rules.0 {
        out.push_str("\n  ");
        out.push_str(&rule.css_text());
    }
    out.push_str("\n}");
    out
}

fn at_text(keyword: &str, prelude: &str, block: &RuleBlock) -> String {
    let head = if prelude.is_empty() {
        keyword.to_owned()
    } else {
        format!("{keyword} {prelude}")
    };
    if keyword == "@keyframes" {
        if let RuleBlock::Rules(rules) = block {
            let mut out = format!("{head} {{ \n");
            for rule in &rules.0 {
                out.push_str("  ");
                out.push_str(&rule.css_text());
                out.push('\n');
            }
            out.push('}');
            return out;
        }
    }
    match block {
        RuleBlock::None => format!("{head};"),
        RuleBlock::Text(text) if text.is_empty() => format!("{head} {{ }}"),
        RuleBlock::Text(text) => format!("{head} {{ {text} }}"),
        RuleBlock::Rules(rules) => block_text(&head, "", rules),
    }
}

fn hierarchy_allows(rules: &[CssRule], index: usize, new: &CssRule) -> bool {
    match new {
        CssRule::At {
            kind: AtRuleKind::Import,
            ..
        } => rules[..index].iter().all(|rule| {
            matches!(
                rule,
                CssRule::At {
                    kind: AtRuleKind::Import,
                    ..
                }
            )
        }),
        CssRule::At {
            kind: AtRuleKind::Namespace,
            ..
        } => {
            !rules
                .iter()
                .any(|rule| matches!(rule, CssRule::Style { .. }))
                && rules[..index].iter().all(|rule| {
                    matches!(
                        rule,
                        CssRule::At {
                            kind: AtRuleKind::Import | AtRuleKind::Namespace,
                            ..
                        }
                    )
                })
        }
        _ => true,
    }
}

fn convert_list(
    rules: &[Rule],
    sheet: &Stylesheet,
    src: &str,
    limits: &StyleLimits,
    mode: Mode,
) -> RuleList {
    let mut out = RuleList::default();
    let (mut other, mut style) = (false, false);
    for rule in rules {
        let converted = match rule {
            Rule::Style(style) => convert_style(style, sheet, src, limits, mode),
            Rule::At(at) => convert_at(at, sheet, src, limits, mode),
        };
        let Some(rule) = converted else { continue };
        if mode == Mode::Top {
            match &rule {
                CssRule::At {
                    kind: AtRuleKind::Import,
                    ..
                } if other => continue,
                CssRule::At {
                    kind: AtRuleKind::Namespace,
                    ..
                } if other || style => continue,
                CssRule::Style { .. } => {
                    other = true;
                    style = true;
                }
                CssRule::At { .. } => other = true,
            }
        }
        out.0.push(rule);
    }
    out
}

fn line_column(src: &str, offset: usize) -> (u32, u32) {
    let offset = offset.min(src.len());
    let before = src.get(..offset).unwrap_or("");
    let line = before.bytes().filter(|&byte| byte == b'\n').count() as u32;
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let column = 1 + src
        .get(line_start..offset)
        .unwrap_or("")
        .encode_utf16()
        .count() as u32;
    (line, column)
}

fn convert_style(
    style: &StyleRule,
    sheet: &Stylesheet,
    src: &str,
    limits: &StyleLimits,
    mode: Mode,
) -> Option<CssRule> {
    let mut selector = style.selector_span.slice(src).trim().to_owned();
    if mode == Mode::NestedStyle {
        selector = nest_selector(&selector, limits);
    }
    if mode == Mode::Keyframes {
        selector = keyframe_selector(&selector, limits)?;
    }
    if mode != Mode::Keyframes && parse_selector_list(&selector, limits).is_err() {
        return None;
    }
    let mut raw_decls = raw_decl_text(src, sheet, style.decl_start, style.decl_len);
    let mut nested = RuleList::default();
    for child in &style.nested_rules {
        match child {
            Rule::Style(inner) if inner.selector_span.is_empty() => {
                let more = raw_decl_text(src, sheet, inner.decl_start, inner.decl_len);
                if !more.is_empty() {
                    if !raw_decls.is_empty() {
                        raw_decls.push(' ');
                    }
                    raw_decls.push_str(&more);
                }
            }
            Rule::Style(inner) => {
                let rule = convert_style(inner, sheet, src, limits, Mode::NestedStyle);
                nested.0.extend(rule);
            }
            Rule::At(at) => {
                let rule = convert_at(at, sheet, src, limits, Mode::NestedStyle);
                nested.0.extend(rule);
            }
        }
    }
    let declarations = if raw_decls.is_empty() {
        String::new()
    } else {
        DeclarationBlock::parse(&raw_decls, limits).css_text()
    };
    let (source_line, source_column) = line_column(src, style.selector_span.start as usize);
    Some(CssRule::Style {
        selector,
        declarations,
        nested,
        source_line,
        source_column,
    })
}

fn convert_at(
    at: &AtRule,
    sheet: &Stylesheet,
    src: &str,
    limits: &StyleLimits,
    mode: Mode,
) -> Option<CssRule> {
    use AtRuleKind::*;
    let rules_block = |child: Mode| -> Option<RuleBlock> {
        at.block_span?;
        Some(RuleBlock::Rules(convert_list(
            &at.nested_rules,
            sheet,
            src,
            limits,
            child,
        )))
    };
    let name = at.name_span.slice(src).trim().to_owned();
    let raw_prelude = at.prelude_span.slice(src).trim().to_owned();
    let child = if mode == Mode::NestedStyle {
        Mode::NestedStyle
    } else {
        Mode::Nested
    };
    let decl = |text: String| -> Option<RuleBlock> {
        at.block_span?;
        Some(RuleBlock::Text(text))
    };
    let (kind, block) = match name.to_ascii_lowercase().as_str() {
        "@media" => (Media, rules_block(child)?),
        "@supports" => (Supports, rules_block(child)?),
        "@container" => (Container, rules_block(child)?),
        "@layer" if at.block_span.is_some() => (LayerBlock, rules_block(child)?),
        "@layer" => (LayerStatement, RuleBlock::None),
        "@scope" => (Scope, rules_block(child)?),
        "@starting-style" => (StartingStyle, rules_block(child)?),
        "@keyframes" => (Keyframes, rules_block(Mode::Keyframes)?),
        "@font-face" => (
            FontFace,
            decl(descriptor_text(DescriptorKind::FontFace, src, sheet, at))?,
        ),
        "@page" => (
            Page,
            decl(page_decl_text(
                src,
                sheet,
                at.decl_start,
                at.decl_len,
                limits,
            ))?,
        ),
        "@property" => (
            Property,
            decl(plain_decl_text(
                src,
                sheet,
                at.decl_start,
                at.decl_len,
                limits,
            ))?,
        ),
        "@counter-style" => (
            CounterStyle,
            decl(plain_decl_text(
                src,
                sheet,
                at.decl_start,
                at.decl_len,
                limits,
            ))?,
        ),
        "@namespace" if mode != Mode::Top => return None,
        "@import" if mode != Mode::Top => return None,
        "@namespace" if at.block_span.is_none() => (Namespace, RuleBlock::None),
        "@import" if at.block_span.is_none() => (Import, RuleBlock::None),
        _ => return None,
    };
    let prelude = match kind {
        LayerStatement => normalize_layer_list(&raw_prelude),
        Media | Container => normalize_query_prelude(&raw_prelude, limits),
        _ => raw_prelude,
    };
    Some(CssRule::At {
        kind,
        prelude,
        block,
    })
}

fn raw_decl_text(src: &str, sheet: &Stylesheet, start: u32, len: u32) -> String {
    let raw = sheet.decls.get(start as usize..).unwrap_or(&[]);
    let raw = &raw[..(len as usize).min(raw.len())];
    raw.iter()
        .filter_map(|decl| {
            let name = unescape_css(decl.name_span.slice(src).trim());
            let value = decl.value_span.slice(src).trim();
            if value.is_empty() {
                return None;
            }
            let important = if decl.important { " !important" } else { "" };
            Some(format!("{name}: {value}{important};"))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn descriptor_text(kind: DescriptorKind, src: &str, sheet: &Stylesheet, at: &AtRule) -> String {
    let raw = raw_decl_text(src, sheet, at.decl_start, at.decl_len);
    DescriptorBlock::parse(kind, &raw).css_text()
}

fn plain_decl_text(
    src: &str,
    sheet: &Stylesheet,
    start: u32,
    len: u32,
    limits: &StyleLimits,
) -> String {
    let raw = sheet.decls.get(start as usize..).unwrap_or(&[]);
    let raw = &raw[..(len as usize).min(raw.len())];
    raw.iter()
        .filter_map(|decl| {
            let name = unescape_css(decl.name_span.slice(src).trim());
            let value = declaration_value(decl.value_span.slice(src).trim(), limits)?;
            let important = if decl.important { " !important" } else { "" };
            Some(format!(
                "{}: {}{};",
                name,
                normalize_value(&value),
                important
            ))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn page_decl_text(
    src: &str,
    sheet: &Stylesheet,
    start: u32,
    len: u32,
    limits: &StyleLimits,
) -> String {
    let raw = sheet.decls.get(start as usize..).unwrap_or(&[]);
    let raw = &raw[..(len as usize).min(raw.len())];
    let mut out = String::new();
    let mut margins = String::new();
    for decl in raw {
        let name = unescape_css(decl.name_span.slice(src).trim()).to_ascii_lowercase();
        let value = decl.value_span.slice(src).trim();
        let important = if decl.important { " !important" } else { "" };
        if name == "margin" || name.starts_with("margin-") {
            if !margins.is_empty() {
                margins.push(' ');
            }
            let _ = write!(margins, "{name}: {value}{important};");
            continue;
        }
        flush_margins(&mut out, &mut margins, limits);
        if let Some(text) = page::descriptor_css(&name, value) {
            if !out.is_empty() {
                out.push(' ');
            }
            let _ = write!(out, "{name}: {text}{important};");
        }
    }
    flush_margins(&mut out, &mut margins, limits);
    out
}

fn flush_margins(out: &mut String, margins: &mut String, limits: &StyleLimits) {
    if margins.is_empty() {
        return;
    }
    let text = DeclarationBlock::parse(margins, limits).css_text();
    margins.clear();
    if text.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(&text);
}

fn nest_selector(selector: &str, limits: &StyleLimits) -> String {
    let parts: Vec<&str> = split_tokens(selector, Sep::Comma, limits, false)
        .map(|parts| parts.iter().copied().collect())
        .unwrap_or_else(|| vec![selector]);
    let parts: Vec<String> = parts
        .iter()
        .map(|part| {
            let part = part.trim();
            if has_ampersand(part) {
                part.to_owned()
            } else {
                format!("& {part}")
            }
        })
        .collect();
    parts.join(", ")
}

fn has_ampersand(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (mut quote, mut i) = (0u8, 0usize);
    while i < bytes.len() {
        let byte = bytes[i];
        if quote != 0 {
            if byte == b'\\' {
                i += 1;
            } else if byte == quote {
                quote = 0;
            }
        } else if byte == b'"' || byte == b'\'' {
            quote = byte;
        } else if byte == b'&' {
            return true;
        }
        i += 1;
    }
    false
}

fn normalize_layer_list(text: &str) -> String {
    text.split(',')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(", ")
}

fn normalize_query_prelude(text: &str, limits: &StyleLimits) -> String {
    let tokens = tokenize(text, limits);
    let mut out = String::new();
    let mut pending = false;
    let mut index = 0usize;
    while let Some(token) = tokens.get(index) {
        index += 1;
        match token.kind {
            TokenKind::Whitespace | TokenKind::Eof => pending = true,
            TokenKind::Colon => {
                trim_space(&mut out);
                out.push(':');
                pending = true;
            }
            TokenKind::Comma => {
                trim_space(&mut out);
                out.push(',');
                pending = true;
            }
            TokenKind::Delim(ch) if matches!(ch, '<' | '>' | '=') => {
                trim_space(&mut out);
                if !out.is_empty() && !out.ends_with('(') {
                    out.push(' ');
                }
                out.push(ch);
                if ch != '=' {
                    if let Some(next) = tokens.get(index) {
                        if next.kind == TokenKind::Delim('=') && next.span.start == token.span.end {
                            out.push('=');
                            index += 1;
                        }
                    }
                }
                pending = true;
            }
            TokenKind::LParen => {
                if pending && !out.is_empty() && !out.ends_with('(') {
                    out.push(' ');
                }
                out.push('(');
                pending = false;
            }
            TokenKind::RParen => {
                trim_space(&mut out);
                out.push(')');
                pending = false;
            }
            _ => {
                if pending && !out.is_empty() && !out.ends_with('(') {
                    out.push(' ');
                }
                out.push_str(token.span.slice(text));
                pending = false;
            }
        }
    }
    out
}

fn trim_space(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
}

fn keyframe_selector(text: &str, limits: &StyleLimits) -> Option<String> {
    let parts = split_tokens(text, Sep::Comma, limits, false)?;
    let mut out = Vec::new();
    for part in parts.iter() {
        let part = part.trim();
        let lower = part.to_ascii_lowercase();
        if lower == "from" {
            out.push("0%".to_owned());
            continue;
        }
        if lower == "to" {
            out.push("100%".to_owned());
            continue;
        }
        let number = part.strip_suffix('%')?;
        if number.bytes().any(|b| b.is_ascii_whitespace()) {
            return None;
        }
        let value: f32 = number.parse().ok()?;
        if !value.is_finite() || !(0.0..=100.0).contains(&value) {
            return None;
        }
        let mut text = String::new();
        push_f32_css(&mut text, value);
        text.push('%');
        out.push(text);
    }
    (!out.is_empty()).then(|| out.join(", "))
}

#[cfg(test)]
mod tests;
