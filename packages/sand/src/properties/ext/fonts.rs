// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font settings, font-variant, font-width and math-style longhands.

use super::syntax::{ComponentKind, ExtCtx, Input, Syntax};
use super::value::{ExtValue, Sep};
use super::{parse_part, ExtRow};
use crate::computed::StylePool;
use crate::properties::PropertyId;
use crate::syntax::tokenizer::unescape_css;

/// Entry cap for settings lists; Stylo has none, this bounds hostile input.
const MAX_SETTINGS: usize = 1024;

const CUSTOM_IDENT: Syntax = Syntax::Ident { not: &[] };
const ANY_NUMBER: Syntax = Syntax::Number {
    min: f32::NEG_INFINITY,
    max: f32::INFINITY,
};
const NON_NEGATIVE_NUMBER: Syntax = Syntax::Number {
    min: 0.0,
    max: f32::MAX,
};
const TAG: Syntax = Syntax::Map(&Syntax::Str, font_tag);
const FEATURE_VALUE: Syntax = Syntax::OneOf(&[
    Syntax::Integer {
        min: 0,
        max: i32::MAX,
    },
    Syntax::Map(&Syntax::Keywords(&["on", "off"]), feature_switch),
]);

static FEATURE_ENTRY: Syntax = Syntax::Seq(Sep::Space, &[TAG, Syntax::Opt(&FEATURE_VALUE)]);
static FEATURE_SETTINGS: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["normal"]),
    Syntax::Map(
        &Syntax::Repeat {
            item: &FEATURE_ENTRY,
            sep: Sep::Comma,
            min: 1,
            max: MAX_SETTINGS,
        },
        feature_settings,
    ),
]);

static VARIATION_ENTRY: Syntax = Syntax::Seq(Sep::Space, &[TAG, ANY_NUMBER]);
static VARIATION_SETTINGS: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["normal"]),
    Syntax::Map(
        &Syntax::Repeat {
            item: &VARIATION_ENTRY,
            sep: Sep::Comma,
            min: 1,
            max: MAX_SETTINGS,
        },
        variation_settings,
    ),
]);

static LANGUAGE_OVERRIDE: Syntax = Syntax::OneOf(&[
    Syntax::Keywords(&["normal"]),
    Syntax::Map(&Syntax::Str, language_tag),
]);

static FONT_PALETTE: Syntax = Syntax::Custom(font_palette);
static FONT_SIZE_ADJUST: Syntax = Syntax::Custom(font_size_adjust);

static FONT_WIDTH: Syntax = Syntax::Map(
    &Syntax::OneOf(&[
        Syntax::Keywords(&[
            "ultra-condensed",
            "extra-condensed",
            "condensed",
            "semi-condensed",
            "normal",
            "semi-expanded",
            "expanded",
            "extra-expanded",
            "ultra-expanded",
        ]),
        Syntax::Percent { min: 0.0 },
    ]),
    font_width,
);

static VARIANT_ALTERNATES: Syntax = Syntax::Custom(variant_alternates);
static ALTERNATE_IDENTS: Syntax = Syntax::Repeat {
    item: &CUSTOM_IDENT,
    sep: Sep::Comma,
    min: 1,
    max: MAX_SETTINGS,
};

static EAST_ASIAN: Syntax = Syntax::Custom(east_asian);
static LIGATURES: Syntax = Syntax::Custom(ligatures);
static NUMERIC: Syntax = Syntax::Custom(numeric);

static EAST_ASIAN_FLAGS: &[(&str, u16)] = &[
    ("jis78", 1),
    ("jis83", 2),
    ("jis90", 4),
    ("jis04", 8),
    ("simplified", 16),
    ("traditional", 32),
    ("full-width", 64),
    ("proportional-width", 128),
    ("ruby", 256),
];
static LIGATURE_FLAGS: &[(&str, u16)] = &[
    ("common-ligatures", 2),
    ("no-common-ligatures", 4),
    ("discretionary-ligatures", 8),
    ("no-discretionary-ligatures", 16),
    ("historical-ligatures", 32),
    ("no-historical-ligatures", 64),
    ("contextual", 128),
    ("no-contextual", 256),
];
static NUMERIC_FLAGS: &[(&str, u16)] = &[
    ("lining-nums", 1),
    ("oldstyle-nums", 2),
    ("proportional-nums", 4),
    ("tabular-nums", 8),
    ("diagonal-fractions", 16),
    ("stacked-fractions", 32),
    ("ordinal", 128),
    ("slashed-zero", 64),
];

