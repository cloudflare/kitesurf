// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Typed descriptors of a `@font-face` rule.

use crate::cascade::apply::parse::{font_weight_keyword, generic_family};
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::{parse_string_text, Component, ComponentKind, Input};
use crate::properties::ext::value::serialize_string;
use crate::properties::parse_css_wide;
use crate::syntax::{normalize_value, parse_declaration_list, unescape_css};
use crate::values::calc::{eval_angle, eval_number};
use crate::values::EvalContext;

/// A parsed `@font-face` rule.
#[derive(Clone, Debug, PartialEq)]
pub struct FontFace {
    pub family: String,
    pub sources: Vec<FontSource>,
    pub weight: Range,
    pub style: FontStyle,
    pub stretch: Range,
    pub font_display: FontDisplay,
    /// `None` when the rule has no `unicode-range` descriptor.
    pub unicode_range: Option<Vec<UnicodeRange>>,
}

/// An inclusive numeric range: weights in 1..=1000, stretch in percentages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub min: f32,
    pub max: f32,
}

impl Range {
    pub const fn new(min: f32, max: f32) -> Self {
        Self { min, max }
    }

    /// A range written backwards means the same range.
    fn ordered(a: f32, b: f32) -> Self {
        Self::new(a.min(b), a.max(b))
    }
}

/// The `font-style` descriptor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontStyle {
    Normal,
    Italic,
    /// Oblique angle range in degrees, minimum then maximum.
    Oblique(f32, f32),
}

/// The `font-display` descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontDisplay {
    Auto,
    Block,
    Swap,
    Fallback,
    Optional,
}

impl FontDisplay {
    fn css(self) -> &'static str {
        match self {
            FontDisplay::Auto => "auto",
            FontDisplay::Block => "block",
            FontDisplay::Swap => "swap",
            FontDisplay::Fallback => "fallback",
            FontDisplay::Optional => "optional",
        }
    }
}

/// One inclusive range of the `unicode-range` descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnicodeRange {
    pub start: u32,
    pub end: u32,
}

impl UnicodeRange {
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }
}

/// One entry of the `src` descriptor.
#[derive(Clone, Debug, PartialEq)]
pub enum FontSource {
    Url {
        /// The text inside `url()`, decoded but not resolved.
        url: String,
        /// The `format()` argument as written, without quotes or escapes.
        format: Option<String>,
    },
    Local(String),
}

const FORMAT_KEYWORDS: [&str; 7] = [
    "collection",
    "embedded-opentype",
    "opentype",
    "svg",
    "truetype",
    "woff",
    "woff2",
];

const TECH_KEYWORDS: [&str; 11] = [
    "features-opentype",
    "features-aat",
    "features-graphite",
    "color-colrv0",
    "color-colrv1",
    "color-svg",
    "color-sbix",
    "color-cbdt",
    "variations",
    "palettes",
    "incremental",
];

impl FontFace {
    /// Parse the declaration block of one `@font-face` rule.
    pub fn parse(block: &str) -> Option<FontFace> {
        let limits = StyleLimits::default();
        let mut family = None;
        let mut sources = None;
        let mut weight = Range::new(400.0, 400.0);
        let mut style = FontStyle::Normal;
        let mut stretch = Range::new(100.0, 100.0);
        let mut font_display = FontDisplay::Auto;
        let mut unicode_range = None;
        for decl in parse_declaration_list(block, &limits) {
            if decl.important {
                continue;
            }
            let name = unescape_css(decl.name_span.slice(block)).to_ascii_lowercase();
            let value = decl.value_span.slice(block);
            match name.as_str() {
                "font-family" => family = parse_family(value).or(family),
                "src" => sources = parse_src(value).or(sources),
                "font-weight" => weight = parse_weight(value).unwrap_or(weight),
                "font-style" => style = parse_style(value).unwrap_or(style),
                "font-stretch" | "font-width" => stretch = parse_stretch(value).unwrap_or(stretch),
                "font-display" => {
                    font_display = parse_font_display(value).unwrap_or(font_display);
                }
                "unicode-range" => unicode_range = parse_unicode_ranges(value).or(unicode_range),
                _ => {}
            }
        }
        Some(FontFace {
            family: family?,
            sources: sources?,
            weight,
            style,
            stretch,
            font_display,
            unicode_range,
        })
    }
}

