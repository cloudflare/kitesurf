// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! @property typed custom property registration and syntax validation.

#![forbid(unsafe_code)]

use crate::inline_vec::InlineVec;

use crate::computed::bg_filters::{parse_background_images, BgImage};
use crate::computed::shapes::{parse_url, split_tokens, Sep};
use crate::computed::shadows_transforms::parse_transform_list;
use crate::conditional::{parse_resolution, split_top_level};
use crate::limits::StyleLimits;
use crate::cascade::rule_index::contains_substitution;
use crate::properties::ext::syntax::{is_reserved_ident, parse_string_text};
use crate::properties::parse_css_wide;
use crate::syntax::tokenizer::{unescape_css, with_tokens};
use crate::syntax::{parse_stylesheet, AtRule, Rule, Stylesheet, TokenKind};
use crate::values::calc::{
    eval_angle, eval_number, eval_number_or_percentage, eval_time, is_math_function,
    parse_length_or_pct, EvalContext, ResolvedLengthPct,
};

#[cfg(test)]
thread_local! {
    static BATCH_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Supported @property data types.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyntaxType {
    Length,
    Number,
    Percentage,
    LengthPercentage,
    String,
    Color,
    Image,
    Url,
    Integer,
    Angle,
    Time,
    Resolution,
    TransformFunction,
    TransformList,
    CustomIdent,
}

/// How a syntax component accepts multiple values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Multiplier {
    Single,
    Space,
    Comma,
}

/// One parsed syntax component, borrowed for validation and computation.
#[derive(Clone, Copy)]
pub(crate) enum ComponentRef<'a> {
    Type(SyntaxType),
    Keyword(&'a str),
}

/// The first syntax component that matched a value.
#[derive(Clone, Copy)]
pub(crate) struct MatchedComponent<'a> {
    pub item: ComponentRef<'a>,
    pub multiplier: Multiplier,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SyntaxItem {
    Type(SyntaxType),
    Keyword(Box<str>),
}

impl SyntaxItem {
    fn borrowed(&self) -> ComponentRef<'_> {
        match self {
            Self::Type(kind) => ComponentRef::Type(*kind),
            Self::Keyword(keyword) => ComponentRef::Keyword(keyword),
        }
    }

    fn is_length(&self) -> bool {
        matches!(
            self,
            Self::Type(SyntaxType::Length | SyntaxType::LengthPercentage)
        )
    }
}

/// One component of a choice or list syntax string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyntaxComponent {
    item: SyntaxItem,
    multiplier: Multiplier,
}

/// Parsed @property syntax.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PropertySyntax {
    Universal,
    Simple(SyntaxType),
    Complex(Box<[SyntaxComponent]>),
}

impl PropertySyntax {
    /// Whether any alternative is `<url>`.
    pub(crate) fn has_url(&self) -> bool {
        match self {
            Self::Universal => false,
            Self::Simple(kind) => *kind == SyntaxType::Url,
            Self::Complex(components) => components
                .iter()
                .any(|component| component.item == SyntaxItem::Type(SyntaxType::Url)),
        }
    }

    /// Whether computing this syntax needs the element's length context.
    pub(crate) fn needs_length_context(&self) -> bool {
        match self {
            Self::Universal => false,
            Self::Simple(kind) => {
                matches!(kind, SyntaxType::Length | SyntaxType::LengthPercentage)
            }
            Self::Complex(components) => components
                .iter()
                .any(|component| component.item.is_length()),
        }
    }
}

/// One registered typed custom property.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyRegistration {
    pub name: String,
    pub syntax: PropertySyntax,
    pub inherits: bool,
    /// Computed initial value text, resolved once when the rule is registered.
    pub initial_value: Option<String>,
}

/// Registry of parsed @property rules.
#[derive(Clone, Debug, Default)]
pub struct PropertyRegistry {
    regs: Vec<PropertyRegistration>,
    /// Indices into `regs`, sorted by name for binary-search lookup.
    sorted: Vec<u32>,
    /// Whether any registered syntax resolves values in a length context.
    length_context: bool,
    length_context_count: usize,
    /// Changes with the content, so caches keyed by the registry can be dropped.
    revision: u64,
}

