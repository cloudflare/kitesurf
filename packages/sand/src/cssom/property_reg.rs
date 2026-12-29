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
    let mut syntax = None;
    let mut inherits = None;
    for decl in decls.iter().rev() {
        if decl.important {
            continue;
        }
        let key = decl.name_span.slice(src).trim();
        let value = decl.value_span.slice(src);
        if syntax.is_none() && key.eq_ignore_ascii_case("syntax") {
            syntax = parse_syntax_value(value);
        } else if inherits.is_none() && key.eq_ignore_ascii_case("inherits") {
            inherits = parse_inherits(value);
        }
    }
    let (syntax, inherits) = (syntax?, inherits?);
    let initial_value = decls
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
        .find_map(|decl| parse_initial_value(&syntax, decl.value_span.slice(src).trim(), limits));
    let initial_value = match initial_value {
        None if !matches!(syntax, PropertySyntax::Universal) => return None,
        value => value,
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
        SyntaxType::Resolution => parse_resolution(value, limits).is_some(),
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
mod tests;
