// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font settings, font-variant, font-width and math-style longhands.

use super::syntax::{
    comma_repeat, find_ci, rows, take_keyword, ComponentKind, ExtCtx, FlagOutput, FlagSpec, Input,
    Syntax,
};
use super::value::{ExtValue, Sep};
use super::{
    parse_part, ExtRow, AUTO_NONE, IDENT_ANY, INTEGER_ANY, NORMAL, NUMBER_NON_NEGATIVE,
    NUMBER_UNBOUNDED, PERCENT_NON_NEGATIVE, STR,
};
use crate::computed::StylePool;
use crate::properties::PropertyId;
use crate::syntax::tokenizer::unescape_css;

static KERNING: Syntax = Syntax::Keywords(&["auto", "none", "normal"]);
static SYNTHESIS_STYLE: Syntax = Syntax::Keywords(&["auto", "none", "oblique-only"]);
static VARIANT_CAPS: Syntax = Syntax::Keywords(&[
    "normal",
    "small-caps",
    "all-small-caps",
    "petite-caps",
    "all-petite-caps",
    "unicase",
    "titling-caps",
]);
static VARIANT_EMOJI: Syntax = Syntax::Keywords(&["normal", "text", "emoji", "unicode"]);
static VARIANT_POSITION: Syntax = Syntax::Keywords(&["normal", "sub", "super"]);
static MATH_STYLE: Syntax = Syntax::Keywords(&["normal", "compact"]);
static MATH_DEPTH: Syntax = Syntax::Custom(math_depth);
const TAG: Syntax = Syntax::Map(&STR, font_tag);
const FEATURE_VALUE: Syntax = Syntax::OneOf(&[
    Syntax::Integer {
        min: 0,
        max: i32::MAX,
    },
    Syntax::Map(&Syntax::Keywords(&["on", "off"]), feature_switch),
]);

static FEATURE_ENTRY: Syntax = Syntax::Seq(Sep::Space, &[TAG, Syntax::Opt(&FEATURE_VALUE)]);
static FEATURE_LIST: Syntax = comma_repeat(&FEATURE_ENTRY, usize::MAX);
static FEATURE_SETTINGS: Syntax =
    Syntax::OneOf(&[NORMAL, Syntax::Map(&FEATURE_LIST, feature_settings)]);

static VARIATION_ENTRY: Syntax = Syntax::Seq(Sep::Space, &[TAG, NUMBER_UNBOUNDED]);
static VARIATION_LIST: Syntax = comma_repeat(&VARIATION_ENTRY, usize::MAX);
static VARIATION_SETTINGS: Syntax =
    Syntax::OneOf(&[NORMAL, Syntax::Map(&VARIATION_LIST, variation_settings)]);

static LANGUAGE_OVERRIDE: Syntax = Syntax::OneOf(&[NORMAL, Syntax::Map(&STR, language_tag)]);

static FONT_PALETTE: Syntax = Syntax::Custom(font_palette);
static FONT_SIZE_ADJUST: Syntax = Syntax::Custom(font_size_adjust);

/// Font-width keywords and the percentage each computes to.
static FONT_WIDTH_KEYWORDS: &[(&str, ExtValue)] = &[
    ("ultra-condensed", ExtValue::Percent(50.0)),
    ("extra-condensed", ExtValue::Percent(62.5)),
    ("condensed", ExtValue::Percent(75.0)),
    ("semi-condensed", ExtValue::Percent(87.5)),
    ("normal", ExtValue::Percent(100.0)),
    ("semi-expanded", ExtValue::Percent(112.5)),
    ("expanded", ExtValue::Percent(125.0)),
    ("extra-expanded", ExtValue::Percent(150.0)),
    ("ultra-expanded", ExtValue::Percent(200.0)),
];

static FONT_WIDTH: Syntax = Syntax::Map(
    &Syntax::OneOf(&[Syntax::MapTable(FONT_WIDTH_KEYWORDS), PERCENT_NON_NEGATIVE]),
    font_width,
);

static VARIANT_ALTERNATES: Syntax = Syntax::Custom(variant_alternates);
static ALTERNATE_IDENTS: Syntax = comma_repeat(&IDENT_ANY, usize::MAX);