fn parse_family(value: &str) -> Option<String> {
    let limits = StyleLimits::default();
    let mut input = Input::new(value, &limits)?;
    parse_family_input(&mut input)
}

fn parse_family_input(input: &mut Input<'_>) -> Option<String> {
    let first = input.next_component()?;
    if first.kind() == ComponentKind::String {
        if !input.is_empty() {
            return None;
        }
        return Some(String::from(parse_string_text(first.text())?));
    }
    if first.kind() != ComponentKind::Ident {
        return None;
    }
    let mut name = unescape_css(first.text()).into_owned();
    if input.is_empty() && is_reserved_family(&name) {
        return None;
    }
    while let Some(component) = input.next_component() {
        if component.kind() != ComponentKind::Ident {
            return None;
        }
        name.push(' ');
        name.push_str(&unescape_css(component.text()));
    }
    Some(name)
}

/// A lone keyword that is not a family name: a generic family or a CSS-wide keyword.
fn is_reserved_family(name: &str) -> bool {
    generic_family(name).is_some()
        || parse_css_wide(name).is_some()
        || name.eq_ignore_ascii_case("default")
}

/// The `src` descriptor, dropping invalid sources and failing when none remain.
fn parse_src(value: &str) -> Option<Vec<FontSource>> {
    let limits = StyleLimits::default();
    let mut input = Input::new(value, &limits)?;
    let mut sources = Vec::new();
    loop {
        if let Some(source) = parse_source(&mut input, &limits) {
            sources.push(source);
        }
        while let Some(component) = input.peek() {
            if component.kind() == ComponentKind::Delim(',') {
                break;
            }
            input.next_component();
        }
        let at_comma = input
            .peek()
            .is_some_and(|component| component.kind() == ComponentKind::Delim(','));
        if !at_comma {
            break;
        }
        input.next_component();
    }
    (!sources.is_empty()).then_some(sources)
}

fn parse_source(input: &mut Input<'_>, limits: &StyleLimits) -> Option<FontSource> {
    let component = input.next_component()?;
    match component.kind() {
        ComponentKind::Url => {
            let url = url_text(component.text())?;
            let mut format = None;
            parse_hints(input, limits, &mut format)?;
            Some(FontSource::Url { url, format })
        }
        ComponentKind::Function if function_is(component, "local") => {
            let mut inner = input.enter(component)?;
            let family = parse_family_input(&mut inner)?;
            Some(FontSource::Local(family))
        }
        ComponentKind::Function if function_is(component, "url") => {
            let mut inner = input.enter(component)?;
            let string = inner.next_component()?;
            if string.kind() != ComponentKind::String || !inner.is_empty() {
                return None;
            }
            let url = String::from(parse_string_text(string.text())?);
            let mut format = None;
            parse_hints(input, limits, &mut format)?;
            Some(FontSource::Url { url, format })
        }
        _ => None,
    }
}

fn function_is(component: Component<'_>, name: &str) -> bool {
    unescape_css(component.name()).eq_ignore_ascii_case(name)
}

/// Parse the optional `format()` then `tech()` after a URL source.
fn parse_hints(
    input: &mut Input<'_>,
    limits: &StyleLimits,
    format: &mut Option<String>,
) -> Option<()> {
    let mut has_tech = false;
    while let Some(next) = input.peek() {
        if next.kind() == ComponentKind::Delim(',') {
            break;
        }
        let component = input.next_component()?;
        if component.kind() != ComponentKind::Function {
            return None;
        }
        let name = unescape_css(component.name());
        if name.eq_ignore_ascii_case("format") && format.is_none() && !has_tech {
            *format = Some(parse_format_arg(component.inner(), limits)?);
        } else if name.eq_ignore_ascii_case("tech") && !has_tech {
            parse_tech_arg(component.inner(), limits)?;
            has_tech = true;
        } else {
            return None;
        }
    }
    Some(())
}