/// Output order of font-variant-alternates parts, matching Stylo's enum order.
const ALTERNATE_NAMES: [&str; 7] = [
    "stylistic",
    "historical-forms",
    "styleset",
    "character-variant",
    "swash",
    "ornaments",
    "annotation",
];

pub static ROWS: &[ExtRow] = &[
    ExtRow {
        id: PropertyId::FontFeatureSettings,
        initial: "normal",
        syntax: &FEATURE_SETTINGS,
    },
    ExtRow {
        id: PropertyId::FontKerning,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "none", "normal"]),
    },
    ExtRow {
        id: PropertyId::FontLanguageOverride,
        initial: "normal",
        syntax: &LANGUAGE_OVERRIDE,
    },
    ExtRow {
        id: PropertyId::FontOpticalSizing,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "none"]),
    },
    ExtRow {
        id: PropertyId::FontPalette,
        initial: "normal",
        syntax: &FONT_PALETTE,
    },
    ExtRow {
        id: PropertyId::FontSizeAdjust,
        initial: "none",
        syntax: &FONT_SIZE_ADJUST,
    },
    ExtRow {
        id: PropertyId::FontSynthesisPosition,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "none"]),
    },
    ExtRow {
        id: PropertyId::FontSynthesisSmallCaps,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "none"]),
    },
    ExtRow {
        id: PropertyId::FontSynthesisStyle,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "none", "oblique-only"]),
    },
    ExtRow {
        id: PropertyId::FontSynthesisWeight,
        initial: "auto",
        syntax: &Syntax::Keywords(&["auto", "none"]),
    },
    ExtRow {
        id: PropertyId::FontVariantAlternates,
        initial: "normal",
        syntax: &VARIANT_ALTERNATES,
    },
    ExtRow {
        id: PropertyId::FontVariantCaps,
        initial: "normal",
        syntax: &Syntax::Keywords(&[
            "normal",
            "small-caps",
            "all-small-caps",
            "petite-caps",
            "all-petite-caps",
            "unicase",
            "titling-caps",
        ]),
    },
    ExtRow {
        id: PropertyId::FontVariantEastAsian,
        initial: "normal",
        syntax: &EAST_ASIAN,
    },
    ExtRow {
        id: PropertyId::FontVariantEmoji,
        initial: "normal",
        syntax: &Syntax::Keywords(&["normal", "text", "emoji", "unicode"]),
    },
    ExtRow {
        id: PropertyId::FontVariantLigatures,
        initial: "normal",
        syntax: &LIGATURES,
    },
    ExtRow {
        id: PropertyId::FontVariantNumeric,
        initial: "normal",
        syntax: &NUMERIC,
    },
    ExtRow {
        id: PropertyId::FontVariantPosition,
        initial: "normal",
        syntax: &Syntax::Keywords(&["normal", "sub", "super"]),
    },
    ExtRow {
        id: PropertyId::FontVariationSettings,
        initial: "normal",
        syntax: &VARIATION_SETTINGS,
    },
    ExtRow {
        id: PropertyId::FontWidth,
        initial: "100%",
        syntax: &FONT_WIDTH,
    },
    ExtRow {
        id: PropertyId::MathStyle,
        initial: "normal",
        syntax: &Syntax::Keywords(&["normal", "compact"]),
    },
];

/// Keep a 4-character printable-ASCII font tag (FontTag::parse).
fn font_tag(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::Str(tag) = value else {
        return None;
    };
    if tag.len() != 4 || !tag.bytes().all(|byte| (0x20..=0x7E).contains(&byte)) {
        return None;
    }
    Some(ExtValue::Str(tag))
}

/// Map the "on" and "off" feature shorthands to their integer values.
fn feature_switch(value: ExtValue) -> Option<ExtValue> {
    match value {
        ExtValue::Keyword("on") => Some(ExtValue::Integer(1)),
        ExtValue::Keyword("off") => Some(ExtValue::Integer(0)),
        _ => None,
    }
}