static EAST_ASIAN: Syntax = Syntax::FlagSet(&EAST_ASIAN_SPEC);
static LIGATURES: Syntax = Syntax::FlagSet(&LIGATURE_SPEC);
static NUMERIC: Syntax = Syntax::FlagSet(&NUMERIC_SPEC);

static EAST_ASIAN_SPEC: FlagSpec = FlagSpec::new(
    &[
        "jis78",
        "jis83",
        "jis90",
        "jis04",
        "simplified",
        "traditional",
        "full-width",
        "proportional-width",
        "ruby",
    ],
    FlagOutput::List,
)
.singles(&["normal"])
.groups(&[0b0011_1111, 0b1100_0000]);
static LIGATURE_SPEC: FlagSpec = FlagSpec::new(
    &[
        "common-ligatures",
        "no-common-ligatures",
        "discretionary-ligatures",
        "no-discretionary-ligatures",
        "historical-ligatures",
        "no-historical-ligatures",
        "contextual",
        "no-contextual",
    ],
    FlagOutput::List,
)
.singles(&["normal", "none"])
.groups(&[0b11, 0b1100, 0b110000, 0b11000000]);
static NUMERIC_SPEC: FlagSpec = FlagSpec::new(
    &[
        "lining-nums",
        "oldstyle-nums",
        "proportional-nums",
        "tabular-nums",
        "diagonal-fractions",
        "stacked-fractions",
        "ordinal",
        "slashed-zero",
    ],
    FlagOutput::List,
)
.singles(&["normal"])
.groups(&[0b11, 0b1100, 0b110000]);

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

pub static ROWS: &[ExtRow] = rows! {
    FontFeatureSettings => "normal", FEATURE_SETTINGS;
    FontKerning => "auto", KERNING;
    FontLanguageOverride => "normal", LANGUAGE_OVERRIDE;
    FontOpticalSizing => "auto", AUTO_NONE;
    FontPalette => "normal", FONT_PALETTE;
    FontSizeAdjust => "none", FONT_SIZE_ADJUST;
    FontSynthesisPosition => "auto", AUTO_NONE;
    FontSynthesisSmallCaps => "auto", AUTO_NONE;
    FontSynthesisStyle => "auto", SYNTHESIS_STYLE;
    FontSynthesisWeight => "auto", AUTO_NONE;
    FontVariantAlternates => "normal", VARIANT_ALTERNATES;
    FontVariantCaps => "normal", VARIANT_CAPS;
    FontVariantEastAsian => "normal", EAST_ASIAN;
    FontVariantEmoji => "normal", VARIANT_EMOJI;
    FontVariantLigatures => "normal", LIGATURES;
    FontVariantNumeric => "normal", NUMERIC;
    FontVariantPosition => "normal", VARIANT_POSITION;
    FontVariationSettings => "normal", VARIATION_SETTINGS;
    FontWidth => "100%", FONT_WIDTH;
    MathDepth => "0", MATH_DEPTH;
    MathStyle => "normal", MATH_STYLE;
};

/// Parse math-depth against the parent's computed depth and math-style.
fn math_depth(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<ExtValue> {
    let parent = match pool.ext_value(ctx.parent_ext, PropertyId::MathDepth) {
        Some(ExtValue::Integer(depth)) => *depth,
        _ => 0,
    };
    let value = if take_keyword(input, "auto-add") {
        let compact = matches!(
            pool.ext_value(ctx.parent_ext, PropertyId::MathStyle),
            Some(ExtValue::Keyword("compact"))
        );
        if compact {
            parent.saturating_add(1)
        } else {
            parent
        }
    } else {
        let mark = input.save();
        if let Some(delta) = add_argument(input, pool, ctx) {
            parent.saturating_add(delta)
        } else {
            input.restore(mark);
            let ExtValue::Integer(value) = parse_part(&INTEGER_ANY, input, pool, ctx)? else {
                return None;
            };
            value
        }
    };
    Some(ExtValue::Integer(
        value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)),
    ))
}

/// Parse the `add(<integer>)` function, leaving other input untouched.
fn add_argument(input: &mut Input<'_>, pool: &mut StylePool, ctx: &ExtCtx<'_>) -> Option<i32> {
    let mark = input.save();
    let component = input.next_component()?;
    if component.kind() != ComponentKind::Function || !crate::ascii::eq_ci(component.name(), "add")
    {
        input.restore(mark);
        return None;
    }
    let mut inner = input.enter(component)?;
    let ExtValue::Integer(delta) = parse_part(&INTEGER_ANY, &mut inner, pool, ctx)? else {
        return None;
    };
    inner.is_empty().then_some(delta)
}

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