fn parse_format_arg(inner: &str, limits: &StyleLimits) -> Option<String> {
    let mut input = Input::new(inner, limits)?;
    let component = input.next_component()?;
    if !input.is_empty() {
        return None;
    }
    match component.kind() {
        ComponentKind::Ident => {
            let format = unescape_css(component.text()).to_ascii_lowercase();
            FORMAT_KEYWORDS.contains(&format.as_str()).then_some(format)
        }
        ComponentKind::String => Some(String::from(parse_string_text(component.text())?)),
        _ => None,
    }
}

fn parse_tech_arg(inner: &str, limits: &StyleLimits) -> Option<()> {
    let mut input = Input::new(inner, limits)?;
    loop {
        let component = input.next_component()?;
        if component.kind() != ComponentKind::Ident {
            return None;
        }
        let keyword = unescape_css(component.text()).to_ascii_lowercase();
        if !TECH_KEYWORDS.contains(&keyword.as_str()) {
            return None;
        }
        match input.peek() {
            None => return Some(()),
            Some(next) if next.kind() == ComponentKind::Delim(',') => {
                input.next_component();
            }
            Some(_) => return None,
        }
    }
}

fn url_text(raw: &str) -> Option<String> {
    let inner = raw.get(raw.find('(')? + 1..raw.len().checked_sub(1)?)?;
    Some(unescape_css(inner.trim_ascii()).into_owned())
}

fn parse_pair<'a, T>(
    input: &mut Input<'a>,
    parse: impl Fn(Component<'a>) -> Option<T>,
) -> Option<(Option<T>, Option<T>)> {
    let first = match input.peek() {
        Some(_) => Some(parse(input.next_component()?)?),
        None => None,
    };
    let second = match input.peek() {
        Some(_) => Some(parse(input.next_component()?)?),
        None => None,
    };
    input.is_empty().then_some((first, second))
}

fn parse_weight(value: &str) -> Option<Range> {
    let limits = StyleLimits::default();
    let mut input = Input::new(value, &limits)?;
    if input
        .peek()
        .is_some_and(|c| c.kind() == ComponentKind::Ident)
    {
        let component = input.next_component()?;
        if !input.is_empty() {
            return None;
        }
        let weight = font_weight_keyword(&unescape_css(component.text()))?;
        return Some(Range::new(weight, weight));
    }
    let (low, high) = parse_pair(&mut input, number)?;
    let low = low?;
    let high = high.unwrap_or(low);
    let in_range = |weight: f32| (1.0..=1000.0).contains(&weight);
    (in_range(low) && in_range(high)).then_some(Range::ordered(low, high))
}

fn number(component: Component<'_>) -> Option<f32> {
    let limits = StyleLimits::default();
    let value = eval_number(component.text(), &EvalContext::default(), &limits)?;
    Some(value as f32)
}

fn parse_style(value: &str) -> Option<FontStyle> {
    let limits = StyleLimits::default();
    let mut input = Input::new(value, &limits)?;
    let first = input.next_component()?;
    if first.kind() != ComponentKind::Ident {
        return None;
    }
    let keyword = unescape_css(first.text()).to_ascii_lowercase();
    match keyword.as_str() {
        "normal" => input.is_empty().then_some(FontStyle::Normal),
        "italic" => input.is_empty().then_some(FontStyle::Italic),
        "oblique" => parse_oblique(&mut input),
        _ => None,
    }
}

fn parse_oblique(input: &mut Input<'_>) -> Option<FontStyle> {
    let (min_deg, max_deg) = parse_pair(input, angle_degrees)?;
    let min_deg = min_deg.unwrap_or(14.0);
    let max_deg = max_deg.unwrap_or(min_deg);
    let in_range = (-90.0..=90.0).contains(&min_deg) && (-90.0..=90.0).contains(&max_deg);
    let range = Range::ordered(min_deg, max_deg);
    in_range.then_some(FontStyle::Oblique(range.min, range.max))
}

fn angle_degrees(component: Component<'_>) -> Option<f32> {
    if !matches!(
        component.kind(),
        ComponentKind::Dimension | ComponentKind::Function
    ) {
        return None;
    }
    let limits = StyleLimits::default();
    let degrees = eval_angle(component.text(), &EvalContext::default(), &limits)?;
    Some(degrees as f32)
}

