// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canonical specified-value text for CSSOM, as element.style returns it.

use crate::computed::serialize::{fmt_calc, write_calc};
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::{Component, ComponentKind, Input};
use crate::properties::ext::value::{serialize_identifier, serialize_string};
use crate::properties::{property_meta, PropertyId, ValueGrammar};
use crate::syntax::tokenizer::{tokenize, unescape_css, with_tokens};
use crate::syntax::TokenKind;
use crate::values::calc::{parse_length_or_pct_tree, CalcLength, EvalContext};
use crate::values::color::serialize::{push_f32_css, push_i32};
use crate::values::color::{parse_specified_color, Color, SpecifiedColor};

/// Keywords that stay lower case when the grammar also allows author names.
const KEYWORDS: &str = "inherit initial unset revert revert-layer none auto normal default \
transparent currentcolor bold bolder lighter italic oblique small-caps serif sans-serif \
monospace cursive fantasy system-ui ui-serif ui-sans-serif ui-monospace ui-rounded emoji math \
fangsong infinite linear ease ease-in ease-out ease-in-out step-start step-end running paused \
forwards backwards both alternate alternate-reverse repeat no-repeat repeat-x repeat-y space \
round scroll fixed local visible hidden clip collapse solid dashed dotted double groove ridge \
inset outset inside outside left right top bottom center start end justify stretch baseline nowrap wrap row \
column row-reverse column-reverse flex grid block inline contents pointer move text all ltr rtl \
cover contain fill stroke evenodd nonzero border-box padding-box content-box to at from circle \
ellipse closest-side closest-corner farthest-side farthest-corner span auto-flow dense \
min-content max-content fit-content subgrid";

/// Canonical CSSOM text of one valid longhand value.
pub fn specified_text(property: PropertyId, value: &str, limits: &StyleLimits) -> String {
    if has_var(value, limits) {
        return value.to_owned();
    }
    let Some(input) = Input::new(value, limits) else {
        return value.to_owned();
    };
    let mut writer = Writer {
        grammar: property_meta(property).grammar,
        limits,
        out: String::new(),
    };
    writer.input(input);
    writer.out
}

struct Writer<'a> {
    grammar: ValueGrammar,
    limits: &'a StyleLimits,
    out: String,
}

impl<'a> Writer<'a> {
    fn input(&mut self, mut input: Input<'a>) {
        let mut first = true;
        while let Some(component) = input.next_component() {
            if !first && component.kind() != ComponentKind::Delim(',') {
                self.out.push(' ');
            }
            self.component(component, &input);
            first = false;
        }
    }

    fn component(&mut self, component: Component<'a>, input: &Input<'a>) {
        match component.kind() {
            ComponentKind::Ident => self.ident(component),
            ComponentKind::String => self.string(component),
            ComponentKind::Url => write_url_text(component.text(), &mut self.out),
            ComponentKind::Number => self.number(component),
            ComponentKind::Percentage => self.suffix(component.number(), "%"),
            ComponentKind::Dimension => {
                let unit = unescape_css(component.unit()).to_ascii_lowercase();
                self.suffix(component.number(), &unit);
            }
            ComponentKind::Hash => self.hash(component),
            ComponentKind::Function => self.function(component, input),
            ComponentKind::Block => self.block(component, input),
            ComponentKind::Delim(ch) => self.out.push(ch),
            ComponentKind::Other => self.out.push_str(component.text()),
        }
    }

    fn number(&mut self, component: Component<'a>) {
        if component.number() == 0.0 && takes_length_only(self.grammar) {
            self.out.push_str("0px");
            return;
        }
        push_f32_css(&mut self.out, component.number());
    }

    fn suffix(&mut self, value: f32, suffix: &str) {
        push_f32_css(&mut self.out, value);
        self.out.push_str(suffix);
    }

    fn ident(&mut self, component: Component<'a>) {
        let raw = unescape_css(component.text());
        let ident = raw.as_ref();
        if ident.starts_with("--") {
            self.out.push_str(ident);
            return;
        }
        if should_lowercase(ident, self.grammar, self.limits) {
            self.out.push_str(&ident.to_ascii_lowercase());
            return;
        }
        serialize_identifier(ident, &mut self.out);
    }