#[cfg(test)]
static SETTINGS_COMPARISONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Sort settings by tag and keep the last value of each repeated tag.
#[inline(never)]
fn dedup_settings(mut entries: Vec<(Box<str>, ExtValue)>) -> Vec<(Box<str>, ExtValue)> {
    entries.sort_by(|a, b| {
        #[cfg(test)]
        SETTINGS_COMPARISONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        a.0.cmp(&b.0)
    });
    let mut out: Vec<(Box<str>, ExtValue)> = Vec::with_capacity(entries.len());
    for entry in entries {
        match out.last_mut() {
            Some(last) if last.0 == entry.0 => *last = entry,
            _ => out.push(entry),
        }
    }
    out
}

/// Extract one tag and optional value pair from a settings entry.
#[inline(never)]
fn settings_entry(item: ExtValue, default_one: bool) -> Option<(Box<str>, ExtValue)> {
    let ExtValue::List { items: parts, .. } = item else {
        return None;
    };
    let mut parts = parts.into_vec().into_iter();
    let Some(ExtValue::Str(tag)) = parts.next() else {
        return None;
    };
    match (parts.next(), parts.next()) {
        (Some(value), None) => Some((tag, value)),
        (None, _) if default_one => Some((tag, ExtValue::Integer(1))),
        _ => None,
    }
}

/// Collect settings entries from a parsed list, moving tags and values.
#[inline(never)]
fn settings_entries(value: ExtValue, default_one: bool) -> Option<Vec<(Box<str>, ExtValue)>> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let mut entries: Vec<(Box<str>, ExtValue)> = Vec::with_capacity(items.len());
    for item in items.into_vec() {
        let entry = settings_entry(item, default_one)?;
        entries.push(entry);
    }
    Some(entries)
}

/// Serialize deduplicated settings entries back into a comma list.
#[inline(never)]
fn settings_list(entries: Vec<(Box<str>, ExtValue)>, omit_one: bool) -> ExtValue {
    let mut out = Vec::with_capacity(entries.len());
    for (tag, value) in entries {
        if omit_one && value == ExtValue::Integer(1) {
            out.push(ExtValue::Str(tag));
        } else {
            out.push(ExtValue::List {
                sep: Sep::Space,
                items: vec![ExtValue::Str(tag), value].into_boxed_slice(),
            });
        }
    }
    ExtValue::List {
        sep: Sep::Comma,
        items: out.into_boxed_slice(),
    }
}

/// Parse a settings list, sort and dedupe it, and serialize the result.
#[inline(never)]
fn settings_output(value: ExtValue, default_one: bool, omit_one: bool) -> Option<ExtValue> {
    let entries = settings_entries(value, default_one)?;
    let entries = dedup_settings(entries);
    Some(settings_list(entries, omit_one))
}

/// Computed font-feature-settings: sorted, deduplicated, value 1 left out.
fn feature_settings(value: ExtValue) -> Option<ExtValue> {
    settings_output(value, true, true)
}

/// Computed font-variation-settings: sorted and deduplicated, value always kept.
fn variation_settings(value: ExtValue) -> Option<ExtValue> {
    settings_output(value, false, false)
}

/// Keep a 1-to-4-byte ASCII language tag, trailing whitespace trimmed (FontLanguageOverride).
#[inline(never)]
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
#[inline(never)]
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
    if let Some(keyword) = find_ci(&["normal", "light", "dark"], &ident) {
        return Some(ExtValue::Keyword(keyword));
    }
    if ident.starts_with("--") {
        return Some(ExtValue::Ident(ident.into_owned().into_boxed_str()));
    }
    None
}