/// Sort settings by tag and keep the last value of each repeated tag.
fn dedup_settings(mut entries: Vec<(Box<str>, ExtValue)>) -> Vec<(Box<str>, ExtValue)> {
    entries.sort_by_cached_key(|entry| entry.0.clone());
    let mut out: Vec<(Box<str>, ExtValue)> = Vec::with_capacity(entries.len());
    for entry in entries {
        match out.last_mut() {
            Some(last) if last.0 == entry.0 => *last = entry,
            _ => out.push(entry),
        }
    }
    out
}

/// Computed font-feature-settings: sorted, deduplicated, value 1 left out.
fn feature_settings(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let mut entries: Vec<(Box<str>, ExtValue)> = Vec::with_capacity(items.len());
    for item in items.into_vec() {
        let ExtValue::List { items: parts, .. } = item else {
            return None;
        };
        let parts = parts.into_vec();
        let (tag, value) = match parts.as_slice() {
            [ExtValue::Str(tag), value] => (tag.clone(), value.clone()),
            [ExtValue::Str(tag)] => (tag.clone(), ExtValue::Integer(1)),
            _ => return None,
        };
        entries.push((tag, value));
    }
    let mut out = Vec::with_capacity(entries.len());
    for (tag, value) in dedup_settings(entries) {
        if value == ExtValue::Integer(1) {
            out.push(ExtValue::Str(tag));
        } else {
            out.push(ExtValue::List {
                sep: Sep::Space,
                items: vec![ExtValue::Str(tag), value].into_boxed_slice(),
            });
        }
    }
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: out.into_boxed_slice(),
    })
}

/// Computed font-variation-settings: sorted and deduplicated, value always kept.
fn variation_settings(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let mut entries: Vec<(Box<str>, ExtValue)> = Vec::with_capacity(items.len());
    for item in items.into_vec() {
        let ExtValue::List { items: parts, .. } = item else {
            return None;
        };
        let parts = parts.into_vec();
        let (tag, value) = match parts.as_slice() {
            [ExtValue::Str(tag), value] => (tag.clone(), value.clone()),
            _ => return None,
        };
        entries.push((tag, value));
    }
    let mut out = Vec::with_capacity(entries.len());
    for (tag, value) in dedup_settings(entries) {
        out.push(ExtValue::List {
            sep: Sep::Space,
            items: vec![ExtValue::Str(tag), value].into_boxed_slice(),
        });
    }
    Some(ExtValue::List {
        sep: Sep::Comma,
        items: out.into_boxed_slice(),
    })
}

/// Keep a 1-to-4-byte ASCII language tag, trailing whitespace trimmed (FontLanguageOverride).
fn language_tag(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::Str(raw) = value else {
        return None;
    };
    if raw.is_empty() || raw.len() > 4 || !raw.is_ascii() {
        return None;
    }
    Some(ExtValue::Str(raw.trim_end().into()))
}

/// Parse normal, light, dark or a dashed ident (FontPalette::parse).
fn font_palette(
    input: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let component = input.next_component()?;
    if component.kind() != ComponentKind::Ident {
        return None;
    }
    let ident = unescape_css(component.text());
    for keyword in ["normal", "light", "dark"] {
        if ident.eq_ignore_ascii_case(keyword) {
            return Some(ExtValue::Keyword(keyword));
        }
    }
    if ident.starts_with("--") {
        return Some(ExtValue::Ident(ident.into_owned().into_boxed_str()));
    }
    None
}

