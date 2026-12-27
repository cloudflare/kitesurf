// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! CSS Color 4/5: parsing, conversion, mixing, and serialization.
mod convert;
mod expr;
mod mix;
mod parse;
pub(crate) mod serialize;
#[cfg(test)]
mod tests;
use crate::limits::StyleLimits;
use crate::values::calc::EvalContext;
use std::hash::{Hash, Hasher};
pub use expr::ColorExpr;
pub use parse::parse_specified_color;
pub(crate) const C0_NONE: u8 = 1;
pub(crate) const C1_NONE: u8 = 2;
pub(crate) const C2_NONE: u8 = 4;
pub(crate) const ALPHA_NONE: u8 = 8;
pub(crate) const NONE_FLAGS: u8 = 15;
pub(crate) const IS_LEGACY_SRGB: u8 = 16;
pub(crate) const MAX_COLOR_DEPTH: u8 = 32;
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ColorSpace {
    Srgb,
    Hsl,
    Hwb,
    Lab,
    Lch,
    Oklab,
    Oklch,
    SrgbLinear,
    DisplayP3,
    DisplayP3Linear,
    A98Rgb,
    ProphotoRgb,
    Rec2020,
    XyzD50,
    XyzD65,
}
const SPACE_NAMES: &str = "srgb hsl hwb lab lch oklab oklch srgb-linear display-p3 display-p3-linear a98-rgb prophoto-rgb rec2020 xyz-d50 xyz-d65";
impl ColorSpace {
    pub(crate) fn is_polar(self) -> bool {
        matches!(self, Self::Hsl | Self::Hwb | Self::Lch | Self::Oklch)
    }
    pub(crate) fn hue_index(self) -> Option<usize> {
        match self {
            Self::Hsl | Self::Hwb => Some(0),
            Self::Lch | Self::Oklch => Some(2),
            _ => None,
        }
    }
    pub(crate) fn is_rgb_or_xyz_like(self) -> bool {
        !matches!(
            self,
            Self::Hsl | Self::Hwb | Self::Lab | Self::Lch | Self::Oklab | Self::Oklch
        )
    }
    pub(crate) fn is_d50(self) -> bool {
        matches!(
            self,
            Self::Lab | Self::Lch | Self::ProphotoRgb | Self::XyzD50
        )
    }
    pub(crate) fn name(self) -> &'static str {
        SPACE_NAMES
            .split_ascii_whitespace()
            .nth(self as usize)
            .unwrap_or("")
    }
    pub(crate) fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "srgb" => Self::Srgb,
            "hsl" => Self::Hsl,
            "hwb" => Self::Hwb,
            "lab" => Self::Lab,
            "lch" => Self::Lch,
            "oklab" => Self::Oklab,
            "oklch" => Self::Oklch,
            "srgb-linear" => Self::SrgbLinear,
            "display-p3" => Self::DisplayP3,
            "display-p3-linear" => Self::DisplayP3Linear,
            "a98-rgb" => Self::A98Rgb,
            "prophoto-rgb" => Self::ProphotoRgb,
            "rec2020" => Self::Rec2020,
            "xyz-d50" => Self::XyzD50,
            "xyz-d65" | "xyz" => Self::XyzD65,
            _ => return None,
        })
    }
    pub(crate) fn parse_predefined(s: &str) -> Option<Self> {
        let space = Self::parse(s)?;
        space.is_rgb_or_xyz_like().then_some(space)
    }
}
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Alpha,
    A,
    B,
    C,
    G,
    H,
    L,
    R,
    S,
    W,
    X,
    Y,
    Z,
}
const CHANNEL_NAMES: &str = "alpha a b c g h l r s w x y z";
impl Channel {
    pub(crate) const fn bit(self) -> u16 {
        1u16 << (self as u8)
    }
    pub(crate) fn from_ident(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "alpha" => Self::Alpha,
            "a" => Self::A,
            "b" => Self::B,
            "c" => Self::C,
            "g" => Self::G,
            "h" => Self::H,
            "l" => Self::L,
            "r" => Self::R,
            "s" => Self::S,
            "w" => Self::W,
            "x" => Self::X,
            "y" => Self::Y,
            "z" => Self::Z,
            _ => return None,
        })
    }
    pub(crate) fn name(self) -> &'static str {
        CHANNEL_NAMES
            .split_ascii_whitespace()
            .nth(self as usize)
            .unwrap_or("")
    }
}
fn space_channels(space: ColorSpace) -> [Channel; 3] {
    match space {
        ColorSpace::Hsl => [Channel::H, Channel::S, Channel::L],
        ColorSpace::Hwb => [Channel::H, Channel::W, Channel::B],
        ColorSpace::Lab | ColorSpace::Oklab => [Channel::L, Channel::A, Channel::B],
        ColorSpace::Lch | ColorSpace::Oklch => [Channel::L, Channel::C, Channel::H],
        ColorSpace::XyzD50 | ColorSpace::XyzD65 => [Channel::X, Channel::Y, Channel::Z],
        _ => [Channel::R, Channel::G, Channel::B],
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Color {
    pub components: [f32; 3],
    pub alpha: f32,
    pub space: ColorSpace,
    pub flags: u8,
}
fn canon_bits(v: f32) -> u32 {
    if v == 0.0 {
        0
    } else if v.is_nan() {
        f32::NAN.to_bits()
    } else {
        v.to_bits()
    }
}
impl PartialEq for Color {
    fn eq(&self, other: &Self) -> bool {
        self.space == other.space
            && self.flags == other.flags
            && self.canonical() == other.canonical()
    }
}
impl Eq for Color {}
impl Hash for Color {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.space.hash(state);
        self.flags.hash(state);
        for bits in self.canonical() {
            bits.hash(state);
        }
    }
}
impl Color {
    const fn legacy(components: [f32; 3], alpha: f32) -> Self {
        Self {
            components,
            alpha,
            space: ColorSpace::Srgb,
            flags: IS_LEGACY_SRGB,
        }
    }
    pub const TRANSPARENT_BLACK: Self = Self::legacy([0.0; 3], 0.0);
    pub const BLACK: Self = Self::legacy([0.0; 3], 1.0);
    pub const WHITE: Self = Self::legacy([1.0; 3], 1.0);
    fn canonical(&self) -> [u32; 4] {
        let mut out = [0u32; 4];
        out[..3].copy_from_slice(&self.components.map(canon_bits));
        out[3] = canon_bits(self.alpha);
        out
    }
    pub(crate) fn from_options(space: ColorSpace, c: [Option<f32>; 3], alpha: Option<f32>) -> Self {
        let mut flags = 0u8;
        let mut components = [0.0f32; 3];
        for (i, value) in c.into_iter().enumerate() {
            components[i] = value.unwrap_or(0.0);
            flags |= if value.is_none() { 1 << i } else { 0 };
        }
        let alpha_value = alpha.unwrap_or(0.0);
        flags |= if alpha.is_none() { ALPHA_NONE } else { 0 };
        let max_l = match space {
            ColorSpace::Lab | ColorSpace::Lch => Some(100.0),
            ColorSpace::Oklab | ColorSpace::Oklch => Some(1.0),
            _ => None,
        };
        components[0] = max_l.map_or(components[0], |m| {
            crate::ascii::clamp_f32(components[0], 0.0, m)
        });
        let polar = matches!(space, ColorSpace::Lch | ColorSpace::Oklch);
        components[1] = if polar {
            components[1].max(0.0)
        } else {
            components[1]
        };
        Self {
            components,
            alpha: alpha_value.clamp(0.0, 1.0),
            space,
            flags,
        }
    }
    pub(crate) fn srgb_legacy(r: u8, g: u8, b: u8, alpha: f32) -> Self {
        let components = [r, g, b].map(|v| f32::from(v) / 255.0);
        Self {
            components,
            alpha: alpha.clamp(0.0, 1.0),
            space: ColorSpace::Srgb,
            flags: IS_LEGACY_SRGB,
        }
    }
    pub(crate) fn from_rgba8(rgba: [u8; 4]) -> Self {
        let [r, g, b, a] = rgba;
        Self::srgb_legacy(r, g, b, f32::from(a) / 255.0)
    }
    pub(crate) fn serializes_as_legacy(&self) -> bool {
        self.flags & IS_LEGACY_SRGB != 0 && !self.has_none()
    }
    pub fn convert(self, space: ColorSpace) -> Self {
        convert::convert(self, space)
    }
    pub fn to_rgba8(self) -> [u8; 4] {
        let c = self.convert(ColorSpace::Srgb);
        let to_u8 = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
        let [r, g, b] = c.components;
        [to_u8(r), to_u8(g), to_u8(b), to_u8(c.alpha)]
    }
    pub fn write(&self, out: &mut String) {
        serialize::write_color(self, out);
    }
    pub(crate) fn is_legacy_syntax(&self) -> bool {
        let hsl = matches!(self.space, ColorSpace::Hsl | ColorSpace::Hwb);
        hsl || (self.space == ColorSpace::Srgb && self.flags & IS_LEGACY_SRGB != 0)
    }
    pub(crate) fn has_none(&self) -> bool {
        self.flags & NONE_FLAGS != 0
    }
    pub(crate) fn c0(&self) -> Option<f32> {
        (self.flags & C0_NONE == 0).then_some(self.components[0])
    }
    pub(crate) fn c1(&self) -> Option<f32> {
        (self.flags & C1_NONE == 0).then_some(self.components[1])
    }
    pub(crate) fn c2(&self) -> Option<f32> {
        (self.flags & C2_NONE == 0).then_some(self.components[2])
    }
    pub(crate) fn alpha_opt(&self) -> Option<f32> {
        (self.flags & ALPHA_NONE == 0).then_some(self.alpha)
    }
    pub(crate) fn with_alpha(&self, alpha: Option<f32>) -> Self {
        let mut result = *self;
        result.alpha = alpha.unwrap_or(0.0);
        result.flags |= if alpha.is_none() { ALPHA_NONE } else { 0 };
        result.flags &= !IS_LEGACY_SRGB;
        result
    }
    pub(crate) fn into_srgb_legacy(self) -> Self {
        let mut result = if self.space != ColorSpace::Srgb {
            self.convert(ColorSpace::Srgb)
        } else {
            self
        };
        result.flags = IS_LEGACY_SRGB;
        result
    }
    pub(crate) fn zero_non_finite_hue(&mut self) {
        let index = self.space.hue_index();
        let Some(i) = index else {
            return;
        };
        self.components[i] = if self.components[i].is_finite() {
            self.components[i]
        } else {
            0.0
        };
    }
    pub(crate) fn adjust_computed(mut self) -> Self {
        let normalize_l = matches!(
            self.space,
            ColorSpace::Lab | ColorSpace::Oklab | ColorSpace::Lch | ColorSpace::Oklch
        );
        let first = convert::normalize(self.components[0]);
        self.components[0] = if normalize_l {
            first
        } else {
            self.components[0]
        };
        let normalize_rgb = !self.is_legacy_syntax() && self.space.is_rgb_or_xyz_like();
        let mapped = self.components.map(convert::normalize);
        self.components = if normalize_rgb {
            mapped
        } else {
            self.components
        };
        self.alpha = convert::normalize(self.alpha);
        self.zero_non_finite_hue();
        self
    }
    pub(crate) fn get_channel(&self, ch: Channel) -> Result<Option<f32>, ()> {
        if ch == Channel::Alpha {
            return Ok(self.alpha_opt());
        }
        let list = space_channels(self.space);
        let index = list.iter().position(|&c| c == ch).ok_or(())?;
        let value = [self.c0(), self.c1(), self.c2()][index];
        let legacy = self.space == ColorSpace::Srgb && self.flags & IS_LEGACY_SRGB != 0;
        let scale = if legacy { 255.0 } else { 1.0 };
        Ok(value.map(|v| v * scale))
    }
}
#[derive(Clone, Debug)]
pub enum SpecifiedColor {
    Absolute(Color),
    CurrentColor,
    System(&'static str),
    Expr(Box<ColorExpr>),
}
impl SpecifiedColor {
    pub(crate) fn as_absolute(&self) -> Option<Color> {
        match self {
            Self::Absolute(color) => Some(*color),
            _ => None,
        }
    }
    pub fn resolve(
        &self,
        current: Color,
        system: &dyn Fn(&str) -> Color,
        eval: &EvalContext,
        limits: &StyleLimits,
    ) -> Color {
        match self {
            Self::Absolute(color) => *color,
            Self::CurrentColor => current,
            Self::System(name) => system(name),
            Self::Expr(expr) => expr.resolve(current, system, eval, limits),
        }
    }
    pub fn write(&self, out: &mut String) {
        match self {
            Self::Absolute(color) => color.write(out),
            Self::CurrentColor => out.push_str("currentcolor"),
            Self::System(name) => out.push_str(name),
            Self::Expr(expr) => expr.write(out),
        }
    }
}
/// A parsed CSS color value, kept as an 8-bit sRGB compatibility view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorValue {
    Rgba([u8; 4]),
    CurrentColor,
    SystemColor(&'static str),
}
pub fn parse_color(input: &str, dark_mode: bool) -> Option<ColorValue> {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    match parse_specified_color(input, dark_mode, &eval, &limits)? {
        SpecifiedColor::Absolute(color) => Some(ColorValue::Rgba(color.to_rgba8())),
        SpecifiedColor::CurrentColor => Some(ColorValue::CurrentColor),
        SpecifiedColor::System(name) => Some(ColorValue::SystemColor(name)),
        SpecifiedColor::Expr(expr) => {
            let resolved = expr.resolve(Color::BLACK, &|_| Color::BLACK, &eval, &limits);
            Some(ColorValue::Rgba(resolved.to_rgba8()))
        }
    }
}
