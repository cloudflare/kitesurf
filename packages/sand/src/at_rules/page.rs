// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Typed descriptors of a `@page` rule.

use crate::conditional::strip_comments;
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::{ComponentKind, Input};
use crate::properties::ext::value::serialize_identifier;
use crate::syntax::fast_scan::{scan_ident, starts_ident};
use crate::syntax::{parse_declaration_list, tokenize, unescape_css, Token, TokenKind};
use crate::values::calc::parse_length_no_pct;
use crate::values::{parse_length_or_pct, EvalContext, ResolvedLengthPct};

/// A parsed `@page` rule.
#[derive(Clone, Debug, PartialEq)]
pub struct PageRule {
    pub selector: PageSelector,
    pub size: Option<Declared<PageSize>>,
    pub orientation: Option<Declared<PageOrientation>>,
    pub margins: PageMargins,
}

/// A descriptor value with the `!important` flag of its declaration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Declared<T> {
    pub value: T,
    pub important: bool,
}

impl<T> Declared<T> {
    pub const fn new(value: T, important: bool) -> Self {
        Self { value, important }
    }
}

/// Pseudo-classes of a page selector.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PagePseudo {
    pub first: bool,
    pub left: bool,
    pub right: bool,
    pub blank: bool,
}

/// One page selector: an optional page name and pseudo-class flags.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageSelector {
    pub name: Option<String>,
    pub pseudo: PagePseudo,
}

impl PageSelector {
    /// Canonical CSS text of one page selector.
    pub fn css_text(&self) -> String {
        let mut out = String::new();
        if let Some(name) = &self.name {
            serialize_identifier(name, &mut out);
        }
        let pseudo = [
            (self.pseudo.first, "first"),
            (self.pseudo.left, "left"),
            (self.pseudo.right, "right"),
            (self.pseudo.blank, "blank"),
        ];
        for (set, keyword) in pseudo {
            if set {
                out.push(':');
                out.push_str(keyword);
            }
        }
        out
    }
}

/// A comma-separated list of page selectors.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageSelectorList {
    pub selectors: Vec<PageSelector>,
}

impl PageSelectorList {
    /// Parse a page selector list with the rejections of Chrome's page parser.
    pub fn parse(prelude: &str) -> Option<PageSelectorList> {
        let text = prelude.trim_ascii();
        if text.is_empty() {
            return Some(PageSelectorList::default());
        }
        let tokens = tokenize(text, &StyleLimits::default());
        let mut selectors = Vec::new();
        let mut part: Vec<Token> = Vec::new();
        for token in tokens {
            match token.kind {
                TokenKind::Whitespace | TokenKind::Eof => {}
                TokenKind::Comma => {
                    selectors.push(parse_selector_tokens(&part, text)?);
                    part.clear();
                }
                _ => part.push(token),
            }
        }
        selectors.push(parse_selector_tokens(&part, text)?);
        Some(PageSelectorList { selectors })
    }

    /// Canonical CSS text of the list.
    pub fn css_text(&self) -> String {
        let parts: Vec<String> = self.selectors.iter().map(PageSelector::css_text).collect();
        parts.join(", ")
    }
}

/// Canonical CSS text of a page selector list, as CSSOM exposes it.
pub fn canonicalize_selectors(prelude: &str) -> Option<String> {
    Some(PageSelectorList::parse(prelude)?.css_text())
}

