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
impl FnKind {
    pub(crate) fn comp_kind(self, index: usize) -> ArgKind {
        match (self, index) {
            (Self::Hsl | Self::Hwb, 0) | (Self::Lch | Self::Oklch, 2) => ArgKind::NumberAngle,
            _ => ArgKind::NumberPct,
        }
    }
    pub(crate) fn kw_none_zero(self) -> bool {
        matches!(self, Self::Lch | Self::Oklch | Self::Color(_))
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
pub(crate) fn omitted_weight(items: &[MixItemExpr]) -> Option<f32> {
    let (mut specified, mut omitted) = (0.0, 0);
    for item in items {
        specified += item.pct.unwrap_or(0.0);
        omitted += usize::from(item.pct.is_none());
    }
    Some(if omitted > 0 {
        (1.0 - specified) / omitted as f32
    } else {
        0.0
    })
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
    match kind {
        FnKind::Rgb => {
            let origin = origin.convert(ColorSpace::Srgb);
            let comps = [
                origin.c0().map(|v| v * 255.0),
                origin.c1().map(|v| v * 255.0),
                origin.c2().map(|v| v * 255.0),
            ];
            Color::from_options(ColorSpace::Srgb, comps, origin.alpha_opt())
        }
        FnKind::Hsl => origin.convert(ColorSpace::Hsl),
        FnKind::Hwb => origin.convert(ColorSpace::Hwb),
        FnKind::Lab => origin.convert(ColorSpace::Lab),
        FnKind::Lch => origin.convert(ColorSpace::Lch),
        FnKind::Oklab => origin.convert(ColorSpace::Oklab),
        FnKind::Oklch => origin.convert(ColorSpace::Oklch),
        FnKind::Color(space) => {
            let mut color = origin.convert(space);
            color.flags &= !IS_LEGACY_SRGB;
            color
        }
        FnKind::Alpha => origin,
    }
}
fn basis_color(
    space: ColorSpace,
    vals: [Option<Val>; 3],
    basis: [f32; 3],
    hue_at: Option<usize>,
    alpha: Option<f32>,
) -> Color {
    let mut comps = [
        map_val(vals[0], basis[0]),
        map_val(vals[1], basis[1]),
        map_val(vals[2], basis[2]),
    ];
    if let Some(i) = hue_at {
        comps[i] = vals[i].map(|v| hue(v.degrees().unwrap_or(0.0)));
    }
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
    let v0 = eval_comp(
        &comps[0],
        kind.comp_kind(0),
        &channels,
        kw_zero,
        eval,
        limits,
    )?;
    let v1 = eval_comp(
        &comps[1],
        kind.comp_kind(1),
        &channels,
        kw_zero,
        eval,
        limits,
    )?;
    let v2 = eval_comp(
        &comps[2],
        kind.comp_kind(2),
        &channels,
        kw_zero,
        eval,
        limits,
    )?;
    let av = if matches!(alpha, Comp::AlphaOmitted) {
        origin.map_or(Some(Val::Number(1.0)), |o| o.alpha_opt().map(Val::Number))
    } else {
        eval_comp(alpha, ArgKind::NumberPct, &channels, kw_zero, eval, limits)?
    };
    let alpha = av.map(|v| normalize(v.to_number(1.0)).clamp(0.0, 1.0));
    let vals = [v0, v1, v2];
    Some(match kind {
        FnKind::Rgb if has_origin => {
            let comps = [
                map_val(v0, 255.0).map(|v| v / 255.0),
                map_val(v1, 255.0).map(|v| v / 255.0),
                map_val(v2, 255.0).map(|v| v / 255.0),
            ];
            Color::from_options(ColorSpace::Srgb, comps, alpha)
        }
        FnKind::Rgb => {
            let map =
                |v: Option<Val>| v.map(|v| f32::from(clamp_floor(v.to_number(255.0))) / 255.0);
            let mut color =
                Color::from_options(ColorSpace::Srgb, [map(v0), map(v1), map(v2)], alpha);
            color.flags |= IS_LEGACY_SRGB;
            color
        }
        FnKind::Hsl => {
            let no_origin = !has_origin;
            let h = map_val(v0, 1.0).map(hue);
            let clamp = |v: Option<Val>| {
                map_val(v, 100.0).map(|n| if no_origin { n.clamp(0.0, 100.0) } else { n })
            };
            let (s, l) = (clamp(v1), clamp(v2));
            let use_rgb = no_origin && h.is_some() && s.is_some() && l.is_some() && alpha.is_some();
            let mut color = Color::from_options(ColorSpace::Hsl, [h, s, l], alpha);
            color.flags |= if use_rgb { IS_LEGACY_SRGB } else { 0 };
            color
        }
        FnKind::Hwb => {
            let no_origin = !has_origin;
            let h = v0.map(|v| hue(v.degrees().unwrap_or(0.0)));
            let w = map_val(v1, 100.0);
            let b = map_val(v2, 100.0);
            let use_rgb = no_origin && h.is_some() && w.is_some() && b.is_some() && alpha.is_some();
            let mut color = Color::from_options(ColorSpace::Hwb, [h, w, b], alpha);
            color.flags |= if use_rgb { IS_LEGACY_SRGB } else { 0 };
            color
        }
        FnKind::Lab => basis_color(ColorSpace::Lab, vals, [100.0, 125.0, 125.0], None, alpha),
        FnKind::Lch => basis_color(ColorSpace::Lch, vals, [100.0, 150.0, 1.0], Some(2), alpha),
        FnKind::Oklab => basis_color(ColorSpace::Oklab, vals, [1.0, 0.4, 0.4], None, alpha),
        FnKind::Oklch => basis_color(ColorSpace::Oklch, vals, [1.0, 0.4, 1.0], Some(2), alpha),
        FnKind::Color(space) => basis_color(space, vals, [1.0, 1.0, 1.0], None, alpha),
        FnKind::Alpha => origin?.with_alpha(alpha),
    })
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
    let black = ratio(bg.into_srgb_legacy(), Color::BLACK);
    let white = ratio(bg.into_srgb_legacy(), Color::WHITE);
    if black > white {
        Color::BLACK
    } else {
        Color::WHITE
    }
}
impl ColorExpr {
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
                let fill = omitted_weight(&m.items).unwrap_or(0.0);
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
    let prefix = match f.kind {
        FnKind::Rgb => "rgb(",
        FnKind::Hsl => "hsl(",
        FnKind::Hwb => "hwb(",
        FnKind::Lab => "lab(",
        FnKind::Lch => "lch(",
        FnKind::Oklab => "oklab(",
        FnKind::Oklch => "oklch(",
        FnKind::Color(_) => "color(",
        FnKind::Alpha => "alpha(",
    };
    out.push_str(prefix);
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
