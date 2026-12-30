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

/// The metric that a computed `font-size-adjust` scales the font size by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SizeAdjustMetric {
    ExHeight,
    CapHeight,
    ChWidth,
    IcWidth,
    IcHeight,
}

/// Read `font-size-adjust` as its metric and factor; `None` for `none`.
pub fn font_size_adjust_value(value: &ExtValue) -> Option<(SizeAdjustMetric, f32)> {
    match value {
        ExtValue::Number(factor) => Some((SizeAdjustMetric::ExHeight, *factor)),
        ExtValue::List { items, .. } if items.len() == 2 => {
            let (ExtValue::Keyword(name), ExtValue::Number(factor)) = (&items[0], &items[1]) else {
                return None;
            };
            let metric = match *name {
                "ex-height" => SizeAdjustMetric::ExHeight,
                "cap-height" => SizeAdjustMetric::CapHeight,
                "ch-width" => SizeAdjustMetric::ChWidth,
                "ic-width" => SizeAdjustMetric::IcWidth,
                "ic-height" => SizeAdjustMetric::IcHeight,
                _ => return None,
            };
            Some((metric, *factor))
        }
        _ => None,
    }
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
mod tests;