fn parse_selector_tokens(tokens: &[Token], src: &str) -> Option<PageSelector> {
    if tokens.is_empty() {
        return None;
    }
    let mut selector = PageSelector::default();
    let mut index = 0;
    let mut prev_end = None;
    if tokens[0].kind == TokenKind::Ident {
        selector.name = Some(unescape_css(tokens[0].span.slice(src)).into_owned());
        prev_end = Some(tokens[0].span.end);
        index = 1;
    }
    while let Some(colon) = tokens.get(index) {
        if colon.kind != TokenKind::Colon {
            return None;
        }
        if prev_end.is_some_and(|end| end != colon.span.start) {
            return None;
        }
        let pseudo = tokens.get(index + 1)?;
        if pseudo.kind != TokenKind::Ident || pseudo.span.start != colon.span.end {
            return None;
        }
        match unescape_css(pseudo.span.slice(src))
            .to_ascii_lowercase()
            .as_str()
        {
            "first" => selector.pseudo.first = true,
            "left" => selector.pseudo.left = true,
            "right" => selector.pseudo.right = true,
            "blank" => selector.pseudo.blank = true,
            _ => return None,
        }
        prev_end = Some(pseudo.span.end);
        index += 2;
    }
    (index == tokens.len()).then_some(selector)
}

/// The `size` descriptor: a width and height in px, a named size, or an orientation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageSize {
    Auto,
    Size(f32, f32),
    Orientation(PageSizeOrientation),
    Paper(PaperSize, PageSizeOrientation),
}

/// Named page sizes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaperSize {
    A5,
    A4,
    A3,
    B5,
    B4,
    JisB5,
    JisB4,
    Letter,
    Legal,
    Ledger,
}

/// Portrait or landscape for a page size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageSizeOrientation {
    Portrait,
    Landscape,
}

/// The `page-orientation` descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageOrientation {
    Upright,
    RotateLeft,
    RotateRight,
}

/// One page margin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Margin {
    Auto,
    Length(ResolvedLengthPct),
}

/// The four page margins.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageMargins {
    pub top: Option<Declared<Margin>>,
    pub right: Option<Declared<Margin>>,
    pub bottom: Option<Declared<Margin>>,
    pub left: Option<Declared<Margin>>,
}

impl PageRule {
    /// Parse the prelude and declaration block of one `@page` rule.
    pub fn parse(prelude: &str, block: &str) -> Option<PageRule> {
        let selector = parse_selector(prelude)?;
        let limits = StyleLimits::default();
        let mut rule = PageRule {
            selector,
            size: None,
            orientation: None,
            margins: PageMargins::default(),
        };
        for decl in parse_declaration_list(block, &limits) {
            let name = unescape_css(decl.name_span.slice(block)).to_ascii_lowercase();
            let value = decl.value_span.slice(block);
            let important = decl.important;
            match name.as_str() {
                "size" => set(&mut rule.size, parse_size(value, &limits), important),
                "page-orientation" => {
                    set(&mut rule.orientation, parse_orientation(value), important);
                }
                "margin" => apply_margin_shorthand(&mut rule.margins, value, important, &limits),
                "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => {
                    let slot = match name.as_str() {
                        "margin-top" => &mut rule.margins.top,
                        "margin-right" => &mut rule.margins.right,
                        "margin-bottom" => &mut rule.margins.bottom,
                        _ => &mut rule.margins.left,
                    };
                    set(slot, parse_margin(value, &limits), important);
                }
                _ => {}
            }
        }
        Some(rule)
    }
}

/// Store a value unless an earlier important declaration holds the slot.
fn set<T>(slot: &mut Option<Declared<T>>, value: Option<T>, important: bool) {
    let Some(value) = value else {
        return;
    };
    let replaces = match slot {
        None => true,
        Some(existing) => important || !existing.important,
    };
    if replaces {
        *slot = Some(Declared::new(value, important));
    }
}

