// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! CSS color parsing, conversion and serialization.
mod convert;
mod parse;
pub(crate) mod serialize;
#[cfg(test)]
mod tests;
use crate::limits::StyleLimits;
use crate::values::calc::EvalContext;
use std::hash::{Hash, Hasher};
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
}
/// Shape of one color space: one row per `ColorSpace`, indexed by `ColorSpace as usize`.
#[derive(Clone, Copy)]
pub(crate) struct SpaceMeta {
    name: &'static str,
    hue: Option<u8>,
}
impl SpaceMeta {
    const fn new(name: &'static str, hue: Option<u8>) -> Self {
        Self { name, hue }
    }
}
const SPACE_META: [SpaceMeta; 3] = [
    SpaceMeta::new("srgb", None),
    SpaceMeta::new("hsl", Some(0)),
    SpaceMeta::new("hwb", Some(0)),
];
impl ColorSpace {
    fn meta(self) -> &'static SpaceMeta {
        &SPACE_META[self as usize]
    }
    pub(crate) fn hue_index(self) -> Option<usize> {
        self.meta().hue.map(usize::from)
    }
    pub(crate) fn name(self) -> &'static str {
        self.meta().name
    }
}
#[cfg(test)]
mod space_meta_tests {
    use super::*;
    #[test]
    fn space_meta_rows_match_space_ids() {
        let names = ["srgb", "hsl", "hwb"];
        for (index, meta) in SPACE_META.iter().enumerate() {
            assert_eq!(meta.name, names[index], "row {index}");
        }
        for space in [ColorSpace::Srgb, ColorSpace::Hsl, ColorSpace::Hwb] {
            assert_eq!(space.name(), names[space as usize]);
        }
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
        self.alpha = convert::normalize(self.alpha);
        self.zero_non_finite_hue();
        self
    }
}
#[derive(Clone, Debug)]
pub enum SpecifiedColor {
    Absolute(Color),
    CurrentColor,
    System(&'static str),
}
impl SpecifiedColor {
    pub fn resolve(&self, current: Color, system: &dyn Fn(&str) -> Color) -> Color {
        match self {
            Self::Absolute(color) => *color,
            Self::CurrentColor => current,
            Self::System(name) => system(name),
        }
    }
    pub(crate) fn resolve_with_palette(
        &self,
        current: Color,
        dark_mode: bool,
        fallback: Color,
    ) -> Color {
        let system = |name: &str| {
            SYSTEM_PALETTE
                .iter()
                .find(|(key, _, _)| *key == name)
                .map_or(fallback, |&(_, light, dark)| {
                    Color::from_rgba8(if dark_mode { dark } else { light })
                })
        };
        self.resolve(current, &system)
    }
    pub fn write(&self, out: &mut String) {
        match self {
            Self::Absolute(color) => color.write(out),
            Self::CurrentColor => out.push_str("currentcolor"),
            Self::System(name) => out.push_str(name),
        }
    }
}
const SYSTEM_PALETTE: &[(&str, [u8; 4], [u8; 4])] = &[
    ("canvas", [255, 255, 255, 255], [30, 30, 30, 255]),
    ("canvastext", [0, 0, 0, 255], [232, 232, 232, 255]),
    ("linktext", [0, 0, 238, 255], [158, 158, 255, 255]),
    ("visitedtext", [85, 26, 139, 255], [208, 173, 240, 255]),
    ("activetext", [255, 0, 0, 255], [255, 0, 0, 255]),
    ("buttonface", [220, 220, 220, 255], [107, 107, 107, 255]),
    ("buttontext", [0, 0, 0, 255], [245, 245, 245, 255]),
    ("field", [255, 255, 255, 255], [45, 45, 45, 255]),
    ("fieldtext", [0, 0, 0, 255], [240, 240, 240, 255]),
    ("graytext", [109, 109, 109, 255], [155, 155, 155, 255]),
    ("highlight", [0, 120, 215, 255], [38, 79, 120, 255]),
    ("highlighttext", [255, 255, 255, 255], [255, 255, 255, 255]),
    ("mark", [255, 255, 0, 255], [102, 92, 0, 255]),
    ("marktext", [0, 0, 0, 255], [255, 255, 255, 255]),
];
/// A parsed CSS color value, kept as an 8-bit sRGB compatibility view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorValue {
    Rgba([u8; 4]),
    CurrentColor,
    SystemColor(&'static str),
}
pub fn parse_color(input: &str, eval: &EvalContext, limits: &StyleLimits) -> Option<ColorValue> {
    parse_color_at_depth(input, eval, limits, 0)
}

pub(crate) fn parse_color_at_depth(
    input: &str,
    eval: &EvalContext,
    limits: &StyleLimits,
    depth: u8,
) -> Option<ColorValue> {
    match parse_specified_color_at_depth(input, eval, limits, depth)? {
        SpecifiedColor::Absolute(color) => Some(ColorValue::Rgba(color.to_rgba8())),
        SpecifiedColor::CurrentColor => Some(ColorValue::CurrentColor),
        SpecifiedColor::System(name) => Some(ColorValue::SystemColor(name)),
    }
}
#[cfg(test)]
mod color_tests {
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
            ColorSpace::Hsl,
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
}