/// Parse font-size-adjust, resolving from-font from the font metric ratios.
fn font_size_adjust(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mark = input.save();
    if let Some(ExtValue::Number(value)) = parse_part(&NON_NEGATIVE_NUMBER, input, pool, ctx) {
        return Some(ExtValue::Number(value));
    }
    input.restore(mark);
    let component = input.peek()?;
    if component.kind() != ComponentKind::Ident {
        return None;
    }
    let ident = unescape_css(component.text()).to_ascii_lowercase();
    if ident == "none" {
        input.next_component()?;
        return Some(ExtValue::Keyword("none"));
    }
    if ident == "from-font" {
        input.next_component()?;
        return Some(ExtValue::Number(ctx.eval.ex_ratio));
    }
    let prefix = match ident.as_str() {
        "ex-height" => None,
        "cap-height" => Some("cap-height"),
        "ch-width" => Some("ch-width"),
        "ic-width" => Some("ic-width"),
        "ic-height" => Some("ic-height"),
        _ => return None,
    };
    input.next_component()?;
    let mark = input.save();
    if let Some(ExtValue::Number(value)) = parse_part(&NON_NEGATIVE_NUMBER, input, pool, ctx) {
        return Some(basis_value(prefix, value));
    }
    input.restore(mark);
    let factor = input.next_component()?;
    if factor.kind() != ComponentKind::Ident {
        return None;
    }
    if !unescape_css(factor.text()).eq_ignore_ascii_case("from-font") {
        return None;
    }
    let ratio = match prefix {
        None => ctx.eval.ex_ratio,
        Some("cap-height") => ctx.eval.cap_ratio,
        Some("ch-width") => ctx.eval.ch_ratio,
        _ => ctx.eval.ic_ratio,
    };
    Some(basis_value(prefix, ratio))
}

/// Serialize a font-size-adjust factor; the ex-height prefix is left out.
fn basis_value(prefix: Option<&'static str>, value: f32) -> ExtValue {
    match prefix {
        None => ExtValue::Number(value),
        Some(name) => ExtValue::List {
            sep: Sep::Space,
            items: vec![ExtValue::Keyword(name), ExtValue::Number(value)].into_boxed_slice(),
        },
    }
}

/// Resolve a font-width keyword or percentage to the 1/64 percent fixed point.
fn font_width(value: ExtValue) -> Option<ExtValue> {
    let percent = match value {
        ExtValue::Keyword("ultra-condensed") => 50.0,
        ExtValue::Keyword("extra-condensed") => 62.5,
        ExtValue::Keyword("condensed") => 75.0,
        ExtValue::Keyword("semi-condensed") => 87.5,
        ExtValue::Keyword("normal") => 100.0,
        ExtValue::Keyword("semi-expanded") => 112.5,
        ExtValue::Keyword("expanded") => 125.0,
        ExtValue::Keyword("extra-expanded") => 150.0,
        ExtValue::Keyword("ultra-expanded") => 200.0,
        ExtValue::Percent(percent) => percent,
        _ => return None,
    };
    let clamped = percent.clamp(0.0, 1000.0);
    Some(ExtValue::Percent((clamped * 64.0).round() / 64.0))
}

/// Slot and arity of one font-variant-alternates function.
fn alternate_slot(name: &str) -> Option<(usize, bool)> {
    match name {
        "stylistic" => Some((0, true)),
        "styleset" => Some((2, false)),
        "character-variant" => Some((3, false)),
        "swash" => Some((4, true)),
        "ornaments" => Some((5, true)),
        "annotation" => Some((6, true)),
        _ => None,
    }
}

/// Parse font-variant-alternates, one of each part in Stylo's output order.
fn variant_alternates(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let first = input.peek()?;
    if first.kind() == ComponentKind::Ident
        && unescape_css(first.text()).eq_ignore_ascii_case("normal")
    {
        input.next_component()?;
        return Some(ExtValue::Keyword("normal"));
    }
    let mut slots: Vec<Option<ExtValue>> = vec![None; 7];
    let mut count = 0usize;
    while input.peek().is_some() {
        count += 1;
        if count > 7 {
            return None;
        }
        let component = input.next_component()?;
        if component.kind() == ComponentKind::Ident {
            if !unescape_css(component.text()).eq_ignore_ascii_case("historical-forms") {
                return None;
            }
            if slots[1].is_some() {
                return None;
            }
            slots[1] = Some(ExtValue::Keyword("historical-forms"));
            continue;
        }
        if component.kind() != ComponentKind::Function {
            return None;
        }
        let name = unescape_css(component.name()).to_ascii_lowercase();
        let (slot, single) = alternate_slot(&name)?;
        if slots[slot].is_some() {
            return None;
        }
        let syntax = if single {
            &CUSTOM_IDENT
        } else {
            &ALTERNATE_IDENTS
        };
        let mut inner = input.enter(component)?;
        let args = parse_part(syntax, &mut inner, pool, ctx)?;
        if inner.peek().is_some() {
            return None;
        }
        slots[slot] = Some(ExtValue::Func {
            name: ALTERNATE_NAMES[slot],
            args: Box::new(args),
        });
    }
    let items: Vec<ExtValue> = slots.into_iter().flatten().collect();
    Some(ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    })
}