    fn string(&mut self, component: Component<'a>) {
        match crate::properties::ext::syntax::parse_string_text(component.text()) {
            Some(text) => serialize_string(&text, &mut self.out),
            None => self.out.push_str(component.text()),
        }
    }

    fn hash(&mut self, component: Component<'a>) {
        match legacy_color_text(component.text(), self.limits) {
            Some(text) => self.out.push_str(&text),
            None => self.out.push_str(component.text()),
        }
    }

    fn function(&mut self, component: Component<'a>, input: &Input<'a>) {
        let name = unescape_css(component.name());
        let lower = name.to_ascii_lowercase();
        if matches!(lower.as_str(), "calc" | "min" | "max" | "clamp") {
            self.calc_text(component.text());
            return;
        }
        let legacy = matches!(lower.as_str(), "rgb" | "rgba" | "hsl" | "hsla")
            .then(|| legacy_color_text(component.text(), self.limits))
            .flatten();
        if let Some(text) = legacy {
            self.out.push_str(&text);
            return;
        }
        if lower == "url" {
            write_url_text(component.text(), &mut self.out);
            return;
        }
        self.out.push_str(&lower);
        self.out.push('(');
        self.inner(component, input);
        if component.is_closed() {
            self.out.push(')');
        }
    }

    fn block(&mut self, component: Component<'a>, input: &Input<'a>) {
        let open = component.text().as_bytes().first().copied();
        if let Some(byte) = open {
            self.out.push(char::from(byte));
        }
        self.inner(component, input);
        if !component.is_closed() {
            return;
        }
        let close = match open {
            Some(b'(') => ')',
            Some(b'[') => ']',
            Some(b'{') => '}',
            _ => return,
        };
        self.out.push(close);
    }

    fn inner(&mut self, component: Component<'a>, input: &Input<'a>) {
        match input.enter(component) {
            Some(inner) => self.input(inner),
            None => self.out.push_str(component.inner()),
        }
    }

    fn calc_text(&mut self, text: &str) {
        if let Some(canonical) = specified_math_text(text, self.limits) {
            self.out.push_str(&canonical);
            return;
        }
        let eval = EvalContext::default();
        match parse_length_or_pct_tree(text, &eval, self.limits) {
            Some(CalcLength::Expr(node)) => self.out.push_str(&fmt_calc(&node)),
            Some(CalcLength::Px(px)) => {
                self.out.push_str("calc(");
                self.suffix(px, "px");
                self.out.push(')');
            }
            Some(CalcLength::Pct(pct)) => {
                self.out.push_str("calc(");
                self.suffix(pct, "%");
                self.out.push(')');
            }
            Some(CalcLength::Calc { px, pct }) => {
                write_calc(px, pct, &mut self.out);
            }
            None => self.out.push_str(text),
        }
    }
}

/// Canonical text of calc() with relative units kept as written.
fn specified_math_text(text: &str, limits: &StyleLimits) -> Option<String> {
    let open = text.find('(')?;
    let close = text.strip_suffix(')')?;
    let name = text.get(..open)?.trim_ascii().to_ascii_lowercase();
    if name != "calc" {
        return None;
    }
    let inner = close.get(open + 1..)?;
    let terms = calc_terms(inner, limits)?;
    Some(format!("calc({})", format_terms(&terms)?))
}

fn calc_terms(text: &str, limits: &StyleLimits) -> Option<Vec<(f32, String)>> {
    let mut terms: Vec<(f32, String)> = Vec::new();
    let (mut sign, mut need_term) = (1.0f32, true);
    for token in tokenize(text, limits) {
        match token.kind {
            TokenKind::Whitespace | TokenKind::Eof => continue,
            TokenKind::Delim('+') | TokenKind::Delim('-') if !need_term => {
                sign = if matches!(token.kind, TokenKind::Delim('-')) {
                    -1.0
                } else {
                    1.0
                };
                need_term = true;
                continue;
            }
            _ if !need_term => return None,
            TokenKind::Number { value, .. } => add_term(&mut terms, value * sign, ""),
            TokenKind::Percentage(value) => add_term(&mut terms, value * sign, "%"),
            TokenKind::Dimension {
                value,
                unit_start,
                unit_end,
            } => {
                let unit = text
                    .get(unit_start as usize..unit_end as usize)?
                    .to_ascii_lowercase();
                add_term(&mut terms, value * sign, &unit);
            }
            _ => return None,
        }
        sign = 1.0;
        need_term = false;
    }
    (!need_term && !terms.is_empty()).then_some(terms)
}

