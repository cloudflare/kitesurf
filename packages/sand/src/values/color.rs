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
use crate::ascii::{clamp_f32, eq_ci};
use crate::computed::StylePool;
use crate::limits::StyleLimits;
use crate::values::calc::EvalContext;
use std::hash::{Hash, Hasher};
pub use expr::ColorExpr;
pub use parse::parse_specified_color;
pub(crate) use parse::parse_specified_color_at_depth;
pub(crate) const C0_NONE: u8 = 1;
pub(crate) const C1_NONE: u8 = 2;
pub(crate) const C2_NONE: u8 = 4;
pub(crate) const ALPHA_NONE: u8 = 8;
pub(crate) const NONE_FLAGS: u8 = 15;
pub(crate) const IS_LEGACY_SRGB: u8 = 16;
pub(crate) const MAX_COLOR_DEPTH: u8 = 128;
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
const RGB_CHANNELS: [Channel; 3] = [Channel::R, Channel::G, Channel::B];
const HSL_CHANNELS: [Channel; 3] = [Channel::H, Channel::S, Channel::L];
const HWB_CHANNELS: [Channel; 3] = [Channel::H, Channel::W, Channel::B];
const LAB_CHANNELS: [Channel; 3] = [Channel::L, Channel::A, Channel::B];
const LCH_CHANNELS: [Channel; 3] = [Channel::L, Channel::C, Channel::H];
const XYZ_CHANNELS: [Channel; 3] = [Channel::X, Channel::Y, Channel::Z];
/// Family tag for the rules shared by several color spaces.
#[derive(Clone, Copy)]
enum Shape {
    Rgb,
    Xyz,
    Lab,
    Lch,
    Hsl,
    Hwb,
}
/// Shape of one color space: one row per `ColorSpace`, indexed by `ColorSpace as usize`.
#[derive(Clone, Copy)]
pub(crate) struct SpaceMeta {
    space: ColorSpace,
    name: &'static str,
    channels: [Channel; 3],
    hue: Option<u8>,
    shape: Shape,
    d50: bool,
    l_range: Option<f32>,
}
impl SpaceMeta {
    /// Row for an RGB space: R, G, B channels, no hue slot, valid in `color()`.
    const fn rgb(space: ColorSpace, name: &'static str) -> Self {
        Self::new(space, name, RGB_CHANNELS, None, Shape::Rgb)
    }
    const fn new(
        space: ColorSpace,
        name: &'static str,
        channels: [Channel; 3],
        hue: Option<u8>,
        shape: Shape,
    ) -> Self {
        Self {
            space,
            name,
            channels,
            hue,
            shape,
            d50: false,
            l_range: None,
        }
    }
    const fn d50(mut self) -> Self {
        self.d50 = true;
        self
    }
    const fn l_range(mut self, max: f32) -> Self {
        self.l_range = Some(max);
        self
    }
}
const SPACE_META: [SpaceMeta; 15] = [
    SpaceMeta::rgb(ColorSpace::Srgb, "srgb"),
    SpaceMeta::new(ColorSpace::Hsl, "hsl", HSL_CHANNELS, Some(0), Shape::Hsl),
    SpaceMeta::new(ColorSpace::Hwb, "hwb", HWB_CHANNELS, Some(0), Shape::Hwb),
    SpaceMeta::new(ColorSpace::Lab, "lab", LAB_CHANNELS, None, Shape::Lab)
        .d50()
        .l_range(100.0),
    SpaceMeta::new(ColorSpace::Lch, "lch", LCH_CHANNELS, Some(2), Shape::Lch)
        .d50()
        .l_range(100.0),
    SpaceMeta::new(ColorSpace::Oklab, "oklab", LAB_CHANNELS, None, Shape::Lab).l_range(1.0),
    SpaceMeta::new(
        ColorSpace::Oklch,
        "oklch",
        LCH_CHANNELS,
        Some(2),
        Shape::Lch,
    )
    .l_range(1.0),
    SpaceMeta::rgb(ColorSpace::SrgbLinear, "srgb-linear"),
    SpaceMeta::rgb(ColorSpace::DisplayP3, "display-p3"),
    SpaceMeta::rgb(ColorSpace::DisplayP3Linear, "display-p3-linear"),
    SpaceMeta::rgb(ColorSpace::A98Rgb, "a98-rgb"),
    SpaceMeta::rgb(ColorSpace::ProphotoRgb, "prophoto-rgb").d50(),
    SpaceMeta::rgb(ColorSpace::Rec2020, "rec2020"),
    SpaceMeta::new(
        ColorSpace::XyzD50,
        "xyz-d50",
        XYZ_CHANNELS,
        None,
        Shape::Xyz,
    )
    .d50(),
    SpaceMeta::new(
        ColorSpace::XyzD65,
        "xyz-d65",
        XYZ_CHANNELS,
        None,
        Shape::Xyz,
    ),
];
impl ColorSpace {
    fn meta(self) -> &'static SpaceMeta {
        &SPACE_META[self as usize]
    }
    pub(crate) fn is_polar(self) -> bool {
        self.meta().hue.is_some()
    }
    pub(crate) fn hue_index(self) -> Option<usize> {
        self.meta().hue.map(usize::from)
    }
    pub(crate) fn channels(self) -> [Channel; 3] {
        self.meta().channels
    }
    pub(crate) fn channel_mask(self) -> u16 {
        self.channels()
            .into_iter()
            .fold(Channel::Alpha.bit(), |mask, ch| mask | ch.bit())
    }
    pub(crate) fn is_rgb_or_xyz_like(self) -> bool {
        matches!(self.meta().shape, Shape::Rgb | Shape::Xyz)
    }
    pub(crate) fn is_d50(self) -> bool {
        self.meta().d50
    }
    pub(crate) fn name(self) -> &'static str {
        self.meta().name
    }
    pub(crate) fn parse(s: &str) -> Option<Self> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("xyz") {
            return Some(Self::XyzD65);
        }
        SPACE_META
            .iter()
            .find(|meta| trimmed.eq_ignore_ascii_case(meta.name))
            .map(|meta| meta.space)
    }
    pub(crate) fn parse_predefined(s: &str) -> Option<Self> {
        let space = Self::parse(s)?;
        space.is_rgb_or_xyz_like().then_some(space)
    }
}
#[cfg(test)]
mod space_meta_tests {
    use super::*;
    #[test]
    fn space_meta_rows_match_space_ids() {
        for (index, meta) in SPACE_META.iter().enumerate() {
            assert_eq!(meta.space as usize, index, "row {index} for {}", meta.name);
            assert_eq!(ColorSpace::parse(meta.name), Some(meta.space));
            assert_eq!(meta.space.name(), meta.name);
        }
        assert_eq!(ColorSpace::parse("xyz"), Some(ColorSpace::XyzD65));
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
const CHANNEL_NAMES: [&str; 13] = [
    "alpha", "a", "b", "c", "g", "h", "l", "r", "s", "w", "x", "y", "z",
];
impl Channel {
    pub(crate) const fn bit(self) -> u16 {
        1u16 << (self as u8)
    }
    pub(crate) fn from_ident(s: &str) -> Option<Self> {
        if eq_ci(s, "alpha") {
            return Some(Self::Alpha);
        }
        let [byte] = *s.as_bytes() else {
            return None;
        };
        Some(match byte.to_ascii_lowercase() {
            b'a' => Self::A,
            b'b' => Self::B,
            b'c' => Self::C,
            b'g' => Self::G,
            b'h' => Self::H,
            b'l' => Self::L,
            b'r' => Self::R,
            b's' => Self::S,
            b'w' => Self::W,
            b'x' => Self::X,
            b'y' => Self::Y,
            b'z' => Self::Z,
            _ => return None,
        })
    }
    pub(crate) fn name(self) -> &'static str {
        CHANNEL_NAMES[self as usize]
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
        let [a, b, c] = self.components.map(canon_bits);
        [a, b, c, canon_bits(self.alpha)]
    }
    pub(crate) fn from_options(space: ColorSpace, c: [Option<f32>; 3], alpha: Option<f32>) -> Self {
        let mut flags = 0u8;
        let mut components = [0.0f32; 3];
        for (i, value) in c.into_iter().enumerate() {
            components[i] = value.unwrap_or(0.0);
            flags |= if value.is_none() { 1 << i } else { 0 };
        }
        flags |= if alpha.is_none() { ALPHA_NONE } else { 0 };
        let meta = space.meta();
        components[0] = meta
            .l_range
            .map_or(components[0], |m| clamp_f32(components[0], 0.0, m));
        if matches!(meta.shape, Shape::Lch) {
            components[1] = components[1].max(0.0);
        }
        Self {
            components,
            alpha: alpha.unwrap_or(0.0).clamp(0.0, 1.0),
            space,
            flags,
        }
    }
    pub(crate) fn srgb_legacy(r: u8, g: u8, b: u8, alpha: f32) -> Self {
        Self::legacy(
            [r, g, b].map(|v| f32::from(v) / 255.0),
            alpha.clamp(0.0, 1.0),
        )
    }
    pub(crate) fn from_rgba8(rgba: [u8; 4]) -> Self {
        let [r, g, b, a] = rgba;
        Self::srgb_legacy(r, g, b, f32::from(a) / 255.0)
    }
    pub(crate) fn serializes_as_legacy(&self) -> bool {
        self.flags & IS_LEGACY_SRGB != 0 && !self.has_none()
    }
    /// The 8-bit value when it serializes exactly like this color, else None.
    pub(crate) fn exact_rgba8(&self) -> Option<[u8; 4]> {
        if !self.serializes_as_legacy() {
            return None;
        }
        let legacy = self.into_srgb_legacy();
        let rgba = legacy.to_rgba8();
        let alpha = f32::from(rgba[3]) / 255.0;
        let same = serialize::rounded_alpha(legacy.alpha).to_bits()
            == serialize::rounded_alpha(alpha).to_bits();
        same.then_some(rgba)
    }
    pub fn convert(self, space: ColorSpace) -> Self {
        convert::convert(self, space)
    }
    pub fn to_rgba8(self) -> [u8; 4] {
        let c = self.convert(ColorSpace::Srgb);
        let [r, g, b] = c.components.map(serialize::clamp_unit);
        [r, g, b, serialize::clamp_unit(c.alpha)]
    }
    pub fn write(&self, out: &mut String) {
        serialize::write_color(self, out);
    }
    pub(crate) fn is_legacy_syntax(&self) -> bool {
        let legacy_space = matches!(self.space.meta().shape, Shape::Hsl | Shape::Hwb);
        legacy_space || (self.space == ColorSpace::Srgb && self.flags & IS_LEGACY_SRGB != 0)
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
        let Some(index) = self.space.hue_index() else {
            return;
        };
        if !self.components[index].is_finite() {
            self.components[index] = 0.0;
        }
    }
    pub(crate) fn adjust_computed(mut self) -> Self {
        let normalize_rgb = !self.is_legacy_syntax() && self.space.is_rgb_or_xyz_like();
        if normalize_rgb {
            self.components = self.components.map(convert::normalize);
        } else if self.space.meta().l_range.is_some() {
            self.components[0] = convert::normalize(self.components[0]);
        }
        self.alpha = convert::normalize(self.alpha);
        self.zero_non_finite_hue();
        self
    }
    pub(crate) fn get_channel(&self, ch: Channel) -> Result<Option<f32>, ()> {
        if ch == Channel::Alpha {
            return Ok(self.alpha_opt());
        }
        let list = self.space.channels();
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
    /// True when resolving the value observes `currentcolor`.
    pub(crate) fn uses_current_color(&self) -> bool {
        match self {
            Self::CurrentColor => true,
            Self::Expr(expr) => expr.uses_current_color(),
            Self::Absolute(_) | Self::System(_) => false,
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
    pub(crate) fn resolve_with_palette(
        &self,
        current: Color,
        dark_mode: bool,
        fallback: Color,
        eval: &EvalContext,
        limits: &StyleLimits,
    ) -> Color {
        let system = |name: &str| {
            SYSTEM_PALETTE
                .iter()
                .find(|(key, _, _)| *key == name)
                .map_or(fallback, |&(_, light, dark)| {
                    Color::from_rgba8(if dark_mode { dark } else { light })
                })
        };
        self.resolve(current, &system, eval, limits)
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
const SYSTEM_PALETTE: &[(&str, [u8; 4], [u8; 4])] = &[
    ("accentcolor", [0, 117, 255, 255], [0, 117, 255, 255]),
    (
        "accentcolortext",
        [255, 255, 255, 255],
        [255, 255, 255, 255],
    ),
    ("activeborder", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("activecaption", [255, 255, 255, 255], [18, 18, 18, 255]),
    ("activetext", [255, 0, 0, 255], [255, 0, 0, 255]),
    ("appworkspace", [255, 255, 255, 255], [18, 18, 18, 255]),
    ("background", [255, 255, 255, 255], [18, 18, 18, 255]),
    ("buttonborder", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("buttonface", [239, 239, 239, 255], [107, 107, 107, 255]),
    (
        "buttonhighlight",
        [239, 239, 239, 255],
        [107, 107, 107, 255],
    ),
    ("buttonshadow", [239, 239, 239, 255], [107, 107, 107, 255]),
    ("buttontext", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("canvas", [255, 255, 255, 255], [18, 18, 18, 255]),
    ("canvastext", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("captiontext", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("field", [255, 255, 255, 255], [59, 59, 59, 255]),
    ("fieldtext", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("graytext", [128, 128, 128, 255], [128, 128, 128, 255]),
    ("highlight", [0, 120, 215, 255], [38, 79, 120, 255]),
    ("highlighttext", [255, 255, 255, 255], [255, 255, 255, 255]),
    ("inactiveborder", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("inactivecaption", [255, 255, 255, 255], [18, 18, 18, 255]),
    (
        "inactivecaptiontext",
        [128, 128, 128, 255],
        [128, 128, 128, 255],
    ),
    ("infobackground", [255, 255, 255, 255], [18, 18, 18, 255]),
    ("infotext", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("linktext", [0, 0, 238, 255], [158, 158, 255, 255]),
    ("mark", [255, 255, 0, 255], [255, 255, 0, 255]),
    ("marktext", [0, 0, 0, 255], [0, 0, 0, 255]),
    ("menu", [255, 255, 255, 255], [18, 18, 18, 255]),
    ("menutext", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("scrollbar", [255, 255, 255, 255], [18, 18, 18, 255]),
    ("selecteditem", [179, 215, 255, 255], [153, 200, 255, 255]),
    ("selecteditemtext", [0, 0, 0, 255], [59, 59, 59, 255]),
    ("threeddarkshadow", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("threedface", [239, 239, 239, 255], [107, 107, 107, 255]),
    ("threedhighlight", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("threedlightshadow", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("threedshadow", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("visitedtext", [85, 26, 139, 255], [208, 173, 240, 255]),
    ("window", [255, 255, 255, 255], [18, 18, 18, 255]),
    ("windowframe", [0, 0, 0, 255], [255, 255, 255, 255]),
    ("windowtext", [0, 0, 0, 255], [255, 255, 255, 255]),
];
/// A parsed CSS color value, kept as an 8-bit sRGB compatibility view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorValue {
    Rgba([u8; 4]),
    CurrentColor,
    SystemColor(&'static str),
}
pub fn parse_color(
    input: &str,
    dark_mode: bool,
    eval: &EvalContext,
    limits: &StyleLimits,
) -> Option<ColorValue> {
    parse_color_at_depth(input, dark_mode, eval, limits, 0, None)
}

pub(crate) fn parse_color_at_depth(
    input: &str,
    dark_mode: bool,
    eval: &EvalContext,
    limits: &StyleLimits,
    depth: u8,
    pool: Option<&mut StylePool>,
) -> Option<ColorValue> {
    match parse_specified_color_at_depth(input, dark_mode, eval, limits, depth)? {
        SpecifiedColor::Absolute(color) => Some(ColorValue::Rgba(color.to_rgba8())),
        SpecifiedColor::CurrentColor => Some(ColorValue::CurrentColor),
        SpecifiedColor::System(name) => Some(ColorValue::SystemColor(name)),
        spec @ SpecifiedColor::Expr(_) => {
            let current = if spec.uses_current_color() {
                match pool {
                    Some(pool) => {
                        pool.note_current_color_pending();
                        pool.color(eval.current_color)
                    }
                    None => Color::BLACK,
                }
            } else {
                Color::BLACK
            };
            let resolved =
                spec.resolve_with_palette(current, dark_mode, Color::BLACK, eval, limits);
            Some(ColorValue::Rgba(resolved.to_rgba8()))
        }
    }
}
#[cfg(test)]
mod color_tests {
    use super::mix::HueMethod;
    use super::{Color, ColorSpace};
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    fn hash(color: Color) -> u64 {
        let mut hasher = DefaultHasher::new();
        color.hash(&mut hasher);
        hasher.finish()
    }
    #[test]
    fn color_eq_and_hash_canonicalize_nan_and_signed_zero() {
        let a = Color::from_options(
            ColorSpace::Srgb,
            [Some(f32::NAN), Some(0.0), Some(-0.0)],
            Some(f32::NAN),
        );
        let b = Color::from_options(
            ColorSpace::Srgb,
            [Some(f32::from_bits(0x7fc0_0001)), Some(-0.0), Some(0.0)],
            Some(f32::from_bits(0x7fc0_0002)),
        );
        assert_eq!(a, b);
        assert_eq!(hash(a), hash(b));
        let other_space = Color::from_options(
            ColorSpace::Oklab,
            [Some(f32::NAN), Some(0.0), Some(-0.0)],
            Some(f32::NAN),
        );
        assert_ne!(a, other_space);
        let finite = Color::from_options(
            ColorSpace::Srgb,
            [Some(1.0), Some(0.0), Some(-0.0)],
            Some(f32::NAN),
        );
        assert_ne!(a, finite);
    }
    #[test]
    fn hue_method_names_round_trip() {
        let expected = [
            (HueMethod::Shorter, "shorter"),
            (HueMethod::Longer, "longer"),
            (HueMethod::Increasing, "increasing"),
            (HueMethod::Decreasing, "decreasing"),
            (HueMethod::Specified, "specified"),
        ];
        for (method, name) in expected {
            assert_eq!(method.name(), name);
            assert_eq!(HueMethod::parse(name), Some(method));
            assert_eq!(HueMethod::parse(&name.to_ascii_uppercase()), Some(method));
        }
        assert_eq!(HueMethod::parse("unknown"), None);
        assert_eq!(HueMethod::parse(""), None);
    }
}