/// One page selector as Chrome 159 accepts it: no list, no space before the pseudo-class and at
/// most one pseudo-class.
fn parse_selector(prelude: &str) -> Option<PageSelector> {
    let prelude = strip_comments(prelude);
    let prelude = prelude.trim_ascii();
    let (name, pseudo) = match prelude.split_once(':') {
        Some((name, pseudo)) => (name, Some(pseudo)),
        None => (prelude, None),
    };
    let ident = |text: &str| {
        let (bytes, end) = (text.as_bytes(), text.len());
        let is_ident = starts_ident(bytes, 0, end) && scan_ident(bytes, 0, end) == end;
        is_ident.then(|| unescape_css(text).into_owned())
    };
    let mut selector = PageSelector::default();
    if !name.is_empty() {
        selector.name = Some(ident(name)?);
    }
    if let Some(pseudo) = pseudo {
        match ident(pseudo)?.to_ascii_lowercase().as_str() {
            "first" => selector.pseudo.first = true,
            "left" => selector.pseudo.left = true,
            "right" => selector.pseudo.right = true,
            "blank" => selector.pseudo.blank = true,
            _ => return None,
        }
    }
    Some(selector)
}

/// Top-level component texts of a value.
fn components<'a>(value: &'a str, limits: &'a StyleLimits) -> Option<Vec<&'a str>> {
    let mut input = Input::new(value, limits)?;
    let mut parts = Vec::new();
    while let Some(component) = input.next_component() {
        parts.push(component.text());
    }
    Some(parts)
}

fn keyword(text: &str) -> Option<String> {
    let limits = StyleLimits::default();
    let mut input = Input::new(text, &limits)?;
    let component = input.next_component()?;
    if component.kind() != ComponentKind::Ident || !input.is_empty() {
        return None;
    }
    Some(unescape_css(component.text()).to_ascii_lowercase())
}

fn parse_size(value: &str, limits: &StyleLimits) -> Option<PageSize> {
    let parts = components(value, limits)?;
    match parts.as_slice() {
        [one] => parse_single_size(one, limits),
        [first, second] => parse_two_sizes(first, second, limits),
        _ => None,
    }
}

fn parse_single_size(text: &str, limits: &StyleLimits) -> Option<PageSize> {
    if let Some(keyword) = keyword(text) {
        if keyword == "auto" {
            return Some(PageSize::Auto);
        }
        if let Some(orientation) = size_orientation(&keyword) {
            return Some(PageSize::Orientation(orientation));
        }
        let paper = paper_size(&keyword)?;
        return Some(PageSize::Paper(paper, PageSizeOrientation::Portrait));
    }
    let length = page_length(text, limits)?;
    Some(PageSize::Size(length, length))
}

fn parse_two_sizes(first: &str, second: &str, limits: &StyleLimits) -> Option<PageSize> {
    if let (Some(a), Some(b)) = (keyword(first), keyword(second)) {
        if let (Some(paper), Some(orientation)) = (paper_size(&a), size_orientation(&b)) {
            return Some(PageSize::Paper(paper, orientation));
        }
        return Some(PageSize::Paper(paper_size(&b)?, size_orientation(&a)?));
    }
    let width = page_length(first, limits)?;
    let height = page_length(second, limits)?;
    Some(PageSize::Size(width, height))
}

fn page_length(text: &str, limits: &StyleLimits) -> Option<f32> {
    let px = parse_length_no_pct(text.trim_ascii(), &EvalContext::default(), limits)?;
    (px.is_finite() && px >= 0.0).then_some(px)
}

fn size_orientation(keyword: &str) -> Option<PageSizeOrientation> {
    match keyword {
        "portrait" => Some(PageSizeOrientation::Portrait),
        "landscape" => Some(PageSizeOrientation::Landscape),
        _ => None,
    }
}

fn paper_size(keyword: &str) -> Option<PaperSize> {
    match keyword {
        "a5" => Some(PaperSize::A5),
        "a4" => Some(PaperSize::A4),
        "a3" => Some(PaperSize::A3),
        "b5" => Some(PaperSize::B5),
        "b4" => Some(PaperSize::B4),
        "jis-b5" => Some(PaperSize::JisB5),
        "jis-b4" => Some(PaperSize::JisB4),
        "letter" => Some(PaperSize::Letter),
        "legal" => Some(PaperSize::Legal),
        "ledger" => Some(PaperSize::Ledger),
        _ => None,
    }
}