/// True when no pair of exclusive flags is both set.
fn exclusive(bits: u16, pairs: &[(u16, u16)]) -> bool {
    !pairs
        .iter()
        .any(|&(on, off)| bits & on != 0 && bits & off != 0)
}

/// Parse a bitflags value: a single keyword alone, or mixed keywords in any order.
fn parse_flags(
    input: &mut Input<'_>,
    singles: &[(&'static str, u16)],
    mixed: &[(&'static str, u16)],
    valid: fn(u16) -> bool,
) -> Option<ExtValue> {
    let mut bits = 0u16;
    let mut count = 0usize;
    while let Some(component) = input.peek() {
        if component.kind() != ComponentKind::Ident {
            return None;
        }
        let ident = unescape_css(component.text());
        let single = if count == 0 {
            singles
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&ident))
        } else {
            None
        };
        if let Some(&(name, _)) = single {
            input.next_component()?;
            return Some(ExtValue::Keyword(name));
        }
        let found = mixed
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&ident));
        let &(_, bit) = found?;
        if bits & bit != 0 {
            return None;
        }
        bits |= bit;
        count += 1;
        if count > mixed.len() {
            return None;
        }
        input.next_component()?;
    }
    if bits == 0 || !valid(bits) {
        return None;
    }
    let mut items = Vec::new();
    for &(name, bit) in mixed {
        if bits & bit != 0 {
            items.push(ExtValue::Keyword(name));
        }
    }
    Some(ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    })
}

fn east_asian_valid(bits: u16) -> bool {
    let jis = bits & 63;
    (jis == 0 || jis.is_power_of_two()) && exclusive(bits, &[(64, 128)])
}

fn ligature_valid(bits: u16) -> bool {
    exclusive(bits, &[(2, 4), (8, 16), (32, 64), (128, 256)])
}

fn numeric_valid(bits: u16) -> bool {
    exclusive(bits, &[(1, 2), (4, 8), (16, 32)])
}

fn east_asian(input: &mut Input<'_>, _pool: &mut StylePool, _ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    parse_flags(input, &[("normal", 0)], EAST_ASIAN_FLAGS, east_asian_valid)
}

fn ligatures(input: &mut Input<'_>, _pool: &mut StylePool, _ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let singles = [("normal", 0), ("none", 1)];
    parse_flags(input, &singles, LIGATURE_FLAGS, ligature_valid)
}