/// Next registry revision; nonzero so a fresh pool never matches it.
static NEXT_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_revision() -> u64 {
    NEXT_REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl PropertyRegistry {
    pub fn parse_at_property_rules(src: &str, limits: &StyleLimits) -> Self {
        let sheet = parse_stylesheet(src, limits);
        let mut registry = Self::default();
        registry.register_from_stylesheet(src, &sheet, limits);
        registry
    }

    pub fn register_from_stylesheet(
        &mut self,
        src: &str,
        sheet: &Stylesheet,
        limits: &StyleLimits,
    ) {
        let regs = sheet
            .rules
            .iter()
            .filter_map(|rule| match rule {
                Rule::At(at) if is_property_at_rule(src, at) => {
                    parse_one_property(src, sheet, at, limits)
                }
                _ => None,
            })
            .collect();
        self.register_batch(regs);
    }

    /// Adds parsed registrations in source order; the last one for a name wins.
    pub(crate) fn register_batch(&mut self, new_regs: Vec<PropertyRegistration>) {
        if new_regs.is_empty() {
            return;
        }
        self.revision = next_revision();
        #[cfg(test)]
        BATCH_WORK.with(|work| work.set(work.get() + self.regs.len()));
        self.regs.extend(new_regs);
        let mut slots: Vec<u32> = (0..self.regs.len() as u32).collect();
        let regs = &self.regs;
        slots.sort_by(|&a, &b| {
            regs[a as usize]
                .name
                .cmp(&regs[b as usize].name)
                .then(a.cmp(&b))
        });
        let mut winners: Vec<Option<u32>> = vec![None; self.regs.len()];
        let mut i = 0usize;
        while i < slots.len() {
            let Some(&first) = slots.get(i) else {
                break;
            };
            let Some(name) = self.regs.get(first as usize).map(|r| r.name.as_str()) else {
                break;
            };
            let mut j = i + 1;
            while j < slots.len()
                && self
                    .regs
                    .get(slots[j] as usize)
                    .is_some_and(|r| r.name == name)
            {
                j += 1;
            }
            if let (Some(slot), Some(&winner)) = (winners.get_mut(first as usize), slots.get(j - 1))
            {
                *slot = Some(winner);
            }
            i = j;
        }
        self.sorted.clear();
        self.length_context = false;
        self.length_context_count = 0;
        let mut old: Vec<Option<PropertyRegistration>> = std::mem::take(&mut self.regs)
            .into_iter()
            .map(Some)
            .collect();
        let mut regs = Vec::with_capacity(old.len());
        let mut remap: Vec<Option<u32>> = vec![None; old.len()];
        for (slot, winner) in winners.into_iter().enumerate() {
            let Some(winner) = winner else {
                continue;
            };
            let Some(reg) = old.get_mut(winner as usize).and_then(Option::take) else {
                continue;
            };
            if let Some(target) = remap.get_mut(slot) {
                *target = Some(regs.len() as u32);
            }
            regs.push(reg);
        }
        let mut sorted = Vec::with_capacity(regs.len());
        for first in slots {
            if let Some(Some(slot)) = remap.get(first as usize) {
                sorted.push(*slot);
            }
        }
        self.regs = regs;
        self.sorted = sorted;
        self.length_context_count = self
            .regs
            .iter()
            .filter(|entry| entry.syntax.needs_length_context())
            .count();
        self.length_context = self.length_context_count > 0;
    }

    pub fn register(&mut self, reg: PropertyRegistration) {
        self.revision = next_revision();
        let mut lo = 0;
        let mut hi = self.sorted.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let slot = self.sorted[mid] as usize;
            match self.regs[slot].name.as_str().cmp(reg.name.as_str()) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let old = self.regs[slot].syntax.needs_length_context();
                    let new = reg.syntax.needs_length_context();
                    self.regs[slot] = reg;
                    self.update_length_context(old, new);
                    return;
                }
            }
        }
        let slot = self.regs.len() as u32;
        if reg.syntax.needs_length_context() {
            self.length_context_count += 1;
            self.length_context = true;
        }
        self.regs.push(reg);
        self.sorted.insert(lo, slot);
    }

    fn update_length_context(&mut self, old: bool, new: bool) {
        if old && !new {
            self.length_context_count = self.length_context_count.saturating_sub(1);
        } else if !old && new {
            self.length_context_count += 1;
        }
        self.length_context = self.length_context_count > 0;
    }

    /// Revision of the registry content; changes when any rule is registered.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn needs_length_context(&self) -> bool {
        self.length_context
    }

    pub fn get(&self, name: &str) -> Option<&PropertyRegistration> {
        let name = name.trim();
        let pos = self
            .sorted
            .binary_search_by(|&slot| self.regs[slot as usize].name.as_str().cmp(name))
            .ok()?;
        self.regs.get(self.sorted[pos] as usize)
    }

    pub fn is_empty(&self) -> bool {
        self.regs.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, PropertyRegistration> {
        self.regs.iter()
    }

    pub fn validate_value(syntax: &PropertySyntax, value: &str, limits: &StyleLimits) -> bool {
        validate_and_match(syntax, value, limits).is_some()
    }
}

fn is_property_at_rule(src: &str, at: &AtRule) -> bool {
    let raw = at.name_span.slice(src).trim();
    raw.strip_prefix('@')
        .unwrap_or(raw)
        .eq_ignore_ascii_case("property")
}

pub(crate) fn parse_one_property(
    src: &str,
    sheet: &Stylesheet,
    at: &AtRule,
    limits: &StyleLimits,
) -> Option<PropertyRegistration> {
    let name = dashed_ident_name(at.prelude_span.slice(src).trim())?;
    let start = at.decl_start as usize;
    let end = start.saturating_add(at.decl_len as usize);
    let end = end.min(sheet.decls.len());
    let decls = sheet.decls.get(start..end)?;
    let syntax = decls
        .iter()
        .rev()
        .filter(|decl| {
            !decl.important
                && decl
                    .name_span
                    .slice(src)
                    .trim()
                    .eq_ignore_ascii_case("syntax")
        })
        .find_map(|decl| parse_syntax_value(decl.value_span.slice(src)))?;
    let inherits = decls
        .iter()
        .rev()
        .filter(|decl| {
            !decl.important
                && decl
                    .name_span
                    .slice(src)
                    .trim()
                    .eq_ignore_ascii_case("inherits")
        })
        .find_map(|decl| parse_inherits(decl.value_span.slice(src)))?;
    let initial_value = match decls
        .iter()
        .rev()
        .filter(|decl| {
            !decl.important
                && decl
                    .name_span
                    .slice(src)
                    .trim()
                    .eq_ignore_ascii_case("initial-value")
        })
        .find_map(|decl| parse_initial_value(&syntax, decl.value_span.slice(src).trim(), limits))
    {
        Some(value) => Some(value),
        None if matches!(syntax, PropertySyntax::Universal) => None,
        None => return None,
    };
    let mut prefixed = String::with_capacity(name.len() + 2);
    prefixed.push_str("--");
    prefixed.push_str(&unescape_css(name));
    Some(PropertyRegistration {
        name: prefixed,
        syntax,
        inherits,
        initial_value,
    })
}

/// The name of an `@property` prelude when it is exactly one dashed identifier.
fn dashed_ident_name(prelude: &str) -> Option<&str> {
    if !prelude.starts_with("--") {
        return None;
    }
    with_tokens(prelude, &StyleLimits::default(), |tokens| {
        let [first, second] = tokens else {
            return None;
        };
        if !matches!(first.kind, TokenKind::Ident) || !matches!(second.kind, TokenKind::Eof) {
            return None;
        }
        first
            .span
            .slice(prelude)
            .strip_prefix("--")
            .filter(|rest| !rest.is_empty())
    })
}

