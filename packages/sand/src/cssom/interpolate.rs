// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Computed-value interpolation for CSS animations and transitions.

mod lists;
mod transform;

use crate::computed::serialize::write_lp;
use crate::computed::LengthPct;
use crate::limits::StyleLimits;
use crate::properties::{property_meta, PropertyId, ValueGrammar};
use crate::values::calc::{eval_number, parse_length_or_pct_tree, CalcLength, EvalContext};
use crate::values::color::{parse_specified_color, Color, ColorSpace, SpecifiedColor, IS_LEGACY_SRGB};

/// Interpolate two computed-value texts for `property` at `progress`.
pub fn interpolate(
    property: PropertyId,
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    let meta = property_meta(property);
    let name = meta.name();
    if name.starts_with("animation-") || name.starts_with("transition-") {
        return None;
    }
    let mixed = interpolate_structured(name, from, to, progress, limits)
        .unwrap_or_else(|| interpolate_list(name, meta.grammar, from, to, progress, limits));
    Some(mixed.unwrap_or_else(|| discrete(from, to, progress)))
}

/// The value of a property whose parts have to be paired by meaning. `None` for any other
/// property, and `Some(None)` for a pair that cannot be mixed.
fn interpolate_structured(
    name: &str,
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<Option<String>> {
    Some(match name {
        "transform" => transform::interpolate_transform(from, to, progress, limits),
        "translate" => transform::interpolate_translate(from, to, progress, limits),
        "scale" => transform::interpolate_scale(from, to, progress, limits),
        "rotate" => transform::interpolate_rotate(from, to, progress, limits),
        "box-shadow" | "text-shadow" => lists::interpolate_shadows(from, to, progress, limits),
        "filter" | "backdrop-filter" => lists::interpolate_filters(from, to, progress, limits),
        "background-position"
        | "background-position-x"
        | "background-position-y"
        | "background-size"
        | "mask-position"
        | "mask-size" => lists::interpolate_background(from, to, progress, limits),
        "clip-path" => lists::interpolate_clip_path(from, to, progress, limits),
        _ => return None,
    })
}

fn interpolate_list(
    name: &str,
    grammar: ValueGrammar,
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    match (split_list(from), split_list(to)) {
        (Some((left, sep_l)), Some((right, sep_r)))
            if left.len() == right.len() && sep_l == sep_r =>
        {
            let parts = left.iter().zip(right.iter()).map(|(&a, &b)| {
                interpolate_scalar(name, grammar, a, b, progress, limits)
                    .unwrap_or_else(|| discrete(a, b, progress))
            });
            Some(parts.collect::<Vec<_>>().join(sep_l))
        }
        (Some(_), _) | (_, Some(_)) => None,
        (None, None) => interpolate_scalar(name, grammar, from, to, progress, limits),
    }
}

fn interpolate_scalar(
    name: &str,
    grammar: ValueGrammar,
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    let (from, to) = (from.trim_ascii(), to.trim_ascii());
    if name == "visibility" {
        return interpolate_visibility(from, to, progress);
    }
    match grammar {
        ValueGrammar::Number | ValueGrammar::FontWeight => {
            interpolate_number(name, from, to, progress, limits)
        }
        ValueGrammar::Integer | ValueGrammar::ZIndex => {
            interpolate_integer(from, to, progress, limits)
        }
        ValueGrammar::LengthPct
        | ValueGrammar::LengthPctAuto
        | ValueGrammar::BorderWidth
        | ValueGrammar::FontSize
        | ValueGrammar::LineHeight => interpolate_length(from, to, progress, limits),
        ValueGrammar::Color => interpolate_color_text(from, to, progress, limits),
        ValueGrammar::Ext if name.ends_with("opacity") => {
            interpolate_number(name, from, to, progress, limits)
        }
        ValueGrammar::Ext => interpolate_color_text(from, to, progress, limits),
        _ => None,
    }
}

fn interpolate_visibility(from: &str, to: &str, progress: f64) -> Option<String> {
    if from == to {
        return Some(from.to_owned());
    }
    if from != "visible" && to != "visible" {
        return None;
    }
    let pick = if progress <= 0.0 {
        from
    } else if progress >= 1.0 {
        to
    } else {
        "visible"
    };
    Some(pick.to_owned())
}

fn interpolate_number(
    name: &str,
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    let eval = EvalContext::default();
    let a = eval_number(from, &eval, limits)?;
    let b = eval_number(to, &eval, limits)?;
    let mut value = a + (b - a) * progress;
    if name == "opacity" || name.ends_with("-opacity") {
        value = value.clamp(0.0, 1.0);
    }
    Some(crate::computed::serialize::fmt_num(value as f32))
}

fn interpolate_integer(
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    let eval = EvalContext::default();
    let a = eval_number(from, &eval, limits)?;
    let b = eval_number(to, &eval, limits)?;
    Some(((a + (b - a) * progress) + 0.5).floor().to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LengthKind {
    Px,
    Pct,
    Calc,
}

struct LengthParts {
    px: f32,
    pct: f32,
    kind: LengthKind,
}

fn length_parts(value: CalcLength) -> Option<LengthParts> {
    match value {
        CalcLength::Px(px) => Some(LengthParts {
            px,
            pct: 0.0,
            kind: LengthKind::Px,
        }),
        CalcLength::Pct(pct) => Some(LengthParts {
            px: 0.0,
            pct,
            kind: LengthKind::Pct,
        }),
        CalcLength::Calc { px, pct } => Some(LengthParts {
            px,
            pct,
            kind: LengthKind::Calc,
        }),
        CalcLength::Expr(_) => None,
    }
}

fn interpolate_length(from: &str, to: &str, progress: f64, limits: &StyleLimits) -> Option<String> {
    let eval = EvalContext::default();
    let a = length_parts(parse_length_or_pct_tree(from, &eval, limits)?)?;
    let b = length_parts(parse_length_or_pct_tree(to, &eval, limits)?)?;
    let px = f64::from(a.px) + (f64::from(b.px) - f64::from(a.px)) * progress;
    let pct = f64::from(a.pct) + (f64::from(b.pct) - f64::from(a.pct)) * progress;
    let value = match (a.kind, b.kind) {
        (LengthKind::Px, LengthKind::Px) => LengthPct::Px(px as f32),
        (LengthKind::Pct, LengthKind::Pct) => LengthPct::Pct(pct as f32),
        _ => LengthPct::Calc {
            px: px as f32,
            pct: pct as f32,
        },
    };
    let mut out = String::new();
    write_lp(value, &mut out);
    Some(out)
}

fn interpolate_color_text(
    from: &str,
    to: &str,
    progress: f64,
    limits: &StyleLimits,
) -> Option<String> {
    let a = parse_color_value(from, limits)?;
    let b = parse_color_value(to, limits)?;
    let color = interpolate_color(a, b, progress);
    let mut out = String::new();
    color.write(&mut out);
    Some(out)
}

fn parse_color_value(input: &str, limits: &StyleLimits) -> Option<Color> {
    let eval = EvalContext::default();
    let spec = parse_specified_color(input, false, &eval, limits)?;
    match &spec {
        SpecifiedColor::Absolute(color) => Some(*color),
        SpecifiedColor::Expr(_) if !spec.uses_current_color() => {
            Some(spec.resolve_with_palette(Color::BLACK, false, Color::BLACK, &eval, limits))
        }
        _ => None,
    }
}

fn interpolate_color(from: Color, to: Color, progress: f64) -> Color {
    if from.is_legacy_syntax() && to.is_legacy_syntax() {
        let a = from.into_srgb_legacy();
        let b = to.into_srgb_legacy();
        let mut color = interpolate_space(&a, &b, progress, ColorSpace::Srgb);
        color.flags = IS_LEGACY_SRGB;
        color
    } else {
        let a = from.convert(ColorSpace::Oklab);
        let b = to.convert(ColorSpace::Oklab);
        interpolate_space(&a, &b, progress, ColorSpace::Oklab)
    }
}

fn interpolate_space(a: &Color, b: &Color, progress: f64, space: ColorSpace) -> Color {
    let t = 1.0 - progress;
    let a_alpha = f64::from(a.alpha.clamp(0.0, 1.0));
    let b_alpha = f64::from(b.alpha.clamp(0.0, 1.0));
    let alpha = (a_alpha * t + b_alpha * progress).clamp(0.0, 1.0);
    let mut components = [0.0f32; 3];
    let pairs = a.components.iter().zip(&b.components);
    for (out, (&from, &to)) in components.iter_mut().zip(pairs) {
        let mixed = f64::from(from) * a_alpha * t + f64::from(to) * b_alpha * progress;
        if alpha > 0.0 {
            *out = (mixed / alpha) as f32;
        }
    }
    Color::from_options(space, components.map(Some), Some(alpha as f32))
}

fn discrete(from: &str, to: &str, progress: f64) -> String {
    let chosen = if progress < 0.5 { from } else { to };
    chosen.trim_ascii().to_owned()
}

fn split_list(input: &str) -> Option<(Vec<&str>, &'static str)> {
    let commas = split_top_level(input, false);
    if commas.len() > 1 {
        return Some((commas, ", "));
    }
    let spaces = split_top_level(input, true);
    (spaces.len() > 1).then_some((spaces, " "))
}

fn split_top_level(input: &str, whitespace: bool) -> Vec<&str> {
    let bytes = input.as_bytes();
    let (mut items, mut start) = (Vec::new(), 0usize);
    let (mut depth, mut quote) = (0i32, 0u8);
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        let is_sep = depth == 0
            && if whitespace {
                b.is_ascii_whitespace()
            } else {
                b == b','
            };
        if !is_sep {
            match b {
                b'"' | b'\'' => quote = b,
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            i += 1;
            continue;
        }
        if whitespace {
            if i > start {
                items.push(input[start..i].trim_ascii());
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            start = i;
            continue;
        }
        items.push(input[start..i].trim_ascii());
        start = i + 1;
        i += 1;
    }
    if start < bytes.len() || !whitespace {
        items.push(input[start..].trim_ascii());
    }
    items
}

#[cfg(test)]
mod tests {
    use super::interpolate;
    use crate::limits::StyleLimits;
    use crate::properties::PropertyId;

    fn at(property: PropertyId, from: &str, to: &str, progress: f64) -> Option<String> {
        interpolate(property, from, to, progress, &StyleLimits::default())
    }

    #[test]
    fn interpolates_lengths_and_percentages() {
        assert_eq!(
            at(PropertyId::Width, "0px", "100px", 0.25).as_deref(),
            Some("25px")
        );
        assert_eq!(
            at(PropertyId::Width, "0px", "100px", 1.5).as_deref(),
            Some("150px")
        );
        assert_eq!(
            at(PropertyId::Width, "0px", "50%", 0.5).as_deref(),
            Some("25%")
        );
    }

    #[test]
    fn clamps_opacity_and_rounds_integers() {
        assert_eq!(at(PropertyId::Opacity, "0", "1", 1.5).as_deref(), Some("1"));
        assert_eq!(at(PropertyId::ZIndex, "0", "5", 0.5).as_deref(), Some("3"));
    }

    #[test]
    fn interpolates_colors() {
        let rgb = at(PropertyId::Color, "rgb(0, 0, 0)", "rgb(255, 255, 255)", 0.5);
        assert_eq!(rgb.as_deref(), Some("rgb(128, 128, 128)"));
        let rgba = at(
            PropertyId::Color,
            "rgba(255, 0, 0, 0)",
            "rgb(0, 0, 255)",
            0.5,
        );
        assert_eq!(rgba.as_deref(), Some("rgba(0, 0, 255, 0.5)"));
    }

    #[test]
    fn visibility_and_discrete_values() {
        let v = at(PropertyId::Visibility, "hidden", "visible", 0.1);
        assert_eq!(v.as_deref(), Some("visible"));
        assert_eq!(
            at(PropertyId::Visibility, "hidden", "visible", 0.0).as_deref(),
            Some("hidden")
        );
        assert_eq!(
            at(PropertyId::Display, "block", "flex", 0.4).as_deref(),
            Some("block")
        );
        assert_eq!(
            at(PropertyId::Display, "block", "flex", 0.5).as_deref(),
            Some("flex")
        );
    }

    #[test]
    fn rejects_animation_properties() {
        assert_eq!(at(PropertyId::AnimationName, "a", "b", 0.5), None);
    }
}