fn numeric(input: &mut Input<'_>, _pool: &mut StylePool, _ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    parse_flags(input, &[("normal", 0)], NUMERIC_FLAGS, numeric_valid)
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::computed::StylePool;
    use crate::limits::StyleLimits;
    use crate::properties::ext::{parse, ExtCtx};
    use crate::properties::property_meta;
    use crate::values::calc::EvalContext;

    fn text(property: &str, input: &str) -> Option<String> {
        let Some(row) = ROWS
            .iter()
            .find(|row| property_meta(row.id).name == property)
        else {
            panic!("no row for {property}");
        };
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits: &limits,
            writing_mode: crate::computed::WritingMode::HorizontalTb,
        };
        let mut pool = StylePool::new();
        let value = parse(row.syntax, input, &mut pool, &ctx)?;
        let mut out = String::new();
        value.write(&pool, &mut out);
        Some(out)
    }

    #[test]
    fn computed_values_match_stylo() {
        // Accepted texts from /tmp/audit/fails/<property>.tsv; refused ones from
        // css/css-fonts/parsing/*-invalid.html, and math-style from specified/font.rs.
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("font-feature-settings", "\"dlig\"", Some("\"dlig\"")),
            (
                "font-feature-settings",
                "\"tnum\", \"hist\"",
                Some("\"hist\", \"tnum\""),
            ),
            ("font-feature-settings", "\"liga\" off", Some("\"liga\" 0")),
            ("font-feature-settings", "\"smcp\" on", Some("\"smcp\"")),
            (
                "font-feature-settings",
                "\"dlig\" 1, \"smcp\" on, \"liga\" off",
                Some("\"dlig\", \"liga\" 0, \"smcp\""),
            ),
            (
                "font-feature-settings",
                "\"dlig\", \"smcp\", \"dlig\" 0",
                Some("\"dlig\" 0, \"smcp\""),
            ),
            ("font-feature-settings", "\"PKRN\"", Some("\"PKRN\"")),
            (
                "font-feature-settings",
                r#""\22\7d\2f\2a""#,
                Some(r#""\"}/*""#),
            ),
            ("font-feature-settings", "normal", Some("normal")),
            ("font-feature-settings", "normal \"dlig\"", None),
            ("font-feature-settings", "\"aaaaa\"", None),
            ("font-feature-settings", "\"aaaa\" 1.5", None),
            ("font-feature-settings", "dlig", None),
            ("font-feature-settings", "\"aaaa\" on off", None),
            ("font-kerning", "normal", Some("normal")),
            ("font-kerning", "none", Some("none")),
            ("font-kerning", "auto", Some("auto")),
            ("font-kerning", "NONE", Some("none")),
            ("font-kerning", "normal auto", None),
            ("font-kerning", "none, auto", None),
            ("font-language-override", "\"KSW\"", Some("\"KSW\"")),
            ("font-language-override", "\"ENG \"", Some("\"ENG\"")),
            ("font-language-override", "\" en \"", Some("\" en\"")),
            ("font-language-override", "\"1 %\"", Some("\"1 %\"")),
            ("font-language-override", "normal", Some("normal")),
            ("font-language-override", "auto", None),
            ("font-language-override", "\"turkish\"", None),
            ("font-language-override", "\"\"", None),
            ("font-language-override", "\"ENG  \"", None),
            ("font-language-override", "\"xøx\"", None),
            ("font-optical-sizing", "auto", Some("auto")),
            ("font-optical-sizing", "none", Some("none")),
            ("font-optical-sizing", "NONE", Some("none")),
            ("font-optical-sizing", "normal", None),
            ("font-optical-sizing", "auto none", None),
            ("font-palette", "normal", Some("normal")),
            ("font-palette", "light", Some("light")),
            ("font-palette", "dark", Some("dark")),
            ("font-palette", "--pitchfork", Some("--pitchfork")),
            ("font-palette", "--", Some("--")),
            ("font-palette", "none", None),
            ("font-palette", "A", None),
            ("font-palette", "normal light", None),
            ("font-size-adjust", "0.5", Some("0.5")),
            ("font-size-adjust", "ex-height 0.5", Some("0.5")),
            ("font-size-adjust", "cap-height 0.8", Some("cap-height 0.8")),
            ("font-size-adjust", "ch-width 0.4", Some("ch-width 0.4")),
            ("font-size-adjust", "ic-height 1.1", Some("ic-height 1.1")),
            ("font-size-adjust", "from-font", Some("0.5")),
            (
                "font-size-adjust",
                "cap-height from-font",
                Some("cap-height 0.7"),
            ),
            ("font-size-adjust", "ic-width from-font", Some("ic-width 1")),
            (
                "font-size-adjust",
                "cap-height calc(0.5 + 1)",
                Some("cap-height 1.5"),
            ),
            (
                "font-size-adjust",
                "cap-height calc(-0.5)",
                Some("cap-height 0"),
            ),
            ("font-size-adjust", "auto", None),
            ("font-size-adjust", "-10", None),
            ("font-size-adjust", "0.5 ex-height", None),
            ("font-size-adjust", "ex-height", None),
            ("font-size-adjust", "none 0.5", None),
            ("font-size-adjust", "from-font 0.5", None),
            ("font-synthesis-position", "auto", Some("auto")),
            ("font-synthesis-position", "none", Some("none")),
            ("font-synthesis-position", "AUTO", Some("auto")),
            ("font-synthesis-position", "normal", None),
            ("font-synthesis-position", "auto none", None),
            ("font-synthesis-small-caps", "auto", Some("auto")),
            ("font-synthesis-small-caps", "none", Some("none")),
            ("font-synthesis-small-caps", "NONE", Some("none")),
            ("font-synthesis-small-caps", "normal", None),
            ("font-synthesis-small-caps", "auto none", None),
            ("font-synthesis-style", "auto", Some("auto")),
            ("font-synthesis-style", "none", Some("none")),
            ("font-synthesis-style", "oblique-only", Some("oblique-only")),
            ("font-synthesis-style", "normal", None),
            ("font-synthesis-style", "none oblique-only", None),
            ("font-synthesis-weight", "auto", Some("auto")),
            ("font-synthesis-weight", "none", Some("none")),
            ("font-synthesis-weight", "AUTO", Some("auto")),
            ("font-synthesis-weight", "normal", None),
            ("font-synthesis-weight", "auto none", None),
            ("font-variant-alternates", "normal", Some("normal")),
            (
                "font-variant-alternates",
                "historical-forms",
                Some("historical-forms"),
            ),
            (
                "font-variant-alternates",
                "styleset(more, than, one)",
                Some("styleset(more, than, one)"),
            ),
            (
                "font-variant-alternates",
                "character-variant(more, than, one)",
                Some("character-variant(more, than, one)"),
            ),
            (
                "font-variant-alternates",
                "styleset(more, than, one) character-variant(more, than, one)",
                Some("styleset(more, than, one) character-variant(more, than, one)"),
            ),
            (
                "font-variant-alternates",
                "swash(one) ornaments(two) annotation(three)",
                Some("swash(one) ornaments(two) annotation(three)"),
            ),
            (
                "font-variant-alternates",
                "stylistic(more, than, one)",
                None,
            ),
            ("font-variant-alternates", "swash(one) swash(two)", None),
            ("font-variant-alternates", "annotation()", None),
            ("font-variant-alternates", "normal historical-forms", None),
            (
                "font-variant-alternates",
                "historical-forms(argument)",
                None,
            ),
            ("font-variant-caps", "normal", Some("normal")),
            ("font-variant-caps", "small-caps", Some("small-caps")),
            (
                "font-variant-caps",
                "all-small-caps",
                Some("all-small-caps"),
            ),
            ("font-variant-caps", "petite-caps", Some("petite-caps")),
            (
                "font-variant-caps",
                "all-petite-caps",
                Some("all-petite-caps"),
            ),
            ("font-variant-caps", "unicase", Some("unicase")),
            ("font-variant-caps", "titling-caps", Some("titling-caps")),
            ("font-variant-caps", "auto", None),
            ("font-variant-caps", "normal unicase", None),
            ("font-variant-caps", "small-caps all-small-caps", None),
            ("font-variant-east-asian", "normal", Some("normal")),
            ("font-variant-east-asian", "jis78", Some("jis78")),
            ("font-variant-east-asian", "jis83 ruby", Some("jis83 ruby")),
            (
                "font-variant-east-asian",
                "full-width traditional",
                Some("traditional full-width"),
            ),
            (
                "font-variant-east-asian",
                "ruby full-width simplified",
                Some("simplified full-width ruby"),
            ),
            (
                "font-variant-east-asian",
                "jis04 proportional-width",
                Some("jis04 proportional-width"),
            ),
            ("font-variant-east-asian", "jis78 jis83", None),
            (
                "font-variant-east-asian",
                "full-width proportional-width",
                None,
            ),
            ("font-variant-east-asian", "normal ruby", None),
            ("font-variant-east-asian", "jis90 traditional", None),
            ("font-variant-east-asian", "normal none", None),
            ("font-variant-emoji", "normal", Some("normal")),
            ("font-variant-emoji", "text", Some("text")),
            ("font-variant-emoji", "emoji", Some("emoji")),
            ("font-variant-emoji", "unicode", Some("unicode")),
            ("font-variant-emoji", "auto", None),
            ("font-variant-emoji", "none", None),
            ("font-variant-emoji", "normal text", None),
            ("font-variant-ligatures", "normal", Some("normal")),
            ("font-variant-ligatures", "none", Some("none")),
            (
                "font-variant-ligatures",
                "common-ligatures",
                Some("common-ligatures"),
            ),
            (
                "font-variant-ligatures",
                "no-contextual common-ligatures",
                Some("common-ligatures no-contextual"),
            ),
            (
                "font-variant-ligatures",
                "common-ligatures no-discretionary-ligatures historical-ligatures",
                Some("common-ligatures no-discretionary-ligatures historical-ligatures"),
            ),
            (
                "font-variant-ligatures",
                "contextual no-historical-ligatures",
                Some("no-historical-ligatures contextual"),
            ),
            ("font-variant-ligatures", "none normal", None),
            ("font-variant-ligatures", "normal common-ligatures", None),
            (
                "font-variant-ligatures",
                "common-ligatures no-common-ligatures",
                None,
            ),
            (
                "font-variant-ligatures",
                "common-ligatures common-ligatures",
                None,
            ),
            ("font-variant-numeric", "lining-nums", Some("lining-nums")),
            (
                "font-variant-numeric",
                "ordinal slashed-zero",
                Some("ordinal slashed-zero"),
            ),
            (
                "font-variant-numeric",
                "oldstyle-nums tabular-nums diagonal-fractions",
                Some("oldstyle-nums tabular-nums diagonal-fractions"),
            ),
            (
                "font-variant-numeric",
                "slashed-zero ordinal stacked-fractions proportional-nums lining-nums",
                Some("lining-nums proportional-nums stacked-fractions ordinal slashed-zero"),
            ),
            ("font-variant-numeric", "auto", None),
            ("font-variant-numeric", "normal lining-nums", None),
            ("font-variant-numeric", "lining-nums oldstyle-nums", None),
            (
                "font-variant-numeric",
                "tabular-nums proportional-nums",
                None,
            ),
            ("font-variant-position", "normal", Some("normal")),
            ("font-variant-position", "sub", Some("sub")),
            ("font-variant-position", "super", Some("super")),
            ("font-variant-position", "auto", None),
            ("font-variant-position", "super sub", None),
            (
                "font-variation-settings",
                "\"wght\" 700",
                Some("\"wght\" 700"),
            ),
            (
                "font-variation-settings",
                "\"AB@D\" 0.5",
                Some("\"AB@D\" 0.5"),
            ),
            (
                "font-variation-settings",
                "\"a cd\" 0.5",
                Some("\"a cd\" 0.5"),
            ),
            (
                "font-variation-settings",
                "\"wght\" 700, \"wght\" 500",
                Some("\"wght\" 500"),
            ),
            (
                "font-variation-settings",
                "\"wght\" 100, \"wdth\" 200, \"wght\" 300, \"wdth\" 400",
                Some("\"wdth\" 400, \"wght\" 300"),
            ),
            (
                "font-variation-settings",
                "'wght' 1e3, 'slnt' -450.0e-1",
                Some("\"slnt\" -45, \"wght\" 1000"),
            ),
            (
                "font-variation-settings",
                "\"XHGT\" calc(0.4 + 0.3)",
                Some("\"XHGT\" 0.7"),
            ),
            (
                "font-variation-settings",
                "\"wght\" calc(10)",
                Some("\"wght\" 10"),
            ),
            (
                "font-variation-settings",
                "\"wght\" sign(2px)",
                Some("\"wght\" 1"),
            ),
            ("font-variation-settings", "700", None),
            ("font-variation-settings", "\"XHGT\"", None),
            ("font-variation-settings", "wght 700", None),
            ("font-variation-settings", "\"wgt\" 700", None),
            ("font-variation-settings", "\"wght\" 100px", None),
            ("font-variation-settings", "\"wght\" 42%", None),
            ("font-variation-settings", "\"wght\" calc(100%)", None),
            ("font-width", "ultra-condensed", Some("50%")),
            ("font-width", "extra-condensed", Some("62.5%")),
            ("font-width", "semi-condensed", Some("87.5%")),
            ("font-width", "normal", Some("100%")),
            ("font-width", "semi-expanded", Some("112.5%")),
            ("font-width", "ultra-expanded", Some("200%")),
            ("font-width", "234.5%", Some("234.5%")),
            ("font-width", "calc(0%)", Some("0%")),
            ("font-width", "calc(-100%)", Some("0%")),
            ("font-width", "calc(100% + 100%)", Some("200%")),
            ("font-width", "auto", None),
            ("font-width", "-50%", None),
            ("font-width", "condensed expanded", None),
            ("font-width", "normal, ultra-condensed", None),
            ("math-style", "normal", Some("normal")),
            ("math-style", "compact", Some("compact")),
            ("math-style", "COMPACT", Some("compact")),
            ("math-style", "auto", None),
            ("math-style", "normal compact", None),
        ];
        for &(property, input, expected) in cases {
            assert_eq!(
                text(property, input).as_deref(),
                expected,
                "{property}: {input}"
            );
        }
    }
}