/// Validate `value` against `syntax` and return the matched component, `None` for `*`.
fn validate_and_match<'a>(
    syntax: &'a PropertySyntax,
    value: &str,
    limits: &StyleLimits,
) -> Option<Option<MatchedComponent<'a>>> {
    let value = value.trim();
    with_tokens(value, limits, |tokens| {
        if matches!(syntax, PropertySyntax::Universal) {
            return Some(None);
        }
        (tokens.len() > 1)
            .then(|| matching_component(syntax, value, limits))
            .flatten()
            .map(Some)
    })
}

fn parse_initial_value(syntax: &PropertySyntax, raw: &str, limits: &StyleLimits) -> Option<String> {
    if contains_substitution(raw) {
        return None;
    }
    // The stored value is exposed as CSS text, so it must re-parse as one value.
    let closed = crate::properties::ext::syntax::declaration_value(raw, limits)?;
    let raw = closed.as_ref();
    if parse_css_wide(raw).is_some() {
        return None;
    }
    // Chrome caps one variable value at max_var_bytes.
    if raw.len() > limits.max_var_bytes {
        return None;
    }
    let matched = validate_and_match(syntax, raw, limits)?;
    if !initial_independent(matched, raw, limits) {
        return None;
    }
    let eval = EvalContext::default();
    let computed = crate::cascade::apply::registered_value(syntax, raw, limits, Some(&eval));
    Some(computed_initial_value(matched, computed.as_str(), limits))
}

fn computed_initial_value(
    matched: Option<MatchedComponent<'_>>,
    value: &str,
    limits: &StyleLimits,
) -> String {
    let Some(MatchedComponent {
        item: ComponentRef::Type(SyntaxType::Color),
        multiplier,
    }) = matched
    else {
        return value.to_owned();
    };
    if multiplier == Multiplier::Single {
        return crate::computed::serialize::fmt_computed_color(value, limits)
            .unwrap_or_else(|| value.to_owned());
    }
    let Some(items) = list_items(value, multiplier, limits) else {
        return value.to_owned();
    };
    let separator = if multiplier == Multiplier::Comma {
        ", "
    } else {
        " "
    };
    let mut out = String::new();
    for (index, part) in items.iter().enumerate() {
        if index > 0 {
            out.push_str(separator);
        }
        let part = part.trim_ascii();
        match crate::computed::serialize::fmt_computed_color(part, limits) {
            Some(color) => out.push_str(&color),
            None => out.push_str(part),
        }
    }
    out
}

fn parse_syntax_value(raw: &str) -> Option<PropertySyntax> {
    parse_syntax_text(&parse_string_text(raw.trim())?)
}

/// Parse a syntax definition that is already decoded, as in attr()'s `type()`.
pub(crate) fn parse_syntax_text(text: &str) -> Option<PropertySyntax> {
    let text = text.trim();
    if text == "*" {
        return Some(PropertySyntax::Universal);
    }
    if text.is_empty() {
        return None;
    }
    let parts = split_top_level(text, |_, _, ch| (ch == '|').then_some(1));
    let mut components = Vec::with_capacity(parts.len());
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let (item, multiplier) = parse_component(part)?;
        components.push(SyntaxComponent { item, multiplier });
    }
    if components.len() == 1 && components[0].multiplier == Multiplier::Single {
        return match components.remove(0).item {
            SyntaxItem::Type(kind) => Some(PropertySyntax::Simple(kind)),
            item => {
                let component = SyntaxComponent {
                    item,
                    multiplier: Multiplier::Single,
                };
                Some(PropertySyntax::Complex(vec![component].into_boxed_slice()))
            }
        };
    }
    Some(PropertySyntax::Complex(components.into_boxed_slice()))
}

fn parse_component(text: &str) -> Option<(SyntaxItem, Multiplier)> {
    let (body, multiplier) = match text.as_bytes().last().copied() {
        Some(b'+') => (&text[..text.len() - 1], Multiplier::Space),
        Some(b'#') => (&text[..text.len() - 1], Multiplier::Comma),
        _ => (text, Multiplier::Single),
    };
    if body.is_empty() {
        return None;
    }
    let item = if body.starts_with('<') {
        let kind = parse_data_type(body)?;
        if multiplier != Multiplier::Single && kind == SyntaxType::TransformList {
            return None;
        }
        SyntaxItem::Type(kind)
    } else {
        let ident = unescape_css(body);
        if !valid_custom_ident(ident.as_ref()) {
            return None;
        }
        SyntaxItem::Keyword(ident.into_owned().into_boxed_str())
    };
    Some((item, multiplier))
}

fn parse_data_type(text: &str) -> Option<SyntaxType> {
    let kinds = [
        ("<length>", SyntaxType::Length),
        ("<number>", SyntaxType::Number),
        ("<percentage>", SyntaxType::Percentage),
        ("<length-percentage>", SyntaxType::LengthPercentage),
        ("<string>", SyntaxType::String),
        ("<color>", SyntaxType::Color),
        ("<image>", SyntaxType::Image),
        ("<url>", SyntaxType::Url),
        ("<integer>", SyntaxType::Integer),
        ("<angle>", SyntaxType::Angle),
        ("<time>", SyntaxType::Time),
        ("<resolution>", SyntaxType::Resolution),
        ("<transform-function>", SyntaxType::TransformFunction),
        ("<transform-list>", SyntaxType::TransformList),
        ("<custom-ident>", SyntaxType::CustomIdent),
    ];
    kinds
        .iter()
        .find(|(name, _)| *name == text)
        .map(|&(_, kind)| kind)
}