fn add_term(terms: &mut Vec<(f32, String)>, value: f32, unit: &str) {
    if let Some((total, _)) = terms.iter_mut().find(|(_, existing)| existing == unit) {
        *total += value;
    } else {
        terms.push((value, unit.to_owned()));
    }
}

fn unit_rank(unit: &str) -> u8 {
    match unit {
        "%" => 0,
        "ch" => 1,
        "ex" => 2,
        "cap" => 3,
        "ic" => 4,
        "lh" => 5,
        "em" => 6,
        "px" => 7,
        "rem" => 8,
        "vw" => 9,
        "vh" => 10,
        "vmin" => 11,
        "vmax" => 12,
        _ => 13,
    }
}

fn format_terms(terms: &[(f32, String)]) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    let mut sorted: Vec<&(f32, String)> = terms.iter().collect();
    sorted.sort_by_key(|(_, unit)| unit_rank(unit));
    let mut out = String::new();
    for (index, (value, unit)) in sorted.into_iter().enumerate() {
        let negative = *value < 0.0;
        let magnitude = if negative { -*value } else { *value };
        if index == 0 {
            if negative {
                out.push('-');
            }
        } else {
            out.push_str(if negative { " - " } else { " + " });
        }
        push_f32_css(&mut out, magnitude);
        out.push_str(unit);
    }
    Some(out)
}

pub(crate) fn has_var(value: &str, limits: &StyleLimits) -> bool {
    with_tokens(value, limits, |tokens| {
        tokens.iter().any(|token| {
            matches!(token.kind, TokenKind::Function)
                && token.span.slice(value).eq_ignore_ascii_case("var(")
        })
    })
}

fn takes_length_only(grammar: ValueGrammar) -> bool {
    matches!(
        grammar,
        ValueGrammar::LengthPct
            | ValueGrammar::LengthPctAuto
            | ValueGrammar::BorderWidth
            | ValueGrammar::FontSize
    )
}

fn should_lowercase(ident: &str, grammar: ValueGrammar, limits: &StyleLimits) -> bool {
    let author = matches!(
        grammar,
        ValueGrammar::Ext | ValueGrammar::Raw | ValueGrammar::FontFamily
    );
    if !author {
        return true;
    }
    let lower = ident.to_ascii_lowercase();
    if KEYWORDS.split_ascii_whitespace().any(|word| word == lower) {
        return true;
    }
    if grammar != ValueGrammar::Raw {
        return false;
    }
    let eval = EvalContext::default();
    parse_specified_color(ident, false, &eval, limits).is_some()
}

fn write_url_text(text: &str, out: &mut String) {
    match crate::computed::shapes::parse_url(text) {
        Some(url) => {
            out.push_str("url(");
            serialize_string(&url, out);
            out.push(')');
        }
        None => out.push_str(text),
    }
}

fn legacy_color_text(text: &str, limits: &StyleLimits) -> Option<String> {
    let eval = EvalContext::default();
    let spec = parse_specified_color(text, false, &eval, limits)?;
    let color = match &spec {
        SpecifiedColor::Absolute(color) => *color,
        SpecifiedColor::Expr(_) if !spec.uses_current_color() => {
            spec.resolve_with_palette(Color::BLACK, false, Color::BLACK, &eval, limits)
        }
        _ => return None,
    };
    Some(write_legacy_rgb(color))
}

fn write_legacy_rgb(color: Color) -> String {
    let [r, g, b, _] = color.to_rgba8();
    let alpha = color.alpha.clamp(0.0, 1.0);
    let mut out = String::from(if alpha >= 1.0 { "rgb(" } else { "rgba(" });
    for (i, channel) in [r, g, b].into_iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        push_i32(&mut out, i32::from(channel));
    }
    if alpha < 1.0 {
        out.push_str(", ");
        push_f32_css(&mut out, (alpha * 1000.0).round() / 1000.0);
    }
    out.push(')');
    out
}

#[cfg(test)]
mod tests;