/// Parse font-size-adjust, resolving from-font from the font metric ratios.
#[inline(never)]
fn font_size_adjust(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let mark = input.save();
    if let Some(ExtValue::Number(value)) = parse_part(&NUMBER_NON_NEGATIVE, input, pool, ctx) {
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
    if let Some(ExtValue::Number(value)) = parse_part(&NUMBER_NON_NEGATIVE, input, pool, ctx) {
        return Some(basis_value(prefix, value));
    }
    input.restore(mark);
    let factor = input.next_component()?;
    if factor.kind() != ComponentKind::Ident {
        return None;
    }
    if !crate::ascii::eq_ci(&unescape_css(factor.text()), "from-font") {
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

/// Snap a font-width percentage to the 1/64 percent fixed point.
#[inline(never)]
fn font_width(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::Percent(percent) = value else {
        return None;
    };
    let clamped = percent.clamp(0.0, 8191.75);
    Some(ExtValue::Percent((clamped * 64.0).round() / 64.0))
}

/// Function name, output slot, and whether it takes a single ident.
static ALTERNATE_FUNCS: [(&str, usize, bool); 6] = [
    ("stylistic", 0, true),
    ("styleset", 2, false),
    ("character-variant", 3, false),
    ("swash", 4, true),
    ("ornaments", 5, true),
    ("annotation", 6, true),
];

/// Slot and arity of one font-variant-alternates function.
fn alternate_slot(name: &str) -> Option<(usize, bool)> {
    let entry = ALTERNATE_FUNCS
        .iter()
        .find(|entry| crate::ascii::eq_ci(entry.0, name))?;
    Some((entry.1, entry.2))
}

/// Parse every alternate part into its slot, rejecting duplicates.
#[inline(never)]
fn parse_alternates(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
    slots: &mut [Option<ExtValue>; 7],
) -> Option<()> {
    while input.peek().is_some() {
        let component = input.next_component()?;
        if component.kind() == ComponentKind::Ident {
            if !crate::ascii::eq_ci(&unescape_css(component.text()), "historical-forms") {
                return None;
            }
            let entry = slots.get_mut(1)?;
            if entry.is_some() {
                return None;
            }
            *entry = Some(ExtValue::Keyword("historical-forms"));
            continue;
        }
        if component.kind() != ComponentKind::Function {
            return None;
        }
        let name = unescape_css(component.name());
        let (slot, single) = alternate_slot(&name)?;
        let slot_name = ALTERNATE_NAMES.get(slot).copied()?;
        let entry = slots.get_mut(slot)?;
        if entry.is_some() {
            return None;
        }
        let syntax = if single {
            &IDENT_ANY
        } else {
            &ALTERNATE_IDENTS
        };
        let mut inner = input.enter(component)?;
        let args = parse_part(syntax, &mut inner, pool, ctx)?;
        if inner.peek().is_some() {
            return None;
        }
        *entry = Some(ExtValue::Func {
            name: slot_name,
            args: Box::new(args),
        });
    }
    Some(())
}

/// Build the ordered alternate list from filled slots.
#[inline(never)]
fn alternates_list(slots: [Option<ExtValue>; 7]) -> ExtValue {
    let items: Vec<ExtValue> = slots.into_iter().flatten().collect();
    ExtValue::List {
        sep: Sep::Space,
        items: items.into_boxed_slice(),
    }
}

/// Parse font-variant-alternates, one of each part in Stylo's output order.
#[inline(never)]
fn variant_alternates(
    input: &mut Input<'_>,
    pool: &mut StylePool,
    ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    if take_keyword(input, "normal") {
        return Some(ExtValue::Keyword("normal"));
    }
    let mut slots: [Option<ExtValue>; 7] = std::array::from_fn(|_| None);
    parse_alternates(input, pool, ctx, &mut slots)?;
    if slots.iter().all(Option::is_none) {
        return None;
    }
    Some(alternates_list(slots))
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::check_cases;
    use crate::properties::PropertyId;

    #[test]
    fn computed_values_match_stylo() {
        // Accepted texts are Stylo's computed values. Refused ones come from WPT
        // css/css-fonts/parsing/*-invalid.html.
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
            ("font-variant-alternates", "/**/", None),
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
            ("font-width", "1500%", Some("1500%")),
            ("font-width", "9000%", Some("8191.75%")),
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
            ("math-depth", "0", Some("0")),
            ("math-depth", "2", Some("2")),
            ("math-depth", "-3", Some("-3")),
            ("math-depth", "calc(2)", Some("2")),
            ("math-depth", "calc(1.5)", Some("2")),
            ("math-depth", "300", Some("300")),
            ("math-depth", "-300", Some("-300")),
            ("math-depth", "40000", Some("32767")),
            ("math-depth", "-40000", Some("-32768")),
            ("math-depth", "auto-add", Some("0")),
            ("math-depth", "AUTO-ADD", Some("0")),
            ("math-depth", "add(2)", Some("2")),
            ("math-depth", "add(-5)", Some("-5")),
            ("math-depth", "add(calc(2))", Some("2")),
            ("math-depth", "1.5", None),
            ("math-depth", "add(1.5)", None),
            ("math-depth", "add()", None),
            ("math-depth", "add", None),
            ("math-depth", "auto-add 1", None),
            ("math-depth", "add(1) 2", None),
            ("math-depth", "add(1.5) 2", None),
            ("math-depth", "auto", None),
        ];
        check_cases(ROWS, cases);
    }

    #[test]
    fn math_depth_follows_parent_depth_and_math_style() {
        use crate::computed::{ExtStyle, StylePool};
        use crate::limits::StyleLimits;
        use crate::properties::ext::{parse, ExtCtx};
        use crate::properties::ext::value::ExtValue;
        use crate::values::calc::EvalContext;
        let eval = EvalContext::default();
        let limits = StyleLimits::default();
        let mut pool = StylePool::new();
        let normal = pool.intern_ext(ExtStyle(Box::new([(
            PropertyId::MathDepth,
            ExtValue::Integer(2),
        )])));
        let compact = pool.intern_ext(ExtStyle(Box::new([
            (PropertyId::MathDepth, ExtValue::Integer(2)),
            (PropertyId::MathStyle, ExtValue::Keyword("compact")),
        ])));
        let maxed = pool.intern_ext(ExtStyle(Box::new([
            (PropertyId::MathDepth, ExtValue::Integer(32_767)),
            (PropertyId::MathStyle, ExtValue::Keyword("compact")),
        ])));
        let base = pool.clone();
        let render = |parent_ext, text: &str| {
            let ctx = ExtCtx {
                eval: &eval,
                dark_mode: false,
                limits: &limits,
                writing_mode: crate::computed::WritingMode::HorizontalTb,
                parent_ext,
            };
            let mut scratch = base.clone();
            let value = parse(&super::MATH_DEPTH, text, &mut scratch, &ctx)?;
            let mut out = String::new();
            value.write(&scratch, &mut out);
            Some(out)
        };
        let cases: &[(&str, Option<&str>)] = &[
            ("auto-add", Some("2")),
            ("add(3)", Some("5")),
            ("1", Some("1")),
            ("300", Some("300")),
            ("-300", Some("-300")),
            ("add(-5)", Some("-3")),
        ];
        for &(text, expected) in cases {
            assert_eq!(render(normal, text).as_deref(), expected, "normal {text}");
        }
        assert_eq!(render(compact, "auto-add").as_deref(), Some("3"));
        assert_eq!(render(compact, "add(1)").as_deref(), Some("3"));
        assert_eq!(
            render(crate::computed::ExtId(0), "auto-add").as_deref(),
            Some("0")
        );
        assert_eq!(
            render(crate::computed::ExtId(0), "add(-1)").as_deref(),
            Some("-1")
        );
        assert_eq!(render(maxed, "auto-add").as_deref(), Some("32767"));
    }

    #[test]
    fn settings_sort_is_not_quadratic_and_keeps_last() {
        use super::{dedup_settings, SETTINGS_COMPARISONS};
        use crate::properties::ext::value::ExtValue;
        use std::sync::atomic::Ordering;
        let entries: Vec<(Box<str>, ExtValue)> = (0..1024)
            .rev()
            .map(|i| {
                (
                    format!("\"a{i:04}\"").into_boxed_str(),
                    ExtValue::Integer(i),
                )
            })
            .collect();
        SETTINGS_COMPARISONS.store(0, Ordering::Relaxed);
        assert_eq!(dedup_settings(entries).len(), 1024);
        assert!(SETTINGS_COMPARISONS.load(Ordering::Relaxed) < 50_000);
        let dup: Vec<(Box<str>, ExtValue)> = vec![
            ("a".into(), ExtValue::Integer(1)),
            ("b".into(), ExtValue::Integer(2)),
            ("a".into(), ExtValue::Integer(3)),
        ];
        assert_eq!(
            dedup_settings(dup),
            vec![
                ("a".into(), ExtValue::Integer(3)),
                ("b".into(), ExtValue::Integer(2)),
            ]
        );
    }
}