pub(crate) fn matching_component<'a>(
    syntax: &'a PropertySyntax,
    value: &str,
    limits: &StyleLimits,
) -> Option<MatchedComponent<'a>> {
    let value = value.trim();
    let check = |item: ComponentRef<'a>, multiplier: Multiplier| {
        item_matches(item, multiplier, value, limits)
            .then_some(MatchedComponent { item, multiplier })
    };
    match syntax {
        PropertySyntax::Universal => None,
        PropertySyntax::Simple(kind) => check(ComponentRef::Type(*kind), Multiplier::Single),
        PropertySyntax::Complex(components) => {
            // Single-item keywords compare one unescaped copy of the value.
            let mut unescaped = None;
            components.iter().find_map(|component| {
                let item = component.item.borrowed();
                let matched = match (item, component.multiplier) {
                    (ComponentRef::Keyword(keyword), Multiplier::Single) => {
                        unescaped
                            .get_or_insert_with(|| unescape_css(value))
                            .as_ref()
                            == keyword
                    }
                    _ => item_matches(item, component.multiplier, value, limits),
                };
                matched.then_some(MatchedComponent {
                    item,
                    multiplier: component.multiplier,
                })
            })
        }
    }
}

fn item_matches(
    item: ComponentRef<'_>,
    multiplier: Multiplier,
    value: &str,
    limits: &StyleLimits,
) -> bool {
    if multiplier == Multiplier::Single {
        return valid_item(item, value, limits);
    }
    list_items(value, multiplier, limits).is_some_and(|items| {
        items
            .iter()
            .all(|part| valid_item(item, part.trim_ascii(), limits))
    })
}

pub(crate) fn list_items<'a>(
    value: &'a str,
    multiplier: Multiplier,
    limits: &StyleLimits,
) -> Option<InlineVec<&'a str, 4>> {
    let (sep, keep_empty) = match multiplier {
        Multiplier::Space => (Sep::Whitespace, false),
        Multiplier::Comma => (Sep::Comma, true),
        Multiplier::Single => return None,
    };
    let items = split_tokens(value.trim_ascii(), sep, limits, keep_empty)?;
    if items.is_empty() || items.iter().any(|part| part.trim_ascii().is_empty()) {
        return None;
    }
    Some(items)
}

fn valid_item(item: ComponentRef<'_>, value: &str, limits: &StyleLimits) -> bool {
    match item {
        ComponentRef::Keyword(keyword) => unescape_css(value).as_ref() == keyword,
        ComponentRef::Type(kind) => valid_type(kind, value, limits),
    }
}

fn valid_type(kind: SyntaxType, value: &str, limits: &StyleLimits) -> bool {
    let ctx = EvalContext::default();
    if is_math_function(value) {
        match kind {
            SyntaxType::Number => {
                return eval_number(value, &ctx, limits).is_some();
            }
            SyntaxType::Integer => {
                return eval_number(value, &ctx, limits)
                    .is_some_and(|number| number.fract() == 0.0);
            }
            SyntaxType::Percentage => {
                return value.contains('%')
                    && eval_number_or_percentage(value, &ctx, limits).is_some();
            }
            SyntaxType::Angle => return eval_angle(value, &ctx, limits).is_some(),
            _ => {}
        }
    }
    match kind {
        SyntaxType::Length => valid_length(value, limits, false),
        SyntaxType::Number => parse_number(value).is_some(),
        SyntaxType::Percentage => value
            .strip_suffix('%')
            .is_some_and(|number| parse_number(number).is_some()),
        SyntaxType::LengthPercentage => valid_length(value, limits, true),
        SyntaxType::String => parse_string_text(value).is_some(),
        SyntaxType::Color => {
            crate::values::color::parse_specified_color(value, false, &ctx, limits).is_some()
        }
        SyntaxType::Image => parse_background_images(
            value,
            &ctx,
            false,
            limits,
            &mut crate::computed::StylePool::new(),
        )
        .is_some_and(|images| images.len() == 1 && !matches!(images.first(), Some(BgImage::None))),
        SyntaxType::Url => parse_url(value).is_some(),
        SyntaxType::Integer => {
            crate::cascade::rule_index::compiled_val::signed_int_clamped(value).is_some()
        }
        SyntaxType::Angle => valid_angle(value),
        SyntaxType::Time => eval_time(value, &ctx, limits).is_some(),
        SyntaxType::Resolution => parse_resolution(value).is_some(),
        SyntaxType::TransformFunction => {
            parse_transform_list(value, &ctx, limits).is_some_and(|ops| ops.len() == 1)
        }
        SyntaxType::TransformList => parse_transform_list(value, &ctx, limits).is_some(),
        SyntaxType::CustomIdent => valid_custom_ident(unescape_css(value).as_ref()),
    }
}

fn initial_independent(
    matched: Option<MatchedComponent<'_>>,
    value: &str,
    limits: &StyleLimits,
) -> bool {
    let Some(matched) = matched else {
        return true;
    };
    if matched.multiplier == Multiplier::Single {
        return item_independent(matched.item, value.trim_ascii(), limits);
    }
    list_items(value, matched.multiplier, limits).is_some_and(|items| {
        items
            .iter()
            .all(|part| item_independent(matched.item, part.trim_ascii(), limits))
    })
}

fn item_independent(item: ComponentRef<'_>, value: &str, limits: &StyleLimits) -> bool {
    match item {
        ComponentRef::Type(SyntaxType::Length | SyntaxType::LengthPercentage) => {
            length_independent(value, limits)
        }
        ComponentRef::Type(SyntaxType::Color) => color_independent(value, limits),
        _ => true,
    }
}

/// Pixels of a length that depends on nothing but the element and root font sizes.
pub(crate) fn font_relative_px(
    value: &str,
    ctx: &EvalContext,
    limits: &StyleLimits,
) -> Option<f32> {
    let Some(ResolvedLengthPct::Px(px)) = parse_length_or_pct(value, ctx, limits) else {
        return None;
    };
    let other = parse_length_or_pct(
        value,
        &other_context(ctx.font_size, ctx.root_font_size),
        limits,
    );
    (other == Some(ResolvedLengthPct::Px(px))).then_some(px)
}