fn parse_stretch(value: &str) -> Option<Range> {
    let limits = StyleLimits::default();
    let mut input = Input::new(value, &limits)?;
    let (min, max) = parse_pair(&mut input, stretch_value)?;
    let min = min?;
    let max = max.unwrap_or(min);
    Some(Range::ordered(min, max))
}

fn stretch_value(component: Component<'_>) -> Option<f32> {
    match component.kind() {
        ComponentKind::Percentage => {
            let value = component.number();
            (value.is_finite() && value >= 0.0).then_some(value)
        }
        ComponentKind::Ident => {
            let keyword = unescape_css(component.text()).to_ascii_lowercase();
            match keyword.as_str() {
                "ultra-condensed" => Some(50.0),
                "extra-condensed" => Some(62.5),
                "condensed" => Some(75.0),
                "semi-condensed" => Some(87.5),
                "normal" => Some(100.0),
                "semi-expanded" => Some(112.5),
                "expanded" => Some(125.0),
                "extra-expanded" => Some(150.0),
                "ultra-expanded" => Some(200.0),
                _ => None,
            }
        }
        _ => None,
    }
}

fn parse_unicode_ranges(value: &str) -> Option<Vec<UnicodeRange>> {
    let normalized = normalize_value(value);
    let ranges: Vec<UnicodeRange> = normalized
        .split(',')
        .map(|part| parse_unicode_range(part.trim_ascii()))
        .collect::<Option<_>>()?;
    (!ranges.is_empty()).then_some(ranges)
}

fn parse_unicode_range(text: &str) -> Option<UnicodeRange> {
    let mut chars = text.chars();
    if !matches!(chars.next(), Some('U' | 'u')) {
        return None;
    }
    let rest = chars.as_str().strip_prefix('+')?;
    let (low, high) = match rest.split_once('-') {
        Some((low, high)) if !low.is_empty() && !high.is_empty() => {
            (parse_hex(low)?, parse_hex(high)?)
        }
        Some(_) => return None,
        None => wildcard_range(rest)?,
    };
    let low = low.min(0x10FFFF);
    let high = high.min(0x10FFFF);
    (low <= high).then_some(UnicodeRange::new(low, high))
}

fn wildcard_range(text: &str) -> Option<(u32, u32)> {
    let wild = text.bytes().rev().take_while(|&byte| byte == b'?').count();
    let digits = text.len() - wild;
    if digits + wild == 0 || digits + wild > 6 {
        return None;
    }
    let base = parse_hex(text.get(..digits)?)?;
    let shift = (wild * 4) as u32;
    let start = base << shift;
    Some((start, start | ((1u32 << shift) - 1)))
}

fn parse_hex(text: &str) -> Option<u32> {
    if text.len() > 6 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    if text.is_empty() {
        return Some(0);
    }
    u32::from_str_radix(text, 16).ok()
}

fn string_css(text: &str) -> String {
    let mut out = String::new();
    serialize_string(text, &mut out);
    out
}

fn number_css(value: f32) -> String {
    format!("{value}")
}

fn range_css(range: Range) -> String {
    if range.min == range.max {
        number_css(range.min)
    } else {
        format!("{} {}", number_css(range.min), number_css(range.max))
    }
}

fn style_css(style: FontStyle) -> String {
    match style {
        FontStyle::Normal => "normal".to_owned(),
        FontStyle::Italic => "italic".to_owned(),
        FontStyle::Oblique(min, max) if min == max => format!("oblique {}deg", number_css(min)),
        FontStyle::Oblique(min, max) => {
            format!("oblique {}deg {}deg", number_css(min), number_css(max))
        }
    }
}

fn stretch_css(range: Range) -> String {
    if range.min == range.max {
        format!("{}%", number_css(range.min))
    } else {
        format!("{}% {}%", number_css(range.min), number_css(range.max))
    }
}

fn unicode_css(ranges: &[UnicodeRange]) -> String {
    let parts: Vec<String> = ranges
        .iter()
        .map(|range| {
            if range.start == range.end {
                format!("U+{:X}", range.start)
            } else {
                format!("U+{:X}-{:X}", range.start, range.end)
            }
        })
        .collect();
    parts.join(", ")
}

