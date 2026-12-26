// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared CSS color and length token parsing for the core engine.

use style::context::QuirksMode;
use style::parser::ParserContext;
use style::stylesheets::{Origin, UrlExtraData};
use style::values::computed::color::Color as ComputedColor;
use style::values::specified::color::Color as SpecifiedColor;
use style_traits::ParsingMode;

/// Parse a standalone `<color>` through Stylo. `currentcolor` stays symbolic.
pub(crate) fn parse_computed_color(css: &str) -> Option<ComputedColor> {
    crate::style::cssom::init_style_prefs();
    let url = url::Url::parse("about:kitesurf-color").ok()?;
    let url_data = UrlExtraData::from(url);
    let context = ParserContext::new(
        Origin::Author,
        &url_data,
        None,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let mut input = cssparser::Parser::new(css);
    let color = SpecifiedColor::parse_and_compute(&context, &mut input, None).ok()?;
    input.expect_exhausted().ok()?;
    Some(color)
}

const LENGTH_UNITS: [&str; 15] = [
    "", "px", "in", "cm", "mm", "pt", "pc", "em", "ex", "rem", "%", "vw", "vh", "vmin", "vmax",
];

/// Split a `<length>` token into a finite number and a known lower-case unit.
pub(crate) fn parse_length_token(raw: &str) -> Option<(f32, &str)> {
    let raw = raw.trim();
    let bytes = raw.as_bytes();
    let mut index = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        index += 1;
    }
    let digits_start = index;
    while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'.') {
        index += 1;
    }
    if index == digits_start {
        return None;
    }
    if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
        let mut exponent = index + 1;
        if exponent < bytes.len() && matches!(bytes[exponent], b'+' | b'-') {
            exponent += 1;
        }
        if exponent < bytes.len() && bytes[exponent].is_ascii_digit() {
            index = exponent;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                index += 1;
            }
        }
    }
    let number: f32 = raw[..index].parse().ok()?;
    let unit = raw[index..].trim();
    (number.is_finite() && LENGTH_UNITS.contains(&unit)).then_some((number, unit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use style::color::ColorSpace;
    use style::values::generics::color::GenericColor;

    fn srgb(css: &str) -> Option<[f32; 4]> {
        let color = parse_computed_color(css)?;
        let absolute = color.resolve_to_absolute(&style::color::AbsoluteColor::BLACK);
        Some(*absolute.to_color_space(ColorSpace::Srgb).raw_components())
    }

    #[test]
    fn parses_modern_and_legacy_colors() {
        assert_eq!(srgb("red"), Some([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(srgb("rgb(0 0 255)"), Some([0.0, 0.0, 1.0, 1.0]));
        assert_eq!(
            srgb("color-mix(in srgb, red, blue)"),
            Some([0.5, 0.0, 0.5, 1.0])
        );
        assert!(srgb("oklch(0.6 0.2 250)").is_some());
        assert!(srgb("rgb(from red g r b)").is_some());
        assert!(matches!(
            parse_computed_color("currentcolor"),
            Some(GenericColor::CurrentColor)
        ));
    }

    #[test]
    fn parses_none_channels_and_rejects_invalid_colors() {
        assert!(srgb("rgb(none none none)").is_some());
        assert!(srgb("hsl(120 80% none)").is_some());
        assert_eq!(srgb("rgb(100%, 0, 0)"), None);
        assert_eq!(srgb("not-a-color"), None);
        assert_eq!(srgb("red bogus"), None);
        assert_eq!(srgb(""), None);
    }

    #[test]
    fn parses_length_units_and_rejects_invalid_tokens() {
        assert_eq!(parse_length_token("12px"), Some((12.0, "px")));
        assert_eq!(parse_length_token(" 1.5e1pt "), Some((15.0, "pt")));
        assert_eq!(parse_length_token("50%"), Some((50.0, "%")));
        assert_eq!(parse_length_token("px"), None);
        assert_eq!(parse_length_token("1furlong"), None);
        assert_eq!(parse_length_token("1e999px"), None);
    }
}