/// A context where every input but the font sizes differs from a usual one.
fn other_context(font_size: f32, root_font_size: f32) -> EvalContext {
    EvalContext {
        font_size,
        root_font_size,
        viewport_width: 640.0,
        viewport_height: 360.0,
        container_width: 640.0,
        container_height: 360.0,
        line_height: 38.4,
        root_line_height: 38.4,
        ch_ratio: 1.0,
        ex_ratio: 1.0,
        ic_ratio: 2.0,
        cap_ratio: 1.0,
        sibling_index: 2,
        sibling_count: 3,
        writing_mode: crate::computed::WritingMode::VerticalRl,
        ..EvalContext::default()
    }
}

fn length_independent(value: &str, limits: &StyleLimits) -> bool {
    let usual = parse_length_or_pct(value, &EvalContext::default(), limits);
    usual.is_some() && usual == parse_length_or_pct(value, &other_context(32.0, 32.0), limits)
}

/// Whether a color needs no lengths; `currentcolor` and `light-dark()` are allowed.
fn color_independent(value: &str, limits: &StyleLimits) -> bool {
    let eval = EvalContext::default();
    let black = crate::values::color::Color::BLACK;
    let resolve = |eval: &EvalContext| {
        let spec = crate::values::color::parse_specified_color(value, false, eval, limits)?;
        let mut out = String::new();
        spec.resolve_with_palette(black, false, black, eval, limits)
            .write(&mut out);
        Some(out)
    };
    let usual = resolve(&eval);
    usual.is_some() && usual == resolve(&other_context(32.0, 32.0))
}

