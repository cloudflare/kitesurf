// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared CSS length token parsing for the core engine.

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
