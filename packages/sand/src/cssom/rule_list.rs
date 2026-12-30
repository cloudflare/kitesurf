// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Editable CSSOM rule tree with insert, delete and cssText serialization.

use std::fmt::Write;

use crate::limits::StyleLimits;
use crate::properties::ext::syntax::declaration_value;
use crate::selectors::parse_selector_list;
use crate::syntax::tokenizer::{normalize_value, unescape_css};
use crate::syntax::{parse_stylesheet, AtRule, Rule, StyleRule, Stylesheet};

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
        out.push_str(&rule.css_text().replace('\n', "\n  "));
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
                out.push_str(&rule.css_text().replace('\n', "\n  "));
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
    if mode == Mode::NestedStyle && !selector.contains('&') {
        selector = format!("& {selector}");
    }
    if mode == Mode::Keyframes {
        selector = keyframe_selector(&selector);
    }
    if mode != Mode::Keyframes && parse_selector_list(&selector, limits).is_err() {
        return None;
    }
    let mut declarations = decl_text(src, sheet, style.decl_start, style.decl_len, limits);
    let mut nested = RuleList::default();
    for child in &style.nested_rules {
        match child {
            Rule::Style(inner) if inner.selector_span.is_empty() => {
                let more = decl_text(src, sheet, inner.decl_start, inner.decl_len, limits);
                if !more.is_empty() {
                    if !declarations.is_empty() {
                        declarations.push(' ');
                    }
                    declarations.push_str(&more);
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
    let decl_block = || -> Option<RuleBlock> {
        at.block_span?;
        let text = decl_text(src, sheet, at.decl_start, at.decl_len, limits);
        Some(RuleBlock::Text(text))
    };
    let name = at.name_span.slice(src).trim().to_owned();
    let prelude = at.prelude_span.slice(src).trim().to_owned();
    let child = if mode == Mode::NestedStyle {
        Mode::NestedStyle
    } else {
        Mode::Nested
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
        "@font-face" => (FontFace, decl_block()?),
        "@page" => (Page, decl_block()?),
        "@property" => (Property, decl_block()?),
        "@counter-style" => (CounterStyle, decl_block()?),
        "@namespace" if mode != Mode::Top => return None,
        "@import" if mode != Mode::Top => return None,
        "@namespace" if at.block_span.is_none() => (Namespace, RuleBlock::None),
        "@import" if at.block_span.is_none() => (Import, RuleBlock::None),
        _ => return None,
    };
    Some(CssRule::At {
        kind,
        prelude,
        block,
    })
}

fn decl_text(src: &str, sheet: &Stylesheet, start: u32, len: u32, limits: &StyleLimits) -> String {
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

fn keyframe_selector(text: &str) -> String {
    text.split(',')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "from" => "0%".to_owned(),
            "to" => "100%".to_owned(),
            _ => part.trim().to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests;