fn source_css(source: &FontSource) -> String {
    match source {
        FontSource::Local(name) => format!("local({})", string_css(name)),
        FontSource::Url { url, format } => {
            let mut out = format!("url({})", string_css(url));
            if let Some(format) = format {
                out.push_str(&format!(" format({})", string_css(format)));
            }
            out
        }
    }
}

fn keyword(value: &str) -> Option<String> {
    let limits = StyleLimits::default();
    let mut input = Input::new(value, &limits)?;
    let component = input.next_component()?;
    if component.kind() != ComponentKind::Ident || !input.is_empty() {
        return None;
    }
    Some(unescape_css(component.text()).to_ascii_lowercase())
}

fn parse_font_display(value: &str) -> Option<FontDisplay> {
    match keyword(value)?.as_str() {
        "auto" => Some(FontDisplay::Auto),
        "block" => Some(FontDisplay::Block),
        "swap" => Some(FontDisplay::Swap),
        "fallback" => Some(FontDisplay::Fallback),
        "optional" => Some(FontDisplay::Optional),
        _ => None,
    }
}

/// The canonical descriptor name, or `None` for an unknown one.
pub fn descriptor_name(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    match name.as_str() {
        "font-family" => Some("font-family"),
        "src" => Some("src"),
        "font-weight" => Some("font-weight"),
        "font-style" => Some("font-style"),
        "font-stretch" | "font-width" => Some("font-stretch"),
        "unicode-range" => Some("unicode-range"),
        "font-display" => Some("font-display"),
        _ => None,
    }
}