fn parse_orientation(value: &str) -> Option<PageOrientation> {
    match keyword(value)?.as_str() {
        "upright" => Some(PageOrientation::Upright),
        "rotate-left" => Some(PageOrientation::RotateLeft),
        "rotate-right" => Some(PageOrientation::RotateRight),
        _ => None,
    }
}

fn parse_margin(value: &str, limits: &StyleLimits) -> Option<Margin> {
    if keyword(value).is_some_and(|keyword| keyword == "auto") {
        return Some(Margin::Auto);
    }
    parse_length_or_pct(value.trim_ascii(), &EvalContext::default(), limits).map(Margin::Length)
}

fn apply_margin_shorthand(
    margins: &mut PageMargins,
    value: &str,
    important: bool,
    limits: &StyleLimits,
) {
    let Some(parts) = components(value, limits) else {
        return;
    };
    let Some(values) = parts
        .iter()
        .map(|part| parse_margin(part, limits))
        .collect::<Option<Vec<_>>>()
    else {
        return;
    };
    let sides = match values.as_slice() {
        [all] => [*all; 4],
        [vertical, horizontal] => [*vertical, *horizontal, *vertical, *horizontal],
        [top, horizontal, bottom] => [*top, *horizontal, *bottom, *horizontal],
        [top, right, bottom, left] => [*top, *right, *bottom, *left],
        _ => return,
    };
    let slots = [
        &mut margins.top,
        &mut margins.right,
        &mut margins.bottom,
        &mut margins.left,
    ];
    for (slot, side) in slots.into_iter().zip(sides) {
        set(slot, Some(side), important);
    }
}

/// Canonical CSS text of a `size` or `page-orientation` descriptor.
pub fn descriptor_css(name: &str, value: &str) -> Option<String> {
    match name {
        "page-orientation" => {
            let keyword = value.trim_ascii().to_ascii_lowercase();
            matches!(keyword.as_str(), "upright" | "rotate-left" | "rotate-right")
                .then_some(keyword)
        }
        "size" => size_css(value),
        _ => None,
    }
}

fn size_css(value: &str) -> Option<String> {
    let limits = StyleLimits::default();
    let parts: Vec<String> = value
        .split_ascii_whitespace()
        .map(|part| part.to_ascii_lowercase())
        .collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    match parts.as_slice() {
        [one] => {
            if *one == "auto" || size_orientation(one).is_some() {
                return Some((*one).to_owned());
            }
            if let Some(paper) = paper_size(one) {
                return Some(paper_css(paper).to_owned());
            }
            page_length(one, &limits).map(|_| (*one).to_owned())
        }
        [a, b] => {
            if let (Some(paper), Some(orientation)) = (paper_size(a), size_orientation(b)) {
                return Some(paper_orientation_css(paper, orientation));
            }
            if let (Some(paper), Some(orientation)) = (paper_size(b), size_orientation(a)) {
                return Some(paper_orientation_css(paper, orientation));
            }
            if page_length(a, &limits).is_some() && page_length(b, &limits).is_some() {
                return Some(format!("{a} {b}"));
            }
            None
        }
        _ => None,
    }
}

fn paper_css(paper: PaperSize) -> &'static str {
    match paper {
        PaperSize::A5 => "a5",
        PaperSize::A4 => "a4",
        PaperSize::A3 => "a3",
        PaperSize::B5 => "b5",
        PaperSize::B4 => "b4",
        PaperSize::JisB5 => "jis-b5",
        PaperSize::JisB4 => "jis-b4",
        PaperSize::Letter => "letter",
        PaperSize::Legal => "legal",
        PaperSize::Ledger => "ledger",
    }
}

fn paper_orientation_css(paper: PaperSize, orientation: PageSizeOrientation) -> String {
    let paper = paper_css(paper);
    if orientation == PageSizeOrientation::Portrait {
        paper.to_owned()
    } else {
        format!("{paper} landscape")
    }
}
#[cfg(test)]
mod tests;
