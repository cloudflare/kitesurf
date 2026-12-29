// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Color expressions: relative colors, alpha(), color-mix() and contrast-color().
use super::convert::{normalize, normalize_hue};
use super::mix::{mix_many, HueMethod, Interpolation, NORMALIZE_WEIGHTS, RESULT_MODERN};
use super::parse::eval_comp;
use super::serialize::write_f32;
use super::{Channel, Color, ColorSpace, SpecifiedColor, IS_LEGACY_SRGB};
use crate::limits::StyleLimits;
use crate::values::calc::EvalContext;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArgKind {
    NumberPct,
    NumberAngle,
    PercentageOnly,
    NumberOnly,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FnKind {
    Rgb,
    Hsl,
    Hwb,
    Lab,
    Lch,
    Oklab,
    Oklch,
    Color(ColorSpace),
    Alpha,
}
/// Per-function metadata: bases and output prefix.
struct FnSpec {
    prefix: &'static str,
    space: Option<ColorSpace>,
    bases: [f32; 3],
}
impl FnSpec {
    const fn new(prefix: &'static str, space: ColorSpace, bases: [f32; 3]) -> Self {
        Self {
            prefix,
            space: Some(space),
            bases,
        }
    }
    /// A row whose space comes from the call (`color()`) or from the origin (`alpha()`).
    const fn free(prefix: &'static str, bases: [f32; 3]) -> Self {
        Self {
            prefix,
            space: None,
            bases,
        }
    }
}
const FN_SPECS: [FnSpec; 9] = [
    FnSpec::new("rgb(", ColorSpace::Srgb, [255.0; 3]),
    FnSpec::new("hsl(", ColorSpace::Hsl, [1.0, 100.0, 100.0]),
    FnSpec::new("hwb(", ColorSpace::Hwb, [1.0, 100.0, 100.0]),
    FnSpec::new("lab(", ColorSpace::Lab, [100.0, 125.0, 125.0]),
    FnSpec::new("lch(", ColorSpace::Lch, [100.0, 150.0, 1.0]),
    FnSpec::new("oklab(", ColorSpace::Oklab, [1.0, 0.4, 0.4]),
    FnSpec::new("oklch(", ColorSpace::Oklch, [1.0, 0.4, 1.0]),
    FnSpec::free("color(", [1.0; 3]),
    FnSpec::free("alpha(", [0.0; 3]),
];
impl FnKind {
    fn index(self) -> usize {
        match self {
            Self::Rgb => 0,
            Self::Hsl => 1,
            Self::Hwb => 2,
            Self::Lab => 3,
            Self::Lch => 4,
            Self::Oklab => 5,
            Self::Oklch => 6,
            Self::Color(_) => 7,
            Self::Alpha => 8,
        }
    }
    fn spec(self) -> &'static FnSpec {
        &FN_SPECS[self.index()]
    }
    pub(crate) fn space(self) -> Option<ColorSpace> {
        match self {
            Self::Color(space) => Some(space),
            other => other.spec().space,
        }
    }
    pub(crate) fn comp_kind(self, index: usize) -> ArgKind {
        // `parse_predefined` limits `color()` to rgb/xyz spaces, so only the
        // function's own space can place a hue channel at `index`.
        if self.space().and_then(ColorSpace::hue_index) == Some(index) {
            ArgKind::NumberAngle
        } else {
            ArgKind::NumberPct
        }
    }
    pub(crate) fn kw_none_zero(self) -> bool {
        matches!(self, Self::Lch | Self::Oklch | Self::Color(_))
    }
}
#[cfg(test)]
mod fn_spec_tests {
    use super::*;
    #[test]
    fn fn_spec_rows_follow_kind_order() {
        let kinds = [
            FnKind::Rgb,
            FnKind::Hsl,
            FnKind::Hwb,
            FnKind::Lab,
            FnKind::Lch,
            FnKind::Oklab,
            FnKind::Oklch,
            FnKind::Color(ColorSpace::Srgb),
            FnKind::Alpha,
        ];
        let prefixes = [
            "rgb(", "hsl(", "hwb(", "lab(", "lch(", "oklab(", "oklch(", "color(", "alpha(",
        ];
        for (index, (kind, prefix)) in kinds.into_iter().zip(prefixes).enumerate() {
            assert_eq!(kind.index(), index);
            assert_eq!(kind.spec().prefix, prefix);
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Val {
    Number(f32),
    Percentage(f32),
    Angle(f32),
}
impl Val {
    pub(crate) fn to_number(self, basis: f32) -> f32 {
        match self {
            Self::Number(v) | Self::Angle(v) => v,
            Self::Percentage(p) => p * basis,
        }
    }
    pub(crate) fn degrees(self) -> Option<f32> {
        match self {
            Self::Number(v) | Self::Angle(v) => Some(v),
            Self::Percentage(_) => None,
        }
    }
}
#[derive(Clone, Debug)]
pub(crate) enum Comp {
    None,
    Number(f32),
    Percentage(f32),
    Angle(f32),
    Keyword(Channel),
    Calc(String),
    AlphaOmitted,
}
#[derive(Clone, Debug)]
pub(crate) struct FunctionExpr {
    pub kind: FnKind,
    pub origin: SpecifiedColor,
    pub comps: [Comp; 3],
    pub alpha: Comp,
}
#[derive(Clone, Debug)]
pub(crate) struct MixItemExpr {
    pub color: SpecifiedColor,
    pub pct: Option<f32>,
}
#[derive(Clone, Debug)]
pub(crate) struct MixExpr {
    pub interp: Interpolation,
    pub items: Vec<MixItemExpr>,
}
#[derive(Clone, Debug)]
pub(crate) enum ExprKind {
    Function(Box<FunctionExpr>),
    Mix(Box<MixExpr>),
    Contrast(Box<SpecifiedColor>),
}
#[derive(Clone, Debug)]
pub struct ColorExpr {
    pub(crate) kind: ExprKind,
}
/// Share of each omitted percentage; zero when the specified ones already reach 100%.
pub(crate) fn omitted_weight(items: &[MixItemExpr]) -> f32 {
    let (mut specified, mut omitted) = (0.0, 0);
    for item in items {
        specified += item.pct.unwrap_or(0.0);
        omitted += usize::from(item.pct.is_none());
    }
    if omitted > 0 {
        ((1.0 - specified) / omitted as f32).max(0.0)
    } else {
        0.0
    }
}
fn hue(h: f32) -> f32 {
    if h.is_finite() {
        normalize_hue(h)
    } else {
        h
    }
}
fn clamp_floor(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}
fn map_val(v: Option<Val>, basis: f32) -> Option<f32> {
    v.map(|v| v.to_number(basis))
}
pub(crate) fn channel_color(kind: FnKind, origin: Color) -> Color {
    let Some(space) = kind.space() else {
        return origin;
    };
    let mut color = origin.convert(space);
    if matches!(kind, FnKind::Color(_)) {
        color.flags &= !IS_LEGACY_SRGB;
    }
    if kind != FnKind::Rgb {
        return color;
    }
    let scaled = [color.c0(), color.c1(), color.c2()].map(|v| v.map(|v| v * 255.0));
    Color::from_options(ColorSpace::Srgb, scaled, color.alpha_opt())
}
fn basis_color(kind: FnKind, basis: [f32; 3], vals: [Option<Val>; 3], alpha: Option<f32>) -> Color {
    let mut comps = [
        map_val(vals[0], basis[0]),
        map_val(vals[1], basis[1]),
        map_val(vals[2], basis[2]),
    ];
    if let Some(i) = kind.space().and_then(ColorSpace::hue_index) {
        comps[i] = vals[i].map(|v| hue(v.degrees().unwrap_or(0.0)));
    }
    let space = kind.space().unwrap_or(ColorSpace::Srgb);
    Color::from_options(space, comps, alpha)
}
pub(crate) fn compute_function(
    kind: FnKind,
    origin: Option<Color>,
    comps: &[Comp; 3],
    alpha: &Comp,
    eval: &EvalContext,
    limits: &StyleLimits,
) -> Option<Color> {
    let has_origin = origin.is_some();
    let channel_color = origin.map(|color| channel_color(kind, color));
    let channels =
        |ch: Channel| -> Option<Option<f32>> { channel_color.as_ref()?.get_channel(ch).ok() };
    let kw_zero = kind.kw_none_zero();
    let mut vals = [None; 3];
    for i in 0..3 {
        vals[i] = eval_comp(
            &comps[i],
            kind.comp_kind(i),
            &channels,
            kw_zero,
            eval,
            limits,
        )?;
    }
    let av = if matches!(alpha, Comp::AlphaOmitted) {
        origin.map_or(Some(Val::Number(1.0)), |o| o.alpha_opt().map(Val::Number))
    } else {
        eval_comp(alpha, ArgKind::NumberPct, &channels, kw_zero, eval, limits)?
    };
    let alpha = av.map(|v| normalize(v.to_number(1.0)).clamp(0.0, 1.0));
    let spec = kind.spec();
    Some(match kind {
        FnKind::Rgb => rgb_function(vals, has_origin, alpha),
        FnKind::Hsl | FnKind::Hwb => hsl_hwb_function(kind, spec, vals, has_origin, alpha),
        FnKind::Alpha => origin?.with_alpha(alpha),
        _ => basis_color(kind, spec.bases, vals, alpha),
    })
}
/// Legacy `rgb()`: 0-255 channels, rounded to 8 bits unless the origin supplies them.
fn rgb_function(vals: [Option<Val>; 3], has_origin: bool, alpha: Option<f32>) -> Color {
    let scale = |v: Val| {
        let n = v.to_number(255.0);
        if has_origin {
            n / 255.0
        } else {
            f32::from(clamp_floor(n)) / 255.0
        }
    };
    let comps = vals.map(|v| v.map(scale));
    let mut color = Color::from_options(ColorSpace::Srgb, comps, alpha);
    color.flags |= if has_origin { 0 } else { IS_LEGACY_SRGB };
    color
}
/// Legacy `hsl()`/`hwb()`: percentage channels, `hsl()` clamps s and l to 0..100.
fn hsl_hwb_function(
    kind: FnKind,
    spec: &FnSpec,
    vals: [Option<Val>; 3],
    has_origin: bool,
    alpha: Option<f32>,
) -> Color {
    let clamp = kind == FnKind::Hsl && !has_origin;
    let pct = |v: Option<Val>, basis: f32| {
        map_val(v, basis).map(|n| if clamp { n.clamp(0.0, 100.0) } else { n })
    };
    // ArgKind::NumberAngle rejects percentages, so degrees() matches to_number(1.0).
    let h = vals[0].map(|v| hue(v.degrees().unwrap_or(0.0)));
    let (s, l) = (pct(vals[1], spec.bases[1]), pct(vals[2], spec.bases[2]));
    let legacy = !has_origin && h.is_some() && s.is_some() && l.is_some() && alpha.is_some();
    let space = if kind == FnKind::Hsl {
        ColorSpace::Hsl
    } else {
        ColorSpace::Hwb
    };
    let mut color = Color::from_options(space, [h, s, l], alpha);
    color.flags |= if legacy { IS_LEGACY_SRGB } else { 0 };
    color
}
pub(crate) fn resolve_contrast(bg: &Color) -> Color {
    fn comp(c: f32) -> f32 {
        if c <= 0.04045 {
            c / 12.92
        } else {
            (((c + 0.055) / 1.055) as f64).powf(2.4) as f32
        }
    }
    let lum = |c: &Color| {
        0.2126 * comp(c.components[0])
            + 0.7152 * comp(c.components[1])
            + 0.0722 * comp(c.components[2])
            + 0.05
    };
    let ratio = |a: Color, b: Color| {
        let (la, lb) = (lum(&a), lum(&b));
        if la > lb {
            la / lb
        } else {
            lb / la
        }
    };
    let bg = bg.into_srgb_legacy();
    let black = ratio(bg, Color::BLACK);
    let white = ratio(bg, Color::WHITE);
    if black > white {
        Color::BLACK
    } else {
        Color::WHITE
    }
}
impl ColorExpr {
    /// True when resolving the expression observes `currentcolor`.
    pub(crate) fn uses_current_color(&self) -> bool {
        match &self.kind {
            ExprKind::Function(f) => f.origin.uses_current_color(),
            ExprKind::Mix(m) => m.items.iter().any(|item| item.color.uses_current_color()),
            ExprKind::Contrast(inner) => inner.uses_current_color(),
        }
    }
    pub(crate) fn resolve(
        &self,
        current: Color,
        system: &dyn Fn(&str) -> Color,
        eval: &EvalContext,
        limits: &StyleLimits,
    ) -> Color {
        match &self.kind {
            ExprKind::Function(f) => {
                let origin = f.origin.resolve(current, system, eval, limits);
                let mut color =
                    compute_function(f.kind, Some(origin), &f.comps, &f.alpha, eval, limits)
                        .unwrap_or(Color::TRANSPARENT_BLACK);
                color.zero_non_finite_hue();
                color
            }
            ExprKind::Mix(m) => {
                let fill = omitted_weight(&m.items);
                let items: Vec<(Color, f32)> = m
                    .items
                    .iter()
                    .map(|it| {
                        (
                            it.color.resolve(current, system, eval, limits),
                            it.pct.unwrap_or(fill),
                        )
                    })
                    .collect();
                mix_many(m.interp, &items, NORMALIZE_WEIGHTS | RESULT_MODERN)
            }
            ExprKind::Contrast(inner) => {
                resolve_contrast(&inner.resolve(current, system, eval, limits))
            }
        }
    }
    pub(crate) fn write(&self, out: &mut String) {
        match &self.kind {
            ExprKind::Function(f) => write_function(f, out),
            ExprKind::Mix(m) => write_mix(m, out),
            ExprKind::Contrast(inner) => {
                out.push_str("contrast-color(");
                inner.write(out);
                out.push(')');
            }
        }
    }
}
fn write_comp(comp: &Comp, out: &mut String) {
    match comp {
        Comp::None => out.push_str("none"),
        Comp::Number(v) => write_f32(out, *v),
        Comp::Percentage(p) => {
            write_f32(out, *p * 100.0);
            out.push('%');
        }
        Comp::Angle(d) => {
            write_f32(out, *d);
            out.push_str("deg");
        }
        Comp::Keyword(ch) => out.push_str(ch.name()),
        Comp::Calc(text) => out.push_str(text),
        Comp::AlphaOmitted => {}
    }
}
fn write_function(f: &FunctionExpr, out: &mut String) {
    out.push_str(f.kind.spec().prefix);
    out.push_str("from ");
    f.origin.write(out);
    if f.kind != FnKind::Alpha {
        out.push(' ');
    }
    if let FnKind::Color(space) = f.kind {
        out.push_str(space.name());
        out.push(' ');
    }
    if f.kind != FnKind::Alpha {
        write_comp(&f.comps[0], out);
        out.push(' ');
        write_comp(&f.comps[1], out);
        out.push(' ');
        write_comp(&f.comps[2], out);
    }
    if !matches!(f.alpha, Comp::AlphaOmitted) {
        out.push_str(" / ");
        write_comp(&f.alpha, out);
    }
    out.push(')');
}
fn write_mix(m: &MixExpr, out: &mut String) {
    out.push_str("color-mix(");
    if !m.interp.is_default() {
        out.push_str("in ");
        out.push_str(m.interp.space.name());
        if m.interp.hue != HueMethod::Shorter {
            out.push(' ');
            out.push_str(m.interp.hue.name());
            out.push_str(" hue");
        }
        out.push_str(", ");
    }
    let uniform = 1.0 / m.items.len() as f32;
    let omit_all = m
        .items
        .iter()
        .all(|it| matches!(it.pct, Some(p) if p == uniform));
    for (i, item) in m.items.iter().enumerate() {
        if i != 0 {
            out.push_str(", ");
        }
        item.color.write(out);
        if omit_all {
            continue;
        }
        if let Some(p) = item.pct {
            out.push(' ');
            write_f32(out, p * 100.0);
            out.push('%');
        }
    }
    out.push(')');
}