/// Parse and canonicalize one descriptor value.
pub fn descriptor_css(name: &str, value: &str) -> Option<String> {
    match descriptor_name(name)? {
        "font-family" => parse_family(value).map(|family| string_css(&family)),
        "src" => {
            let sources = parse_src(value)?;
            let parts: Vec<String> = sources.iter().map(source_css).collect();
            Some(parts.join(", "))
        }
        "font-weight" => parse_weight(value).map(range_css),
        "font-style" => parse_style(value).map(style_css),
        "font-stretch" => parse_stretch(value).map(stretch_css),
        "unicode-range" => parse_unicode_ranges(value).map(|ranges| unicode_css(&ranges)),
        "font-display" => parse_font_display(value).map(|display| display.css().to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(block: &str) -> FontFace {
        FontFace::parse(block).expect("font face")
    }

    fn url(url: &str, format: Option<&str>) -> FontSource {
        FontSource::Url {
            url: url.to_string(),
            format: format.map(str::to_string),
        }
    }

    #[test]
    fn parses_valid_descriptors() {
        let parsed = face(
            "font-family: \"My Font\"; \
             src: url(font.woff2) format(woff2) tech(color-COLRv1, variations), local(Fallback); \
             font-weight: 300 700; font-style: oblique 10deg 20deg; \
             font-stretch: 75% 125%; unicode-range: U+26, U+4??, U+0-7F;",
        );
        assert_eq!(parsed.family, "My Font");
        assert_eq!(parsed.weight, Range::new(300.0, 700.0));
        assert_eq!(parsed.style, FontStyle::Oblique(10.0, 20.0));
        assert_eq!(parsed.stretch, Range::new(75.0, 125.0));
        assert_eq!(
            parsed.unicode_range,
            Some(vec![
                UnicodeRange::new(0x26, 0x26),
                UnicodeRange::new(0x400, 0x4FF),
                UnicodeRange::new(0, 0x7F),
            ])
        );
        assert_eq!(
            parsed.sources,
            vec![
                url("font.woff2", Some("woff2")),
                FontSource::Local("Fallback".to_string()),
            ]
        );
    }

    #[test]
    fn drops_only_the_invalid_descriptor() {
        let parsed = face(
            "font-family: A; src: url(a.woff2); font-weight: bogus; \
             font-style: italic; font-stretch: -5%;",
        );
        assert_eq!(parsed.family, "A");
        assert_eq!(parsed.weight, Range::new(400.0, 400.0));
        assert_eq!(parsed.style, FontStyle::Italic);
        assert_eq!(parsed.stretch, Range::new(100.0, 100.0));
    }

    #[test]
    fn later_duplicates_win() {
        let parsed = face(
            "font-family: First; font-family: Second; \
             src: url(a.woff2); src: url(b.woff2); font-weight: 100; font-weight: 700;",
        );
        assert_eq!(parsed.family, "Second");
        assert_eq!(parsed.sources, vec![url("b.woff2", None)]);
        assert_eq!(parsed.weight, Range::new(700.0, 700.0));
    }

    #[test]
    fn parses_escaped_and_quoted_names() {
        let quoted = face("font-family: \"My\\20 Font\"; src: url(a.woff2);");
        assert_eq!(quoted.family, "My Font");
        let escaped = face("font-family: My\\ Font; src: local(\"My Font\"), local(My\\ Font);");
        assert_eq!(escaped.family, "My Font");
        assert_eq!(
            escaped.sources,
            vec![
                FontSource::Local("My Font".to_string()),
                FontSource::Local("My Font".to_string()),
            ]
        );
    }

    #[test]
    fn keeps_several_sources_with_an_unknown_format() {
        let parsed = face(
            "font-family: A; src: local(One), url(a.woff2) format(\"woff2\"), \
             url(b.bin) format(\"bogus\"), url(c.woff) format(woff);",
        );
        assert_eq!(
            parsed.sources,
            vec![
                FontSource::Local("One".to_string()),
                url("a.woff2", Some("woff2")),
                url("b.bin", Some("bogus")),
                url("c.woff", Some("woff")),
            ]
        );
    }

    #[test]
    fn parses_unicode_range_wildcards_and_drops_reversed_ranges() {
        let wild = face("font-family: A; src: url(a); unicode-range: U+26, U+4??, u+??????;");
        assert_eq!(
            wild.unicode_range,
            Some(vec![
                UnicodeRange::new(0x26, 0x26),
                UnicodeRange::new(0x400, 0x4FF),
                UnicodeRange::new(0, 0x10FFFF),
            ])
        );
        let reversed =
            face("font-family: A; src: url(a); unicode-range: U+7F-0; font-weight: 600;");
        assert_eq!(reversed.unicode_range, None);
        assert_eq!(reversed.weight, Range::new(600.0, 600.0));
    }

    #[test]
    fn parses_oblique_angle_forms() {
        let one = face("font-family: A; src: url(a); font-style: oblique 10deg;");
        assert_eq!(one.style, FontStyle::Oblique(10.0, 10.0));
        let bare = face("font-family: A; src: url(a); font-style: oblique;");
        assert_eq!(bare.style, FontStyle::Oblique(14.0, 14.0));
    }

    #[test]
    fn accepts_and_rejects_what_chrome_159_does() {
        let with = |descriptor: &str| face(&format!("font-family: A; src: url(a); {descriptor}"));
        assert_eq!(
            with("font-weight: 700 400").weight,
            Range::new(400.0, 700.0)
        );
        assert_eq!(with("font-weight: calc(300 + 100)").weight.max, 400.0);
        assert_eq!(with("font-stretch: 0%").stretch, Range::new(0.0, 0.0));
        assert_eq!(
            with("font-stretch: 50% 20%").stretch,
            Range::new(20.0, 50.0)
        );
        let reversed = with("font-style: oblique 20deg 10deg");
        assert_eq!(reversed.style, FontStyle::Oblique(10.0, 20.0));
        assert_eq!(with("font-family: serif").family, "A");
        assert_eq!(with("font-family: initial").family, "A");
        assert_eq!(with("font-family: \"serif\"").family, "serif");
        assert_eq!(with("font-family: \"\"").family, "");
        assert_eq!(
            with("src: url(b) format(bogus)").sources,
            vec![url("a", None)]
        );
        assert_eq!(with("src: bad, url(b)").sources, vec![url("b", None)]);
    }

    #[test]
    fn requires_family_and_src() {
        assert_eq!(FontFace::parse("src: url(a.woff2);"), None);
        assert_eq!(FontFace::parse("font-family: A;"), None);
        assert_eq!(FontFace::parse("font-family: A; src: bogus;"), None);
    }
}