fn parse_inherits(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_number(value: &str) -> Option<f32> {
    let number: f32 = value.parse().ok()?;
    number.is_finite().then_some(number)
}

fn valid_length(value: &str, limits: &StyleLimits, allow_pct: bool) -> bool {
    let ctx = EvalContext::default();
    match parse_length_or_pct(value, &ctx, limits) {
        Some(ResolvedLengthPct::Px(_)) => true,
        Some(ResolvedLengthPct::Pct(_)) => allow_pct,
        Some(ResolvedLengthPct::Calc { pct, .. }) => allow_pct || pct == 0.0,
        None => false,
    }
}

fn valid_angle(value: &str) -> bool {
    let end = value
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')))
        .unwrap_or(value.len());
    let (Some(number), Some(unit)) = (value.get(..end), value.get(end..)) else {
        return false;
    };
    let unit = unit.to_ascii_lowercase();
    let valid_unit = ["deg", "rad", "grad", "turn"].contains(&unit.as_str());
    parse_number(number).is_some() && valid_unit
}

fn ident_start_char(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

fn valid_custom_ident(value: &str) -> bool {
    if matches!(value, "-" | "--") || is_reserved_ident(value) {
        return false;
    }
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let starts_ok = if first == '-' {
        chars
            .next()
            .is_some_and(|c| ident_start_char(c) || c == '-')
    } else {
        ident_start_char(first)
    };
    starts_ok && chars.all(ident_char)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_registry(src: &str, limits: &StyleLimits) -> PropertyRegistry {
        PropertyRegistry::parse_at_property_rules(src, limits)
    }

    fn registered_syntax(
        syntax: &str,
        initial: &str,
        limits: &StyleLimits,
    ) -> Option<PropertySyntax> {
        let src = format!(
            "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {initial} }}"
        );
        parse_registry(&src, limits)
            .get("--x")
            .map(|reg| reg.syntax.clone())
    }

    #[test]
    fn parses_and_validates_property_registrations() {
        let limits = StyleLimits::default();
        let src = "@property --gap { syntax: \"<length>\"; inherits: true; initial-value: 0px; } \
                   @property --op { syntax: \"*\"; inherits: false; }";
        let registry = parse_registry(src, &limits);
        let gap = registry.get("--gap").unwrap();
        assert_eq!(gap.syntax, PropertySyntax::Simple(SyntaxType::Length));
        assert!(gap.inherits);
        assert_eq!(gap.initial_value.as_deref(), Some("0px"));
        let op = registry.get("--op").unwrap();
        assert_eq!(op.syntax, PropertySyntax::Universal);
        assert!(!op.inherits);
        let ok = |kind, value| {
            PropertyRegistry::validate_value(&PropertySyntax::Simple(kind), value, &limits)
        };
        assert!(ok(SyntaxType::Length, "12px"));
        assert!(!ok(SyntaxType::Length, "50%"));
        assert!(ok(SyntaxType::Color, "#fff"));
        assert!(ok(SyntaxType::Angle, "45deg"));
        assert!(ok(SyntaxType::CustomIdent, "ease-in"));
        assert!(!ok(SyntaxType::Integer, "1.5"));
        assert!(ok(SyntaxType::Integer, "-109"));
        assert!(ok(SyntaxType::Integer, "+5"));
        assert!(ok(SyntaxType::Integer, "9999999999"));
        assert!(!ok(SyntaxType::Integer, "+"));
        assert!(ok(SyntaxType::Number, "-2.5"));
        assert!(ok(SyntaxType::Percentage, "25%"));
        assert!(ok(SyntaxType::Number, "calc(1/2)"));
        assert!(ok(SyntaxType::Integer, "calc(2 + 1)"));
        assert!(ok(SyntaxType::Percentage, "calc(25% + 25%)"));
        assert!(ok(SyntaxType::Angle, "calc(45deg * 2)"));
        assert!(!ok(SyntaxType::Number, "calc(1px)"));
        assert!(!ok(SyntaxType::Integer, "calc(1/2)"));
        assert!(!ok(SyntaxType::Percentage, "calc(1/2)"));
        assert!(!ok(SyntaxType::Angle, "calc(2)"));
        assert!(ok(SyntaxType::LengthPercentage, "calc(10px + 5%)"));
        let mut custom = PropertyRegistry::default();
        custom.register(PropertyRegistration {
            name: "--x".into(),
            syntax: PropertySyntax::Universal,
            inherits: false,
            initial_value: None,
        });
        assert!(custom.get("--x").is_some());
        let sheet = parse_stylesheet(src, &limits);
        let mut from_sheet = PropertyRegistry::default();
        assert!(from_sheet.is_empty());
        from_sheet.register_from_stylesheet(src, &sheet, &limits);
        assert_eq!(from_sheet.iter().count(), 2);
        assert!(from_sheet.get("--gap").is_some());
    }

    #[test]
    fn parses_syntax_lists_choices_and_rejects_invalid_strings() {
        let limits = StyleLimits::default();
        let valid = [
            ("*", "a"),
            ("<length>+", "2px 8px"),
            ("<length>#", "2px, 8px"),
            ("<length> | auto", "auto"),
            ("auto | <length>", "2px"),
            ("small | medium", "small"),
            ("<length>+ | <percentage>", "2px 8px"),
            ("<color>#", "red, blue"),
            ("<string>", "'x'"),
            ("<image>", "linear-gradient(red, blue)"),
            ("<url>", "url(a)"),
            ("<time>", "2s"),
            ("<resolution>", "10dpi"),
            ("<transform-function>", "translateX(2px)"),
            ("<transform-list>", "scale(2) rotate(90deg)"),
            ("<transform-list>", "none"),
            ("<custom-ident>", "ease-in"),
            ("<integer>", "-109"),
            ("<angle>", "10deg"),
            ("<number>", "2.5"),
        ];
        for (syntax, initial) in valid {
            assert!(
                registered_syntax(syntax, initial, &limits).is_some(),
                "{syntax}"
            );
        }
        let invalid = [
            "",
            "|",
            "<length>++",
            "<foo>",
            "<transform-list>+",
            "initial",
            "<length> |",
        ];
        for syntax in invalid {
            assert!(
                registered_syntax(syntax, "1px", &limits).is_none(),
                "{syntax:?}"
            );
        }
        assert!(registered_syntax("<length>", "1px", &limits).is_some());
    }

    #[test]
    fn validates_component_values_and_multipliers() {
        let limits = StyleLimits::default();
        let parse = |syntax: &str| {
            let initial = match syntax {
                "small | medium" => "small",
                "<string>" => "'x'",
                "<image>" | "<url>" => "url(a)",
                "<time>" => "2s",
                "<resolution>" => "10dpi",
                "<transform-function>" => "translateX(2px)",
                "<transform-list>" => "scale(2)",
                "<integer>" => "-109",
                "<angle>" => "10deg",
                "<custom-ident>" => "ease-in",
                _ => "1px",
            };
            registered_syntax(syntax, initial, &limits)
        };
        let cases: [(&str, &str, bool); 29] = [
            ("<length>+", "2px 8px", true),
            ("<length>+", "2px, 8px", false),
            ("<length>#", "2px, 8px", true),
            ("<length>#", "2px 8px", false),
            ("<length> | auto", "auto", true),
            ("auto | <length>", "2px", true),
            ("small | medium", "medium", true),
            ("small | medium", "large", false),
            ("<length>+ | <percentage>", "2px 8px", true),
            ("<percentage> | <length>+", "10%", true),
            ("<string>", "'x'", true),
            ("<string>", "1px", false),
            ("<image>", "url(a)", true),
            ("<image>", "none", false),
            ("<url>", "url(a)", true),
            ("<url>", "banana.png", false),
            ("<time>", "2s", true),
            ("<time>", "2px", false),
            ("<resolution>", "10dpi", true),
            ("<resolution>", "-5dppx", false),
            ("<transform-function>", "translateX(2px)", true),
            ("<transform-function>", "scale()", false),
            ("<transform-function>", "none", false),
            ("<transform-list>", "scale(2) rotate(90deg)", true),
            ("<transform-list>", "none", true),
            ("<transform-list>", "b", false),
            ("<integer>", "-109", true),
            ("<angle>", "10deg", true),
            ("<custom-ident>", "ease-in", true),
        ];
        for (syntax, value, expected) in cases {
            let parsed = parse(syntax).expect(syntax);
            assert_eq!(
                PropertyRegistry::validate_value(&parsed, value, &limits),
                expected,
                "{syntax} {value}"
            );
        }
    }

    #[test]
    fn registers_many_properties_with_last_wins_and_trimmed_lookup() {
        let mut registry = PropertyRegistry::default();
        for i in 0..2_000 {
            registry.register(PropertyRegistration {
                name: format!("--p{i}"),
                syntax: PropertySyntax::Simple(SyntaxType::Number),
                inherits: false,
                initial_value: None,
            });
        }
        assert_eq!(registry.iter().count(), 2_000);
        registry.register(PropertyRegistration {
            name: "--p0".into(),
            syntax: PropertySyntax::Simple(SyntaxType::Color),
            inherits: true,
            initial_value: Some("#fff".into()),
        });
        assert_eq!(registry.iter().count(), 2_000);
        assert_eq!(registry.iter().next().unwrap().name, "--p0");
        let first = registry.get("  --p0  ").unwrap();
        assert_eq!(first.syntax, PropertySyntax::Simple(SyntaxType::Color));
        assert!(first.inherits);
        assert_eq!(first.initial_value.as_deref(), Some("#fff"));
        assert!(registry.get("--p1999").is_some());
        assert!(registry.get("--missing").is_none());
    }

    #[test]
    fn batch_registration_matches_incremental_last_wins() {
        let limits = StyleLimits::default();
        let src = "@property --a { syntax: \"<color>\"; inherits: false; initial-value: red } \
                   @property --b { syntax: \"<number>\"; inherits: false; initial-value: 1 } \
                   @property --a { syntax: \"<length>\"; inherits: true; initial-value: 2px }";
        let sheet = parse_stylesheet(src, &limits);
        let mut batch = PropertyRegistry::default();
        batch.register_from_stylesheet(src, &sheet, &limits);
        let mut incremental = PropertyRegistry::default();
        for rule in &sheet.rules {
            let Rule::At(at) = rule else {
                continue;
            };
            if let Some(reg) = parse_one_property(src, &sheet, at, &limits) {
                incremental.register(reg);
            }
        }
        let batch_iter: Vec<_> = batch.iter().collect();
        let incremental_iter: Vec<_> = incremental.iter().collect();
        assert_eq!(batch_iter, incremental_iter);
        let a = batch.get("--a").expect("--a registered");
        assert_eq!(a.syntax, PropertySyntax::Simple(SyntaxType::Length));
        assert!(a.inherits);
    }

    #[test]
    fn wpt_syntax_parsing_cases() {
        let limits = StyleLimits::default();
        let valid = [
            ("--foo | <color>", "--foo"),
            ("--foo+", "--foo --foo"),
            ("<integer>+ | <percentage>+ | <length>+", "1px 1px"),
            ("<transform-function>|<integer>", "5"),
        ];
        for (syntax, initial) in valid {
            assert!(
                registered_syntax(syntax, initial, &limits).is_some(),
                "{syntax} {initial}"
            );
        }
        let invalid = [
            ("<angle>", "0"),
            ("<integer>", "1.0"),
            ("<integer>", "1e0"),
            ("<percentage>", "0"),
            ("<string>", "foo"),
            ("<length>#", ""),
            ("Foo | bar", "foo"),
            ("<length> | *", "10px"),
            ("banana,nya", "banana"),
            ("default", "default"),
        ];
        for (syntax, initial) in invalid {
            assert!(
                registered_syntax(syntax, initial, &limits).is_none(),
                "{syntax} {initial}"
            );
        }
    }

    #[test]
    fn wpt_at_property_rules_drop_invalid_registrations() {
        let limits = StyleLimits::default();
        let dropped = [
            "@property --x { syntax: <color>; inherits: false; initial-value: red }",
            "@property --x { syntax: foo | bar; inherits: false; initial-value: foo }",
            "@property --x { syntax: \"<length>\"; inherits: \"true\"; initial-value: 10px }",
            "@property foo { syntax: \"<length>\"; inherits: false; initial-value: 10px }",
            "@property -foo { syntax: \"<length>\"; inherits: false; initial-value: 10px }",
        ];
        for src in dropped {
            let registry = parse_registry(src, &limits);
            assert!(registry.get("--x").is_none(), "{src}");
            assert!(registry.get("--foo").is_none(), "{src}");
            let last_valid = parse_registry(
                "@property --x { syntax: \"<length>\"; inherits: false; initial-value: 10px; \
             initial-value: red }",
                &limits,
            );
            assert_eq!(
                last_valid
                    .get("--x")
                    .and_then(|reg| reg.initial_value.as_deref()),
                Some("10px")
            );
            let universal_invalid = parse_registry(
                "@property --x { syntax: \"*\"; inherits: true; initial-value: var(--y) }",
                &limits,
            );
            assert_eq!(
                universal_invalid
                    .get("--x")
                    .map(|reg| reg.initial_value.as_deref()),
                Some(None)
            );
            assert_eq!(reg.initial_value, None);
            let empty = parse_registry(
                "@property --e { syntax: \"*\"; inherits: false; initial-value: ; }",
                &limits,
            );
            let reg = empty.get("--e").expect("empty universal initial value");
            assert_eq!(reg.initial_value.as_deref(), Some(""));
            let dropped_empty = parse_registry(
                "@property --t { syntax: \"<length>\"; inherits: false; initial-value: ; }",
                &limits,
            );
            assert!(dropped_empty.get("--t").is_none());
        }

        #[test]
        fn property_batches_flush_once_across_sheets() {
            use crate::cascade::build_rule_index;
            use crate::dom::DefaultMediaEnv;
            let (limits, media) = (StyleLimits::default(), DefaultMediaEnv::default());
            let work = |sheets: usize| -> usize {
                let owned: Vec<String> = (0..sheets)
                    .map(|i| format!("@property --p{i} {{syntax:\"*\";inherits:false}}"))
                    .collect();
                let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
                BATCH_WORK.with(|work| work.set(0));
                let index = build_rule_index("", &refs, &media, &limits);
                assert_eq!(index.properties.iter().count(), sheets);
                BATCH_WORK.with(|work| work.get())
            };
            let (small, large) = (work(200), work(400));
            assert!(large <= small * 3, "batch work=({small},{large})");
            let a = "@property --x {syntax:\"*\";inherits:false}";
            let b = "@property --x {syntax:\"<length>\";inherits:true;initial-value:1px}";
            let index = build_rule_index("", &[a, b], &media, &limits);
            assert!(index.properties.get("--x").is_some_and(|x| x.inherits));
        }

        #[test]
        fn at_property_name_is_one_dashed_ident_and_initial_value_is_closed() {
            let limits = StyleLimits::default();
            let odd = parse_registry(
                "@property --a b { syntax: \"*\"; inherits: false }",
                &limits,
            );
            assert!(odd.iter().next().is_none());
            let bad = parse_registry(
                "@property --x { syntax: \"<length>\"; inherits: false; initial-value: ) }",
                &limits,
            );
            assert!(bad.get("--x").is_none());
            let universal_bad = parse_registry(
                "@property --x { syntax: \"*\"; inherits: false; initial-value: ) }",
                &limits,
            );
            let reg = universal_bad
                .get("--x")
                .expect("universal registration kept");
            assert_eq!(reg.initial_value, None);
            let universal = PropertySyntax::Universal;
            assert_eq!(
                parse_initial_value(&universal, "(", &limits).as_deref(),
                Some("()")
            );
            assert_eq!(
                parse_initial_value(&universal, "a (b) c", &limits).as_deref(),
                Some("a (b) c")
            );
            assert_eq!(
                parse_initial_value(&universal, "a\0b", &limits).as_deref(),
                Some("a\u{FFFD}b")
            );
            assert_eq!(parse_initial_value(&universal, "a; b", &limits), None);
            assert_eq!(parse_initial_value(&universal, "\"a\nb\"", &limits), None);
        }

        #[test]
        fn string_values_are_exactly_one_string_token() {
            let limits = StyleLimits::default();
            let ok = |value| {
                PropertyRegistry::validate_value(
                    &PropertySyntax::Simple(SyntaxType::String),
                    value,
                    &limits,
                )
            };
            assert!(ok("\"x\""));
            assert!(ok("'a b'"));
            assert!(!ok("\"x\"; } .b { color: red }"));
            assert!(!ok("\"x\" \"y\""));
            assert!(!ok("x"));
            assert!(!ok("\"x"));
        }

        #[test]
        fn initial_value_is_capped_by_bytes_not_syntax_alternatives() {
            let limits = StyleLimits::default();
            let register = |syntax: &str, initial: &str, limits: &StyleLimits| {
                let src = format!(
                "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {initial} }}"
            );
                parse_registry(&src, limits).get("--x").is_some()
            };
            let wide = vec!["<length>+"; 65].join("|");
            assert!(register(&wide, "1px", &limits));
            let tight = StyleLimits {
                max_var_bytes: 32,
                ..StyleLimits::default()
            };
            let syntax = ["<length>+"; 4].join("|");
            assert!(register(&syntax, "1px 1px 1px", &tight));
            let long = format!("\"{}\"", "a".repeat(40));
            assert!(!register("<string>", &long, &tight));
        }

        #[test]
        fn property_initial_value_under_2mib_not_rejected_by_component_count() {
            let limits = StyleLimits::default();
            let alts = (0..100)
                .map(|i| format!("k{i}"))
                .collect::<Vec<_>>()
                .join(" | ");
            let initial = format!("\"{}\"", "a".repeat(22_000));
            let css = format!(
                "@property --x {{ syntax: \"{alts} | <string>\"; inherits: false; \
             initial-value: {initial}; }}"
            );
            let reg = parse_registry(&css, &limits);
            assert!(reg.get("--x").is_some(), "22 KB initial-value was dropped");
        }
        #[test]
        fn rejects_non_universal_property_without_initial_or_important_descriptors() {
            let limits = StyleLimits::default();
            let missing = "@property --x { syntax: \"<length>\"; inherits: false; }";
            assert!(parse_registry(missing, &limits).get("--x").is_none());
            let imp = "@property --x { syntax: \"<length>\" !important; inherits: false; \
                   initial-value: 1px; }";
            assert!(parse_registry(imp, &limits).get("--x").is_none());
            let imp_initial = "@property --x { syntax: \"*\"; inherits: false; \
                           initial-value: 1px !important; }";
            let reg = parse_registry(imp_initial, &limits)
                .get("--x")
                .expect("universal registration kept");
            assert_eq!(reg.initial_value, None);
        }

        #[test]
        fn property_descriptors_skip_invalid_and_important_entries() {
            let limits = StyleLimits::default();
            let src = "@property --x { syntax: \"<length>\" !important; syntax: \"<color>\"; \
                   syntax: bogus; inherits: no; inherits: true; \
                   initial-value: red; initial-value: bogus; }";
            let registry = parse_registry(src, &limits);
            let reg = registry.get("--x").expect("last valid descriptors win");
            assert_eq!(reg.syntax, PropertySyntax::Simple(SyntaxType::Color));
            assert!(reg.inherits);
            assert_eq!(reg.initial_value.as_deref(), Some("rgb(255, 0, 0)"));
            let control = parse_registry(
                "@property --x { syntax: \"<length>\"; inherits: false; initial-value: red }",
                &limits,
            );
            assert!(control.get("--x").is_none());
        }
    }

    #[test]
    fn typed_initial_values_are_computed() {
        let limits = StyleLimits::default();
        let initial = |syntax: &str, value: &str| {
            let css = format!(
                "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {value} }}"
            );
            parse_registry(&css, &limits)
                .get("--x")
                .and_then(|reg| reg.initial_value.clone())
        };
        assert_eq!(initial("<color>", "red").as_deref(), Some("rgb(255, 0, 0)"));
        assert_eq!(
            initial("<color>#", "red, blue").as_deref(),
            Some("rgb(255, 0, 0), rgb(0, 0, 255)")
        );
        assert_eq!(initial("<number>", "calc(1/2)").as_deref(), Some("0.5"));
        assert_eq!(
            initial("<angle>", "calc(45deg * 2)").as_deref(),
            Some("90deg")
        );
        assert_eq!(
            initial("<percentage>", "calc(25% + 25%)").as_deref(),
            Some("50%")
        );
        assert_eq!(initial("<integer>", "calc(2 + 1)").as_deref(), Some("3"));
        assert_eq!(initial("<number>", "calc(1px)"), None);
        assert_eq!(initial("<color>", "1px"), None);
        assert_eq!(initial("<color>", "rgb(calc(1em / 1px) 0 0)"), None);
        for keep in ["currentcolor", "color-mix(in srgb, currentcolor, red)"] {
            assert_eq!(initial("<color>", keep).as_deref(), Some(keep));
        }
        let light = initial("<color>", "light-dark(green, red)");
        assert_eq!(light.as_deref(), Some("rgb(0, 128, 0)"));
        for (syntax, value, expected) in [
            ("<length-percentage>", "10%", Some("10%")),
            ("<length>", "calc(1px + 1px)", Some("2px")),
            ("<length>", "1in", Some("96px")),
            ("<length>", "10%", None),
            ("<length>", "calc(1px + 1em)", None),
        ] {
            let got = initial(syntax, value);
            assert_eq!(got.as_deref(), expected, "{syntax} {value}");
        }
    }

    #[test]
    fn property_syntax_case_custom_ident_and_percentage_tokens() {
        let limits = StyleLimits::default();
        assert!(registered_syntax("<LENGTH>", "10px", &limits).is_none());
        assert!(registered_syntax("<Length>", "10px", &limits).is_none());
        assert!(registered_syntax("<custom-ident>", "-1", &limits).is_none());
        assert!(registered_syntax("<custom-ident>", "café", &limits).is_some());
        assert!(registered_syntax("<percentage>", "50 %", &limits).is_none());
        assert!(registered_syntax("<percentage>", "50%", &limits).is_some());
    }
}
