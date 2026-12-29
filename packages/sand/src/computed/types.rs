// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact computed style value types, arena ids, and structural hashing helpers.

use std::hash::{Hash, Hasher};

use crate::atom::AtomId;
use crate::properties::ext::ExtValue;
use crate::properties::PropertyId;
use crate::values::calc::ResolvedLengthPct;
use crate::values::color::{Color, ColorSpace};

use super::bg_filters::{
    BgImage, CrossFadeProgress, FilterOp, GradientStop, ImageSetItem, InterpMethod, LineDir,
    RadialShape, SideDir, StopPos,
};
use super::legacy_gradients::Legacy;
use super::shapes::{BorderRadius, ClipPathSpec, ShapeCommand, ShapeControl, ShapeRadius};
use super::shadows_transforms::{BoxShadow, TextShadow, TransformLength, TransformOp};

/// Canonical float for structural hashing: -0.0 becomes +0.0 and NaN becomes 0.0.
pub(crate) fn canon_f32(value: f32) -> f32 {
    if value.is_nan() || value == 0.0 {
        0.0
    } else {
        value
    }
}

/// Clamp to the finite f32 range and map NaN to zero.
pub(crate) fn finite(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(f32::MIN, f32::MAX)
    }
}

/// Zoom bounds whose reciprocal and scaled lengths stay finite in f32.
pub(crate) const MIN_ZOOM: f32 = 1e-6;
pub(crate) const MAX_ZOOM: f32 = 1e6;

/// Chrome clamps computed lengths to this magnitude; larger values overflow layout math.
pub(crate) const MAX_LENGTH_PX: f32 = 33_554_428.0;

/// Chrome caps `font-size` here, both before and after zoom applies.
pub(crate) const MAX_FONT_SIZE_PX: f32 = 10_000.0;

/// Clamp a computed length in pixels to the range Chrome uses.
pub(crate) fn clamp_length_px(value: f32) -> f32 {
    if value.is_nan() || value == 0.0 {
        0.0
    } else {
        value.clamp(-MAX_LENGTH_PX, MAX_LENGTH_PX)
    }
}

/// Clamp a zoom factor to the finite range that f32 scaling can hold.
pub(crate) fn clamp_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() && zoom > 0.0 {
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    } else {
        1.0
    }
}

/// Canonical bits of a float plus whether it was already canonical.
#[inline]
fn canon_bits(value: f32) -> (u32, bool) {
    let bits = canon_f32(value).to_bits();
    (bits, bits == value.to_bits())
}

/// Packed non-premultiplied sRGB color with 8-bit channels.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rgba8(pub [u8; 4]);

impl Rgba8 {
    pub const TRANSPARENT: Self = Self([0, 0, 0, 0]);
    pub const BLACK: Self = Self([0, 0, 0, 255]);
    pub const WHITE: Self = Self([255, 255, 255, 255]);

    #[inline]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self([r, g, b, a])
    }
}

/// 4-byte color: inline 8-bit RGBA, or an index into the pool's full-color table.
/// A zero alpha byte holds an index in the low 24 bits; 0 is transparent black and
/// `CURRENT` is `currentcolor`. Other colors pack little-endian RGBA, alpha in bits 24-31.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ColorRef(u32);

impl ColorRef {
    /// `currentcolor`; never a table index.
    pub const CURRENT: Self = Self(0x00FF_FFFF);
    pub const TRANSPARENT: Self = Self(0);
    pub const BLACK: Self = Self::from_rgba8(Rgba8::BLACK);
    pub const WHITE: Self = Self::from_rgba8(Rgba8::WHITE);

    #[inline]
    pub const fn from_rgba8(rgba: Rgba8) -> Self {
        if Self::can_inline(rgba) {
            Self(u32::from_le_bytes(rgba.0))
        } else {
            Self::TRANSPARENT
        }
    }
    #[inline]
    pub(crate) const fn from_index(index: u32) -> Self {
        let index = if index > 0x00FF_FFFE {
            0x00FF_FFFE
        } else {
            index
        };
        Self(index)
    }
    /// Inline 8-bit value; only meaningful when `is_full` is false.
    #[inline]
    pub const fn rgba8(self) -> Rgba8 {
        Rgba8(self.0.to_le_bytes())
    }
    /// Table index of a full color.
    #[inline]
    pub const fn full_index(self) -> u32 {
        self.0
    }
    /// True when this reference indexes the pool's full-color table.
    #[inline]
    pub const fn is_full(self) -> bool {
        self.0 >> 24 == 0 && self.0 != 0 && self.0 != Self::CURRENT.0
    }
    #[inline]
    pub const fn is_current(self) -> bool {
        self.0 == Self::CURRENT.0
    }
    /// True when an 8-bit value can be stored inline rather than in the table.
    pub const fn can_inline(rgba: Rgba8) -> bool {
        rgba.0[3] != 0 || (rgba.0[0] == 0 && rgba.0[1] == 0 && rgba.0[2] == 0)
    }
}

/// Canonicalization and hashing for every field stored in an interned style struct.
pub(crate) trait FieldOps: Clone + Sized {
    fn canon_field(&self) -> Self {
        self.clone()
    }
    /// Hashes the canonical form; false when a field was not canonical.
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool;
}

macro_rules! identity_ops {
    ($($ty:ty),* $(,)?) => {
        $(
            impl FieldOps for $ty {
                fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
                    self.hash(state);
                    true
                }
            }
        )*
    };
}

identity_ops!(u8, u16, u32, i32, bool, Rgba8, ColorRef, Color, ColorSpace, SideDir);

impl FieldOps for f32 {
    fn canon_field(&self) -> Self {
        canon_f32(*self)
    }
    #[inline(never)]
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        let (bits, canonical) = canon_bits(*self);
        state.write_u32(bits);
        canonical
    }
}

impl<T: FieldOps> FieldOps for Option<T> {
    fn canon_field(&self) -> Self {
        self.as_ref().map(|value| value.canon_field())
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        state.write_u8(u8::from(self.is_some()));
        match self {
            Some(value) => value.hash_field(state),
            None => true,
        }
    }
}

impl<T: FieldOps, const N: usize> FieldOps for [T; N] {
    fn canon_field(&self) -> Self {
        std::array::from_fn(|index| self[index].canon_field())
    }
    #[inline(never)]
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        let mut canonical = true;
        for item in self {
            canonical &= item.hash_field(state);
        }
        canonical
    }
}

impl<A: FieldOps, B: FieldOps> FieldOps for (A, B) {
    fn canon_field(&self) -> Self {
        (self.0.canon_field(), self.1.canon_field())
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        let first = self.0.hash_field(state);
        let second = self.1.hash_field(state);
        first && second
    }
}

macro_rules! id_type {
    ($($name:ident),* $(,)?) => {
        $(
            #[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
            pub struct $name(pub u32);
        )*
    };
}

id_type!(
    StyleId,
    RareLayoutId,
    PaintStyleId,
    CustomPropsId,
    ExtId,
    FontFamilyId,
    GridStyleId,
    EffectsStyleId,
    ColorId,
    ContentId
);

impl StyleId {
    pub const INITIAL: Self = Self(0);
}

/// Interned id of a basis-dependent calc expression in the style pool.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct CalcExprId(pub u32);

/// Length with pixels, percentage, a calc sum of both, or an expression.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LengthPct {
    Px(f32),
    Pct(f32),
    Calc { px: f32, pct: f32 },
    Expr(CalcExprId),
}

impl Default for LengthPct {
    fn default() -> Self {
        Self::Px(0.0)
    }
}

impl From<ResolvedLengthPct> for LengthPct {
    fn from(value: ResolvedLengthPct) -> Self {
        match value {
            ResolvedLengthPct::Px(px) => Self::Px(px),
            ResolvedLengthPct::Pct(pct) => Self::Pct(pct),
            ResolvedLengthPct::Calc { px, pct } => Self::Calc { px, pct },
        }
    }
}

/// True when a computed length-percentage contributes no length or percentage.
pub(crate) fn is_zero_len(value: LengthPct) -> bool {
    match value {
        LengthPct::Px(v) | LengthPct::Pct(v) => v == 0.0,
        LengthPct::Calc { px, pct } => px == 0.0 && pct == 0.0,
        LengthPct::Expr(_) => false,
    }
}

/// Writes a tag byte and one canonical f32 as a single u64 word.
#[inline]
fn hash_tag_word<H: Hasher>(state: &mut H, tag: u8, bits: u32) {
    state.write_u64(((tag as u64) << 32) | u64::from(bits));
}

/// Writes a tag byte with a zero word; keyword tags are always canonical.
#[inline]
fn hash_tag_const<H: Hasher>(state: &mut H, tag: u8) -> bool {
    hash_tag_word(state, tag, 0);
    true
}

/// Writes a tag byte and one canonical f32; false when the float was not canonical.
#[inline]
fn hash_tag_f32<H: Hasher>(state: &mut H, tag: u8, value: f32) -> bool {
    let (bits, canonical) = canon_bits(value);
    hash_tag_word(state, tag, bits);
    canonical
}

#[inline]
fn hash_length<H: Hasher>(state: &mut H, tag: u8, px: f32, pct: f32) -> bool {
    let (px_bits, px_ok) = canon_bits(px);
    let (pct_bits, pct_ok) = canon_bits(pct);
    hash_tag_word(state, tag, px_bits);
    state.write_u32(pct_bits);
    px_ok && pct_ok
}

#[inline(always)]
fn write_length_pct<H: Hasher>(state: &mut H, value: &LengthPct) -> bool {
    match *value {
        LengthPct::Px(px) => hash_tag_f32(state, 0, px),
        LengthPct::Pct(pct) => hash_tag_f32(state, 1, pct),
        LengthPct::Calc { px, pct } => hash_length(state, 2, px, pct),
        LengthPct::Expr(id) => {
            hash_tag_word(state, 3, id.0);
            true
        }
    }
}

#[inline(always)]
fn write_length_pct_auto<H: Hasher>(state: &mut H, value: &LengthPctAuto) -> bool {
    match *value {
        LengthPctAuto::Auto => hash_tag_const(state, 0),
        LengthPctAuto::Px(px) => hash_tag_f32(state, 1, px),
        LengthPctAuto::Pct(pct) => hash_tag_f32(state, 2, pct),
        LengthPctAuto::Calc { px, pct } => hash_length(state, 3, px, pct),
        LengthPctAuto::Expr(id) => {
            hash_tag_word(state, 7, id.0);
            true
        }
        LengthPctAuto::CalcSize(id) => {
            hash_tag_word(state, 11, id.0);
            true
        }
        LengthPctAuto::MinContent => hash_tag_const(state, 4),
        LengthPctAuto::MaxContent => hash_tag_const(state, 5),
        LengthPctAuto::FitContent => hash_tag_const(state, 6),
        LengthPctAuto::FitContentLimit(lp) => {
            hash_tag_word(state, 8, 0);
            write_length_pct(state, &lp)
        }
        LengthPctAuto::Stretch => hash_tag_const(state, 9),
        LengthPctAuto::Content => hash_tag_const(state, 10),
    }
}

/// Writes two canonical f32 values as one u64 word; false when either was not canonical.
#[inline(always)]
fn write_f32_pair<H: Hasher>(state: &mut H, low: f32, high: f32) -> bool {
    let (low_bits, low_ok) = canon_bits(low);
    let (high_bits, high_ok) = canon_bits(high);
    state.write_u64(u64::from(low_bits) | (u64::from(high_bits) << 32));
    low_ok && high_ok
}

impl FieldOps for LengthPct {
    fn canon_field(&self) -> Self {
        match *self {
            Self::Px(px) => Self::Px(canon_f32(px)),
            Self::Pct(pct) => Self::Pct(canon_f32(pct)),
            Self::Calc { px, pct } => Self::Calc {
                px: canon_f32(px),
                pct: canon_f32(pct),
            },
            Self::Expr(id) => Self::Expr(id),
        }
    }
    #[inline(never)]
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        write_length_pct(state, self)
    }
}

/// Auto, length-percentage, or intrinsic sizing keyword.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LengthPctAuto {
    #[default]
    Auto,
    Px(f32),
    Pct(f32),
    Calc {
        px: f32,
        pct: f32,
    },
    Expr(CalcExprId),
    CalcSize(CalcExprId),
    MinContent,
    MaxContent,
    FitContent,
    FitContentLimit(LengthPct),
    Stretch,
    Content,
}

impl FieldOps for LengthPctAuto {
    fn canon_field(&self) -> Self {
        match *self {
            Self::Px(px) => Self::Px(canon_f32(px)),
            Self::Pct(pct) => Self::Pct(canon_f32(pct)),
            Self::Calc { px, pct } => Self::Calc {
                px: canon_f32(px),
                pct: canon_f32(pct),
            },
            Self::FitContentLimit(lp) => Self::FitContentLimit(lp.canon_field()),
            other => other,
        }
    }
    #[inline(never)]
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        write_length_pct_auto(state, self)
    }
}

/// Line height: the normal keyword, a unitless multiplier, or a pixel length.
#[derive(Clone, Copy, Debug, Default)]
pub enum LineHeightValue {
    #[default]
    Normal,
    Number(f32),
    Px(f32),
}

impl LineHeightValue {
    fn hash_key(self) -> (u8, f32) {
        match self {
            Self::Normal => (0, 0.0),
            Self::Number(n) => (1, canon_f32(n)),
            Self::Px(px) => (2, canon_f32(px)),
        }
    }

    /// Resolve to pixels against the element font size, or None for normal.
    pub fn resolve_px(self, font_size: f32) -> Option<f32> {
        match self {
            Self::Normal => None,
            Self::Number(n) => Some(clamp_length_px(font_size * n)),
            Self::Px(px) => Some(px),
        }
    }
}

impl PartialEq for LineHeightValue {
    fn eq(&self, other: &Self) -> bool {
        self.hash_key() == other.hash_key()
    }
}

impl Eq for LineHeightValue {}

impl Hash for LineHeightValue {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let (tag, value) = self.hash_key();
        hash_tag_word(state, tag, value.to_bits());
    }
}

impl FieldOps for LineHeightValue {
    fn canon_field(&self) -> Self {
        match *self {
            Self::Normal => Self::Normal,
            Self::Number(n) => Self::Number(canon_f32(n)),
            Self::Px(px) => Self::Px(canon_f32(px)),
        }
    }
    #[inline]
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        self.hash(state);
        match *self {
            Self::Normal => true,
            Self::Number(n) | Self::Px(n) => canon_bits(n).1,
        }
    }
}

/// Computed font-style in Stylo's fixed-point degrees, with its sentinels.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct FontStyle {
    fixed: i16,
}

#[allow(non_upper_case_globals)]
impl FontStyle {
    const FRACTION_BITS: u16 = 8;
    const ITALIC_VALUE: i16 = 100 << Self::FRACTION_BITS;
    const OBLIQUE_VALUE: i16 = 14 << Self::FRACTION_BITS;
    const EXPLICIT_DEFAULT: i16 = 101 << Self::FRACTION_BITS;
    pub const Normal: Self = Self { fixed: 0 };
    pub const Italic: Self = Self {
        fixed: Self::ITALIC_VALUE,
    };
    pub const Oblique: Self = Self {
        fixed: Self::OBLIQUE_VALUE,
    };

    pub fn oblique(degrees: f32, explicit: bool) -> Self {
        let clamped = degrees.clamp(-90.0, 90.0);
        let fixed = (clamped * 256.0).round() as i16;
        if fixed == 0 {
            return Self::Normal;
        }
        if explicit && fixed == Self::OBLIQUE_VALUE {
            return Self {
                fixed: Self::EXPLICIT_DEFAULT,
            };
        }
        Self { fixed }
    }

    pub const fn as_str(self) -> &'static str {
        if self.fixed == 0 {
            "normal"
        } else if self.fixed == Self::ITALIC_VALUE {
            "italic"
        } else {
            "oblique"
        }
    }

    pub fn degrees(self) -> f32 {
        let fixed = if self.fixed == Self::EXPLICIT_DEFAULT {
            Self::OBLIQUE_VALUE
        } else {
            self.fixed
        };
        f32::from(fixed) / 256.0
    }

    pub fn is_explicit(self) -> bool {
        self.fixed == Self::EXPLICIT_DEFAULT
    }
}

/// Computed aspect-ratio: optional auto keyword plus raw ratio components.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AspectRatio {
    pub auto: bool,
    pub ratio: Option<(f32, f32)>,
}

impl Default for AspectRatio {
    fn default() -> Self {
        Self::auto()
    }
}

impl AspectRatio {
    pub const fn auto() -> Self {
        Self {
            auto: true,
            ratio: None,
        }
    }
}

impl FieldOps for AspectRatio {
    fn canon_field(&self) -> Self {
        let ratio = self.ratio.map(|(w, h)| (canon_f32(w), canon_f32(h)));
        Self {
            auto: self.auto,
            ratio,
        }
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        state.write_u8(u8::from(self.auto));
        match self.ratio {
            None => {
                state.write_u8(0);
                true
            }
            Some((w, h)) => hash_length(state, 1, w, h),
        }
    }
}

/// Computed tab-size: a number or an absolute pixel length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TabSize {
    Number(f32),
    Length(f32),
}

impl Default for TabSize {
    fn default() -> Self {
        Self::Number(8.0)
    }
}

impl FieldOps for TabSize {
    fn canon_field(&self) -> Self {
        match *self {
            Self::Number(v) => Self::Number(canon_f32(v)),
            Self::Length(v) => Self::Length(canon_f32(v)),
        }
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        let (tag, value) = match *self {
            Self::Number(v) => (0, v),
            Self::Length(v) => (1, v),
        };
        state.write_u8(tag);
        let (bits, canonical) = canon_bits(value);
        state.write_u32(bits);
        canonical
    }
}

/// Computed row/column gap: normal keyword or a length-percentage.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum GapValue {
    #[default]
    Normal,
    Length(LengthPct),
}

impl FieldOps for GapValue {
    fn canon_field(&self) -> Self {
        match *self {
            Self::Normal => Self::Normal,
            Self::Length(v) => Self::Length(v.canon_field()),
        }
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        match *self {
            Self::Normal => {
                state.write_u8(0);
                true
            }
            Self::Length(v) => {
                state.write_u8(1);
                v.hash_field(state)
            }
        }
    }
}

/// One border-radius corner, with horizontal and vertical radii.
#[derive(Clone, Copy, Debug, Default)]
pub struct CornerRadius {
    pub x: LengthPct,
    pub y: LengthPct,
}

impl PartialEq for CornerRadius {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.x == other.x && self.y == other.y
    }
}

impl FieldOps for CornerRadius {
    fn canon_field(&self) -> Self {
        Self {
            x: self.x.canon_field(),
            y: self.y.canon_field(),
        }
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        let first = self.x.hash_field(state);
        let second = self.y.hash_field(state);
        first && second
    }
}

/// Computed outline-style, including the auto keyword.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum OutlineStyle {
    Auto,
    Style(BorderStyle),
}

impl Default for OutlineStyle {
    fn default() -> Self {
        Self::Style(BorderStyle::None)
    }
}

impl OutlineStyle {
    pub fn is_none_or_hidden(self) -> bool {
        matches!(self, Self::Style(BorderStyle::None | BorderStyle::Hidden))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Style(style) => style.as_str(),
        }
    }
}

identity_ops!(FontStyle, OutlineStyle, String);

impl<T: FieldOps> FieldOps for Vec<T> {
    fn canon_field(&self) -> Self {
        self.iter().map(|item| item.canon_field()).collect()
    }
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        state.write_usize(self.len());
        for item in self {
            let _ = item.hash_field(state);
        }
        true
    }
}

macro_rules! field_hash {
    (struct $ty:ty; $pat:pat => [$($field:ident),*]) => {
        impl FieldOps for $ty {
            #[inline(never)]
            fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
                let $pat = self;
                $( let _ = $field.hash_field(state); )*
                true
            }
        }
    };
    ($ty:ty; $($pat:pat => [$($field:ident),*]),* $(,)?) => {
        impl FieldOps for $ty {
            #[inline(never)]
            fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
                std::mem::discriminant(self).hash(state);
                match self {
                    $($pat => { $( let _ = $field.hash_field(state); )* })*
                }
                true
            }
        }
    };
}

field_hash!(StopPos; StopPos::Lp(v) => [v], StopPos::Angle(v) => [v]);
field_hash!(GradientStop; GradientStop::Hint(position) => [position],
    GradientStop::Stop { color, position } => [color, position]);
field_hash!(struct InterpMethod; InterpMethod { space, hue } => [space, hue]);
field_hash!(LineDir; LineDir::Angle(v) => [v], LineDir::Side(v) => [v]);
field_hash!(struct BoxShadow; BoxShadow { offset_x, offset_y, blur, spread, color, inset } =>
    [offset_x, offset_y, blur, spread, color, inset]);
field_hash!(struct TextShadow; TextShadow { offset_x, offset_y, blur, color } =>
    [offset_x, offset_y, blur, color]);
impl FieldOps for TransformLength {
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        match self {
            Self::Lp(value) => {
                state.write_u8(0);
                value.hash_field(state)
            }
            Self::Expr(node) => {
                state.write_u8(1);
                node.hash(state);
                true
            }
        }
    }
}
field_hash!(TransformOp;
    TransformOp::Translate(x, y) => [x, y],
    TransformOp::TranslateX(v) | TransformOp::TranslateY(v) => [v],
    TransformOp::Translate3D(x, y, z) => [x, y, z],
    TransformOp::Scale3D(x, y, z) => [x, y, z],
    TransformOp::Scale(x, y) | TransformOp::Skew(x, y) => [x, y],
    TransformOp::TranslateZ(v) | TransformOp::ScaleX(v) | TransformOp::ScaleY(v)
        | TransformOp::ScaleZ(v) | TransformOp::Rotate(v) | TransformOp::RotateX(v)
        | TransformOp::RotateY(v) | TransformOp::RotateZ(v) | TransformOp::SkewX(v)
        | TransformOp::SkewY(v) | TransformOp::Perspective(v) => [v],
    TransformOp::Rotate3D(x, y, z, a) => [x, y, z, a],
    TransformOp::Matrix(m) => [m],
    TransformOp::Matrix3D(m) => [m],
);
field_hash!(FilterOp;
    FilterOp::Blur(v) | FilterOp::Brightness(v) | FilterOp::Contrast(v)
        | FilterOp::Grayscale(v) | FilterOp::HueRotate(v) | FilterOp::Invert(v)
        | FilterOp::Opacity(v) | FilterOp::Saturate(v) | FilterOp::Sepia(v) => [v],
    FilterOp::DropShadow { offset_x, offset_y, blur, color } => [offset_x, offset_y, blur, color],
    FilterOp::Url(url) => [url],
);
field_hash!(Legacy;
    Legacy::Prefixed { head } => [head],
    Legacy::Points { start, end, radii } => [start, end, radii],
);
field_hash!(struct ImageSetItem;
    ImageSetItem { image, resolution, type_fn } => [image, resolution, type_fn]);
field_hash!(CrossFadeProgress;
    CrossFadeProgress::Number(v) => [v], CrossFadeProgress::Percent(v) => [v]);
field_hash!(BgImage;
    BgImage::None => [], BgImage::Url(url) => [url], BgImage::Raw(raw) => [raw],
    BgImage::ImageSet(items) => [items],
    BgImage::CrossFade(images, progress) => [images, progress],
    BgImage::LinearGradient { dir, stops, repeating, interp, legacy } =>
        [dir, stops, repeating, interp, legacy],
    BgImage::ConicGradient { from_deg, position, stops, repeating, interp } =>
        [from_deg, position, stops, repeating, interp],
    BgImage::RadialGradient { shape, position, stops, repeating, interp, legacy } =>
        [shape, position, stops, repeating, interp, legacy],
);
field_hash!(RadialShape;
    RadialShape::Circle(radius) => [radius],
    RadialShape::Ellipse(rx, ry) => [rx, ry],
    RadialShape::Extent { circle, extent } => [circle, extent]);
field_hash!(ShapeRadius;
    ShapeRadius::ClosestSide | ShapeRadius::FarthestSide | ShapeRadius::ClosestCorner
        | ShapeRadius::FarthestCorner => [],
    ShapeRadius::Length(v) => [v]);
field_hash!(struct BorderRadius; BorderRadius { widths, heights } => [widths, heights]);
field_hash!(ShapeControl;
    ShapeControl::Absolute(x, y) => [x, y],
    ShapeControl::Relative(x, y, r) => [x, y, r],
);
field_hash!(ShapeCommand;
    ShapeCommand::Move(a, x, y) | ShapeCommand::Line(a, x, y)
        | ShapeCommand::SmoothQuad(a, x, y) => [a, x, y],
    ShapeCommand::HLine(a, x) | ShapeCommand::VLine(a, x) => [a, x],
    ShapeCommand::CubicCurve(a, x, y, c1, c2) => [a, x, y, c1, c2],
    ShapeCommand::QuadCurve(a, x, y, c1) => [a, x, y, c1],
    ShapeCommand::SmoothCubic(a, x, y, c2) => [a, x, y, c2],
    ShapeCommand::Arc(a, x, y, rx, ry, cw, large, rot) => [a, x, y, rx, ry, cw, large, rot],
    ShapeCommand::Close => [],
);
field_hash!(ClipPathSpec;
    ClipPathSpec::None => [],
    ClipPathSpec::Inset { edges, round, box_ } => [edges, round, box_],
    ClipPathSpec::Circle { radius, position, box_ } => [radius, position, box_],
    ClipPathSpec::Ellipse { rx, ry, position, box_ } => [rx, ry, position, box_],
    ClipPathSpec::Polygon { fill, points, box_ } => [fill, points, box_],
    ClipPathSpec::Path { fill, commands, box_ } => [fill, commands, box_],
    ClipPathSpec::Shape { fill, commands, box_ } => [fill, commands, box_],
    ClipPathSpec::Box(box_) => [box_], ClipPathSpec::Url(url) => [url],
);

macro_rules! keyword_enum {
    (
        $(
            $(#[$meta:meta])*
            $name:ident default $default:ident {
                $($variant:ident => $text:literal),* $(,)?
            }
        );* $(;)?
    ) => {
        $(
            keyword_enum!(@body $(#[$meta])* $name { $($variant => $text),* });

            // Variant order is public API; keep explicit Default instead of deriving.
            #[allow(clippy::derivable_impls)]
            impl Default for $name {
                fn default() -> Self {
                    Self::$default
                }
            }
        )*
    };
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),* $(,)? }) => {
        keyword_enum!(@body $(#[$meta])* $name { $($variant => $text),* });
    };
    (@body $(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        #[repr(u8)]
        pub enum $name {
            $($variant),*
        }

        impl $name {
            pub const KEYWORDS: &'static [(&'static str, Self)] =
                &[$(($text, Self::$variant)),*];

            #[inline(never)]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),*
                }
            }

            #[inline(never)]
            pub fn parse(text: &str) -> Option<Self> {
                Self::KEYWORDS
                    .iter()
                    .find(|(name, _)| crate::ascii::eq_ci(text, name))
                    .map(|(_, value)| *value)
            }
        }

        impl crate::computed::types::FieldOps for $name {
            fn hash_field<H: std::hash::Hasher>(&self, state: &mut H) -> bool {
                std::hash::Hash::hash(self, state);
                true
            }
        }
    };
}
pub(crate) use keyword_enum;

keyword_enum! {
    DisplayMode default Inline { None => "none", Contents => "contents", Block => "block", Inline => "inline", InlineBlock => "inline-block", Flex => "flex", InlineFlex => "inline-flex", Grid => "grid", InlineGrid => "inline-grid", Table => "table", InlineTable => "inline-table", TableRowGroup => "table-row-group", TableHeaderGroup => "table-header-group", TableFooterGroup => "table-footer-group", TableRow => "table-row", TableCell => "table-cell", TableColumn => "table-column", TableColumnGroup => "table-column-group", TableCaption => "table-caption", ListItem => "list-item", FlowRoot => "flow-root", FlowRootListItem => "flow-root list-item", InlineListItem => "inline list-item", InlineFlowRootListItem => "inline flow-root list-item", Ruby => "ruby", BlockRuby => "block ruby", RubyBase => "ruby-base", RubyBaseContainer => "ruby-base-container", RubyText => "ruby-text", RubyTextContainer => "ruby-text-container" };
    PositionKind default Static { Static => "static", Relative => "relative", Absolute => "absolute", Fixed => "fixed", Sticky => "sticky" };
    FloatSide default None { None => "none", Left => "left", Right => "right", InlineStart => "inline-start", InlineEnd => "inline-end" };
    ClearSide default None { None => "none", Left => "left", Right => "right", Both => "both", InlineStart => "inline-start", InlineEnd => "inline-end" };
    BoxSizing default ContentBox { ContentBox => "content-box", BorderBox => "border-box" };
    WritingMode default HorizontalTb { HorizontalTb => "horizontal-tb", VerticalRl => "vertical-rl", VerticalLr => "vertical-lr", SidewaysRl => "sideways-rl", SidewaysLr => "sideways-lr" };
    TextOrientation default Mixed { Mixed => "mixed", Upright => "upright", Sideways => "sideways" };
    Direction default Ltr { Ltr => "ltr", Rtl => "rtl" };
    OverflowMode default Visible { Visible => "visible", Hidden => "hidden", Clip => "clip", Scroll => "scroll", Auto => "auto" };
    TextAlign default Start { Start => "start", End => "end", Left => "left", Right => "right", Center => "center", Justify => "justify", WebkitCenter => "-webkit-center", WebkitLeft => "-webkit-left", WebkitRight => "-webkit-right" };
    WhiteSpaceMode default Normal { Normal => "normal", Nowrap => "nowrap", Pre => "pre", PreWrap => "pre-wrap", PreLine => "pre-line", BreakSpaces => "break-spaces" };
    WhiteSpaceCollapse default Collapse { Collapse => "collapse", Preserve => "preserve", PreserveBreaks => "preserve-breaks", BreakSpaces => "break-spaces", PreserveSpaces => "preserve-spaces" };
    TextWrapMode default Wrap { Wrap => "wrap", Nowrap => "nowrap" };
    TextWrapStyle default Auto { Auto => "auto", Stable => "stable", Balance => "balance", Pretty => "pretty" };
    WordBreak default Normal { Normal => "normal", BreakAll => "break-all", KeepAll => "keep-all", BreakWord => "break-word", AutoPhrase => "auto-phrase", Manual => "manual" };
    OverflowWrap default Normal { Normal => "normal", BreakWord => "break-word", Anywhere => "anywhere" };
    LineBreakMode default Auto { Auto => "auto", Loose => "loose", Normal => "normal", Strict => "strict", Anywhere => "anywhere", AfterWhiteSpace => "after-white-space" };
    GenericFamily default Serif { Serif => "serif", SansSerif => "sans-serif", Monospace => "monospace", Cursive => "cursive", Fantasy => "fantasy", SystemUi => "system-ui" };
    BorderStyle default None { None => "none", Hidden => "hidden", Dotted => "dotted", Dashed => "dashed", Solid => "solid", Double => "double", Groove => "groove", Ridge => "ridge", Inset => "inset", Outset => "outset" };
    Visibility default Visible { Visible => "visible", Hidden => "hidden", Collapse => "collapse" };
    FlexDirection default Row { Row => "row", RowReverse => "row-reverse", Column => "column", ColumnReverse => "column-reverse" };
    FlexWrap default NoWrap { NoWrap => "nowrap", Wrap => "wrap", WrapReverse => "wrap-reverse", Balance => "balance", WrapReverseBalance => "wrap-reverse balance" };
    AlignValue default Normal { Auto => "auto", Normal => "normal", Stretch => "stretch", Start => "start", End => "end", FlexStart => "flow-start", FlexEnd => "flow-end", SelfStart => "self-start", SelfEnd => "self-end", Left => "left", Right => "right", Center => "center", AnchorCenter => "anchor-center", Baseline => "baseline", LastBaseline => "last baseline", SpaceBetween => "space-between", SpaceAround => "space-around", SpaceEvenly => "space-evenly", Legacy => "legacy", LegacyLeft => "legacy left", LegacyRight => "legacy right", LegacyCenter => "legacy center", SafeStart => "safe start", UnsafeStart => "unsafe start", SafeEnd => "safe end", UnsafeEnd => "unsafe end", SafeFlexStart => "safe flow-start", UnsafeFlexStart => "unsafe flow-start", SafeFlexEnd => "safe flow-end", UnsafeFlexEnd => "unsafe flow-end", SafeSelfStart => "safe self-start", UnsafeSelfStart => "unsafe self-start", SafeSelfEnd => "safe self-end", UnsafeSelfEnd => "unsafe self-end", SafeLeft => "safe left", UnsafeLeft => "unsafe left", SafeRight => "safe right", UnsafeRight => "unsafe right", SafeCenter => "safe center", UnsafeCenter => "unsafe center" };
    TableLayoutMode default Auto { Auto => "auto", Fixed => "fixed" };
    BorderCollapse default Separate { Separate => "separate", Collapse => "collapse" };
    CaptionSide default Top { Top => "top", Bottom => "bottom" };
    ListStyleType default Disc { None => "none", Disc => "disc", Circle => "circle", Square => "square", Decimal => "decimal", DecimalLeadingZero => "decimal-leading-zero", LowerRoman => "lower-roman", UpperRoman => "upper-roman", LowerAlpha => "lower-alpha", UpperAlpha => "upper-alpha", LowerGreek => "lower-greek", Armenian => "armenian", Georgian => "georgian", DisclosureOpen => "disclosure-open", DisclosureClosed => "disclosure-closed", Other => "other" };
    BlendMode default Normal { Normal => "normal", Multiply => "multiply", Screen => "screen", Overlay => "overlay", Darken => "darken", Lighten => "lighten", ColorDodge => "color-dodge", ColorBurn => "color-burn", HardLight => "hard-light", SoftLight => "soft-light", Difference => "difference", Exclusion => "exclusion", Hue => "hue", Saturation => "saturation", Color => "color", Luminosity => "luminosity", PlusLighter => "plus-lighter" };
}

identity_ops!(
    AtomId,
    StyleId,
    RareLayoutId,
    PaintStyleId,
    CustomPropsId,
    ExtId,
    FontFamilyId,
    GridStyleId,
    EffectsStyleId,
    ContentId
);

impl FloatSide {
    /// Physical side for layout; logical keywords follow the direction.
    pub fn resolved(self, direction: Direction) -> Self {
        match (self, direction) {
            (Self::InlineStart, Direction::Ltr) | (Self::InlineEnd, Direction::Rtl) => Self::Left,
            (Self::InlineStart, Direction::Rtl) | (Self::InlineEnd, Direction::Ltr) => Self::Right,
            (other, _) => other,
        }
    }
}

impl AlignValue {
    /// The position for layout, without the `safe` or `unsafe` keyword.
    pub fn position(self) -> Self {
        match self {
            Self::SafeStart | Self::UnsafeStart => Self::Start,
            Self::SafeEnd | Self::UnsafeEnd => Self::End,
            Self::SafeFlexStart | Self::UnsafeFlexStart => Self::FlexStart,
            Self::SafeFlexEnd | Self::UnsafeFlexEnd => Self::FlexEnd,
            Self::SafeSelfStart | Self::UnsafeSelfStart => Self::SelfStart,
            Self::SafeSelfEnd | Self::UnsafeSelfEnd => Self::SelfEnd,
            Self::SafeLeft | Self::UnsafeLeft => Self::Left,
            Self::SafeRight | Self::UnsafeRight => Self::Right,
            Self::SafeCenter | Self::UnsafeCenter => Self::Center,
            other => other,
        }
    }
}

impl ClearSide {
    /// Physical side for layout; logical keywords follow the direction.
    pub fn resolved(self, direction: Direction) -> Self {
        match (self, direction) {
            (Self::InlineStart, Direction::Ltr) | (Self::InlineEnd, Direction::Rtl) => Self::Left,
            (Self::InlineStart, Direction::Rtl) | (Self::InlineEnd, Direction::Ltr) => Self::Right,
            (other, _) => other,
        }
    }
}

impl WhiteSpaceCollapse {
    pub fn from_flags(flags: u32) -> Self {
        match (flags >> FLAG_WS_COLLAPSE_SHIFT) & 0b111 {
            1 => Self::Preserve,
            2 => Self::PreserveBreaks,
            3 => Self::BreakSpaces,
            4 => Self::PreserveSpaces,
            _ => Self::Collapse,
        }
    }
}

impl TextWrapMode {
    pub fn from_flags(flags: u32) -> Self {
        if flags & FLAG_WS_NOWRAP != 0 {
            Self::Nowrap
        } else {
            Self::Wrap
        }
    }
}

/// One link in a copy-on-write custom property chain.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CustomPropsEntry {
    pub parent: CustomPropsId,
    pub name: AtomId,
    pub value: Option<AtomId>,
}

/// Taint bit stored in the top bit of a custom property value atom.
pub(crate) const CUSTOM_TAINT: u32 = 1 << 31;

impl CustomPropsEntry {
    pub(crate) fn atom(&self) -> Option<AtomId> {
        self.value.map(|atom| AtomId(atom.0 & !CUSTOM_TAINT))
    }

    pub(crate) fn tainted(&self) -> bool {
        self.value.is_some_and(|atom| atom.0 & CUSTOM_TAINT != 0)
    }
}

impl FieldOps for CustomPropsEntry {
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        self.hash(state);
        true
    }
}

/// Sorted rows of Ext longhands that differ from their initial value.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct ExtStyle(pub Box<[(PropertyId, ExtValue)]>);

impl FieldOps for ExtStyle {
    #[inline(never)]
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        self.hash(state);
        true
    }
}

// Cold item types outside this module keep their own hash stream verbatim.
impl FieldOps for crate::computed::grid::GridStyle {
    #[inline(never)]
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        self.hash(state);
        true
    }
}

impl FieldOps for crate::values::calc::CalcNode {
    #[inline(never)]
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        self.hash(state);
        true
    }
}

/// Visual effects stored in the pool's effects table.
#[derive(Clone, Debug, Default)]
pub struct EffectsStyle {
    pub clip_path: Option<ClipPathSpec>,
    pub box_shadows: Vec<BoxShadow>,
    pub text_shadows: Vec<TextShadow>,
    pub transforms: Vec<TransformOp>,
    pub filters: Vec<FilterOp>,
    pub background_images: Vec<BgImage>,
}

// Inner effects lack Eq/Hash; compare fields and hash canonical float bits.
#[allow(clippy::derivable_impls)]
impl PartialEq for EffectsStyle {
    #[cold]
    #[inline(never)]
    fn eq(&self, other: &Self) -> bool {
        self.box_shadows == other.box_shadows
            && self.text_shadows == other.text_shadows
            && self.transforms == other.transforms
            && self.filters == other.filters
            && self.background_images == other.background_images
            && self.clip_path == other.clip_path
    }
}

impl Eq for EffectsStyle {}

impl FieldOps for EffectsStyle {
    #[cold]
    #[inline(never)]
    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        let _ = self.box_shadows.hash_field(state);
        let _ = self.text_shadows.hash_field(state);
        let _ = self.transforms.hash_field(state);
        let _ = self.filters.hash_field(state);
        let _ = self.background_images.hash_field(state);
        let _ = self.clip_path.hash_field(state);
        true
    }
}

/// Set when font-size tracks a keyword; bits 10, 11 and 14 hold its index.
pub const FLAG_FONT_SIZE_KEYWORD: u32 = 1 << 15;
/// Set when a non-keyword font size still gets the keyword-relative floor.
pub const FLAG_FONT_SIZE_FLOOR: u32 = 1 << 16;
pub const FLAG_FONT_KEYWORD_MASK: u32 =
    FLAG_FONT_SIZE_KEYWORD | FLAG_FONT_SIZE_FLOOR | (0b11 << 10) | (1 << 14);
/// Bits 0..2 hold white-space-collapse; bit 3 is text-wrap-mode nowrap.
pub const FLAG_WS_COLLAPSE_SHIFT: u32 = 0;
pub const FLAG_WS_COLLAPSE_MASK: u32 = 0b111 << FLAG_WS_COLLAPSE_SHIFT;
pub const FLAG_WS_NOWRAP: u32 = 1 << 3;
/// Bits 4..5 hold the color-scheme light/dark flags; bits 8..9 hold none/only.
pub const FLAG_COLOR_SCHEME_SHIFT: u32 = 4;
pub const FLAG_COLOR_SCHEME_MASK: u32 = 0b110011 << FLAG_COLOR_SCHEME_SHIFT;
pub const COLOR_SCHEME_LIGHT: u8 = 1;
pub const COLOR_SCHEME_DARK: u8 = 2;
pub const COLOR_SCHEME_NONE: u8 = 1 << 4;
pub const COLOR_SCHEME_ONLY: u8 = 1 << 5;
/// Set while the element or an ancestor has a zoom other than 1.
pub const FLAG_ZOOMED: u32 = 1 << 27;
/// Set on every resolved box so no element interns to `StyleId::INITIAL`.
pub const FLAG_RESOLVED: u32 = 1 << 30;
/// Set while display is an authored -webkit-box or -webkit-inline-box.
pub const FLAG_WEBKIT_BOX: u32 = 1 << 6;
/// Set when the font-family list is exactly one generic entry.
pub const FLAG_LONE_GENERIC: u32 = 1 << 7;
/// Set on an absolute or fixed box, other than a flex or grid item, whose display was
/// inline-level before it became a block.
pub const FLAG_ORIGINAL_INLINE_LEVEL: u32 = 1 << 31;
/// Set on an in-flow box that is inline-level because it is in a ruby.
pub const FLAG_IN_RUBY: u32 = 1 << 28;

/// Remembered font-size keyword index, or None for an explicit size.
pub fn font_size_keyword(flags: u32) -> Option<u8> {
    if flags & FLAG_FONT_SIZE_KEYWORD == 0 {
        return None;
    }
    Some((((flags >> 10) & 0b11) | ((flags >> 12) & 0b100)) as u8)
}

/// Remember a font-size keyword index, or clear it for an explicit size.
pub fn set_font_size_keyword(flags: &mut u32, keyword: Option<u8>) {
    let index = keyword.map_or(0, u32::from);
    let mut bits = ((index & 0b11) << 10) | ((index & 0b100) << 12);
    if keyword.is_some() {
        bits |= FLAG_FONT_SIZE_KEYWORD;
    }
    *flags = (*flags & !FLAG_FONT_KEYWORD_MASK) | bits;
}

/// Bits copied from the parent box: the properties they encode inherit.
pub(crate) const INHERITED_FLAGS: u32 = FLAG_FONT_KEYWORD_MASK
    | FLAG_LONE_GENERIC
    | FLAG_WS_COLLAPSE_MASK
    | FLAG_WS_NOWRAP
    | FLAG_COLOR_SCHEME_MASK
    | FLAG_ZOOMED
    | (1 << 12)
    | (1 << 13)
    | (1 << 17)
    | (1 << 18)
    | (1 << 19)
    | (1 << 20)
    | (1 << 21)
    | (1 << 22)
    | (1 << 23)
    | (1 << 24)
    | (1 << 25)
    | (1 << 26);

/// Medium keyword, lone generic serif, kerning and ligatures.
const FONT_INITIAL_FLAGS: u32 = FLAG_FONT_SIZE_KEYWORD | (3 << 10) | FLAG_LONE_GENERIC;
pub(crate) const INITIAL_FLAGS: u32 = FONT_INITIAL_FLAGS | (1 << 17) | (1 << 18);

macro_rules! style_struct {
    (
        $(#[$meta:meta])*
        $name:ident {
            $($field:ident: $ty:ty = $default:expr),* $(,)?
        }
    ) => {
        style_struct!(@common $(#[$meta])* $name { $($field: $ty = $default),* });
        style_struct!(@eq_default $name { $($field),* });
        impl FieldOps for $name {
            fn canon_field(&self) -> Self {
                self.canonical()
            }
            #[inline(never)]
            fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
                let mut canonical = true;
                $(canonical &= self.$field.hash_field(state);)*
                canonical
            }
        }
    };
    (
        $(#[$meta:meta])*
        $name:ident { $($field:ident: $ty:ty = $default:expr),* $(,)? }
        hash: |$self_id:ident, $state_id:ident| $hash:block
    ) => {
        style_struct!(@common $(#[$meta])* $name { $($field: $ty = $default),* });
        style_struct!(@eq_default $name { $($field),* });
        impl FieldOps for $name {
            fn canon_field(&self) -> Self {
                self.canonical()
            }
            #[inline(always)]
            fn hash_field<H: Hasher>(&$self_id, $state_id: &mut H) -> bool $hash
        }
    };
    (
        $(#[$meta:meta])*
        $name:ident { $($field:ident: $ty:ty = $default:expr),* $(,)? }
        eq: |$self_id:ident, $other_id:ident| $eq:block
    ) => {
        style_struct!(@common $(#[$meta])* $name { $($field: $ty = $default),* });
        impl PartialEq for $name {
            #[inline(always)]
            fn eq(&$self_id, $other_id: &Self) -> bool $eq
        }
        impl FieldOps for $name {
            fn canon_field(&self) -> Self {
                self.canonical()
            }
            fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
                let mut canonical = true;
                $(canonical &= self.$field.hash_field(state);)*
                canonical
            }
        }
    };
    (
        @eq_default $name:ident { $($field:ident),* $(,)? }
    ) => {
        impl PartialEq for $name {
            #[inline]
            fn eq(&self, other: &Self) -> bool {
                true $(&& self.$field == other.$field)*
            }
        }
    };
    (
        @common $(#[$meta:meta])* $name:ident { $($field:ident: $ty:ty = $default:expr),* $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug)]
        pub struct $name {
            $(pub $field: $ty,)*
        }

        impl Default for $name {
            fn default() -> Self {
                Self::DEFAULT
            }
        }

        impl $name {
            pub(crate) const DEFAULT: Self = Self { $($field: $default,)* };

            pub(crate) fn canonical(self) -> Self {
                Self { $($field: self.$field.canon_field(),)* }
            }
        }

        impl Eq for $name {}
    };
}

style_struct! {
    /// Compact computed style for one box, with cold values interned by id.
    ComputedBox {
        width: LengthPctAuto = LengthPctAuto::Auto, height: LengthPctAuto = LengthPctAuto::Auto,
        margin: [LengthPctAuto; 4] = [LengthPctAuto::Px(0.0); 4],
        padding: [LengthPct; 4] = [LengthPct::Px(0.0); 4],
        border_width: [f32; 4] = [0.0; 4],
        flags: u32 = INITIAL_FLAGS, font_size: f32 = 16.0,
        line_height: LineHeightValue = LineHeightValue::Normal,
        font_family: FontFamilyId = FontFamilyId(0), font_weight: f32 = 400.0,
        rare_layout: RareLayoutId = RareLayoutId(0), paint: PaintStyleId = PaintStyleId(0),
        custom_props: CustomPropsId = CustomPropsId(0), ext: ExtId = ExtId(0),
        font_style: FontStyle = FontStyle::Normal,
        display: DisplayMode = DisplayMode::Inline, position: PositionKind = PositionKind::Static,
        float: FloatSide = FloatSide::None, clear: ClearSide = ClearSide::None,
        box_sizing: BoxSizing = BoxSizing::ContentBox,
        writing_mode: WritingMode = WritingMode::HorizontalTb,
        text_orientation: TextOrientation = TextOrientation::Mixed,
        direction: Direction = Direction::Ltr,
        overflow_x: OverflowMode = OverflowMode::Visible, overflow_y: OverflowMode = OverflowMode::Visible,
        generic_family: GenericFamily = GenericFamily::Serif, text_align: TextAlign = TextAlign::Start,
        white_space: WhiteSpaceMode = WhiteSpaceMode::Normal,
        text_wrap: TextWrapStyle = TextWrapStyle::Auto,
        word_break: WordBreak = WordBreak::Normal, overflow_wrap: OverflowWrap = OverflowWrap::Normal,
        line_break: LineBreakMode = LineBreakMode::Auto,
    }
    hash: |self, state| {
        // Pack the small enum fields and flags into u64 words to cut hasher calls.
        let enums_a = [
            self.display as u8,
            self.position as u8,
            self.float as u8,
            self.clear as u8,
            self.box_sizing as u8,
            self.writing_mode as u8,
            self.text_orientation as u8,
            self.direction as u8,
        ];
        state.write_u64(u64::from_ne_bytes(enums_a));
        let enums_b = [
            self.overflow_x as u8,
            self.overflow_y as u8,
            self.generic_family as u8,
            self.text_align as u8,
            self.white_space as u8,
            self.text_wrap as u8,
            self.word_break as u8,
            self.overflow_wrap as u8,
        ];
        state.write_u64(u64::from_ne_bytes(enums_b));
        let [lo, hi] = self.font_style.fixed.to_ne_bytes();
        state.write_u64(u64::from_ne_bytes([self.line_break as u8, lo, hi, 0, 0, 0, 0, 0]));
        state.write_u64(u64::from(self.font_family.0) | (u64::from(self.rare_layout.0) << 32));
        state.write_u64(u64::from(self.paint.0) | (u64::from(self.custom_props.0) << 32));
        state.write_u64(u64::from(self.ext.0) | (u64::from(self.flags) << 32));
        let mut canonical = true;
        canonical &= write_length_pct_auto(state, &self.width);
        canonical &= write_length_pct_auto(state, &self.height);
        for item in &self.margin {
            canonical &= write_length_pct_auto(state, item);
        }
        for item in &self.padding {
            canonical &= write_length_pct(state, item);
        }
        let [b0, b1, b2, b3] = self.border_width;
        canonical &= write_f32_pair(state, b0, b1);
        canonical &= write_f32_pair(state, b2, b3);
        canonical &= write_f32_pair(state, self.font_size, self.font_weight);
        canonical &= self.line_height.hash_field(state);
        canonical
    }
}

impl ComputedBox {
    /// Used font size, capped after zoom. Keyword-relative sizes are at least 9px times zoom,
    /// unless zero.
    pub fn used_font_size(&self, zoom: f32) -> f32 {
        if self.flags & (FLAG_FONT_SIZE_KEYWORD | FLAG_FONT_SIZE_FLOOR) == 0
            || self.font_size <= 0.0
        {
            return self.font_size.min(MAX_FONT_SIZE_PX);
        }
        self.font_size.max(9.0 * zoom).min(MAX_FONT_SIZE_PX)
    }

    /// Resolved line height in pixels against the used font size, or None for normal.
    pub fn line_height_px(&self, zoom: f32) -> Option<f32> {
        self.line_height.resolve_px(self.used_font_size(zoom))
    }
}

style_struct! {
    /// Cold layout properties stored in the pool's rare table.
    RareLayout {
        inset: [LengthPctAuto; 4] = [LengthPctAuto::Auto; 4],
        min_width: LengthPctAuto = LengthPctAuto::Auto, min_height: LengthPctAuto = LengthPctAuto::Auto,
        max_width: LengthPctAuto = LengthPctAuto::Auto, max_height: LengthPctAuto = LengthPctAuto::Auto,
        aspect_ratio: AspectRatio = AspectRatio::auto(), z_index: Option<i32> = None, order: i32 = 0,
        flex_grow: f32 = 0.0, flex_shrink: f32 = 1.0,
        flex_basis: LengthPctAuto = LengthPctAuto::Auto,
        row_gap: GapValue = GapValue::Normal, column_gap: GapValue = GapValue::Normal,
        border_spacing: (f32, f32) = (0.0, 0.0),
        letter_spacing: LengthPct = LengthPct::Px(0.0), word_spacing: LengthPct = LengthPct::Px(0.0),
        text_indent: LengthPct = LengthPct::Px(0.0), tab_size: TabSize = TabSize::Number(8.0),
        column_width: Option<f32> = None, grid: GridStyleId = GridStyleId(0),
        container_name: FontFamilyId = FontFamilyId(0), color_scheme: FontFamilyId = FontFamilyId(0),
        line_clamp: u32 = 0,
        content: ContentId = ContentId(0), column_count: i32 = 0,
        flex_direction: FlexDirection = FlexDirection::Row, flex_wrap: FlexWrap = FlexWrap::NoWrap,
        align_items: AlignValue = AlignValue::Normal, align_self: AlignValue = AlignValue::Auto,
        align_content: AlignValue = AlignValue::Normal,
        justify_content: AlignValue = AlignValue::Normal,
        justify_items: AlignValue = AlignValue::Normal, justify_self: AlignValue = AlignValue::Auto,
        table_layout: TableLayoutMode = TableLayoutMode::Auto,
        border_collapse: BorderCollapse = BorderCollapse::Separate,
        caption_side: CaptionSide = CaptionSide::Top, text_indent_flags: u8 = 0,
        list_style_type: ListStyleType = ListStyleType::Disc,
        list_style_name: AtomId = AtomId::EMPTY,
        orphans: i32 = 2, widows: i32 = 2, container_type: u8 = 0,
        box_orient_vertical: bool = false,
        zoom: f32 = 1.0, effective_zoom: f32 = 1.0,
    }
}

/// Sentinel stored in `PaintStyle::outline_offset` for the `inset` keyword.
pub(crate) const OUTLINE_OFFSET_INSET: f32 = f32::INFINITY;

style_struct! {
    /// Paint properties stored in the pool's paint table.
    PaintStyle {
        border_radius: [CornerRadius; 4] = [CornerRadius { x: LengthPct::Px(0.0), y: LengthPct::Px(0.0) }; 4],
        opacity: f32 = 1.0, outline_width: f32 = 3.0, outline_offset: f32 = 0.0,
        effects: EffectsStyleId = EffectsStyleId(0),
        color: ColorRef = ColorRef::BLACK, background_color: ColorRef = ColorRef::TRANSPARENT,
        border_color: [ColorRef; 4] = [ColorRef::CURRENT; 4],
        border_style: [BorderStyle; 4] = [BorderStyle::None; 4],
        visibility: Visibility = Visibility::Visible, mix_blend_mode: BlendMode = BlendMode::Normal,
        outline_style: OutlineStyle = OutlineStyle::Style(BorderStyle::None),
        outline_color: ColorRef = ColorRef::CURRENT,
        text_decoration_line: u8 = 0, text_decoration_color: ColorRef = ColorRef::CURRENT,
    }
    eq: |self, other| {
        self.color == other.color
            && self.background_color == other.background_color
            && self.border_color == other.border_color
            && self.border_style == other.border_style
            && self.border_radius[0] == other.border_radius[0]
            && self.border_radius[1] == other.border_radius[1]
            && self.border_radius[2] == other.border_radius[2]
            && self.border_radius[3] == other.border_radius[3]
            && self.opacity == other.opacity
            && self.visibility == other.visibility
            && self.mix_blend_mode == other.mix_blend_mode
            && self.outline_width == other.outline_width
            && self.outline_style == other.outline_style
            && self.outline_color == other.outline_color
            && self.outline_offset == other.outline_offset
            && self.effects == other.effects
            && self.text_decoration_line == other.text_decoration_line
            && self.text_decoration_color == other.text_decoration_color
    }
}

impl RareLayout {
    #[cold]
    #[inline(never)]
    pub(crate) fn inherited_projection(self) -> Self {
        Self {
            letter_spacing: self.letter_spacing,
            word_spacing: self.word_spacing,
            color_scheme: self.color_scheme,
            text_indent: self.text_indent,
            text_indent_flags: self.text_indent_flags,
            tab_size: self.tab_size,
            list_style_type: self.list_style_type,
            list_style_name: self.list_style_name,
            border_collapse: self.border_collapse,
            border_spacing: self.border_spacing,
            caption_side: self.caption_side,
            orphans: self.orphans,
            widows: self.widows,
            effective_zoom: self.effective_zoom,
            ..Self::default()
        }
    }
}

impl PaintStyle {
    pub(crate) fn inherited_projection(self) -> Self {
        Self {
            color: self.color,
            visibility: self.visibility,
            ..Self::default()
        }
    }
}

// Exact compact sizes; a larger value means padding or a bloated field slipped in.
const _: () = assert!(std::mem::size_of::<ComputedBox>() == 196);
const _: () = assert!(std::mem::size_of::<RareLayout>() == 288);
const _: () = assert!(std::mem::size_of::<PaintStyle>() == 152);
const _: () = assert!(std::mem::size_of::<FontStyle>() == 2);
const _: () = assert!(std::mem::size_of::<LengthPct>() == 12);
const _: () = assert!(std::mem::size_of::<LengthPctAuto>() == 12);
const _: () = assert!(std::mem::size_of::<CustomPropsEntry>() == 16);

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<EffectsStyle>() == 272);

#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<EffectsStyle>() <= 224);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computed::{ExtStyle, StylePool};
    use crate::properties::ext::ExtValue;
    use crate::properties::PropertyId;

    #[test]
    fn non_finite_interned_ext_values_are_canonical_and_dedup() {
        let mut pool = StylePool::new();
        let nan = ExtStyle(Box::new([(
            PropertyId::TextUnderlineOffset,
            ExtValue::Px(f32::NAN),
        )]));
        let first = pool.intern_ext(nan.clone());
        assert_eq!(first, pool.intern_ext(nan));
        let zero = ExtStyle(Box::new([(
            PropertyId::TextUnderlineOffset,
            ExtValue::Px(0.0),
        )]));
        assert_eq!(first, pool.intern_ext(zero));
        let one = ExtStyle(Box::new([(
            PropertyId::TextUnderlineOffset,
            ExtValue::Px(1.0),
        )]));
        assert_ne!(first, pool.intern_ext(one));
    }

    #[test]
    fn color_ref_constructors_cannot_forge_tags() {
        let c = ColorRef::from_rgba8(Rgba8([0, 1, 0, 0]));
        assert!(
            !c.is_full(),
            "inline Rgba8 forged full-color index {}",
            c.full_index()
        );
        let cyan = ColorRef::from_rgba8(Rgba8([0, 255, 255, 0]));
        assert!(!cyan.is_current(), "inline Rgba8 forged ColorRef::CURRENT");
        let overflow = ColorRef::from_index(0xFFFF);
        assert!(!overflow.is_current(), "from_index(0xFFFF) forged CURRENT");
        assert!(ColorRef::from_index(0x10000).is_full());
        let top = ColorRef::from_index(0x00FF_FFFF);
        assert!(top.is_full() && !top.is_current());
        assert_eq!(top.full_index(), 0x00FF_FFFE);
        assert_ne!(ColorRef::from_index(0x0100_0000), ColorRef::TRANSPARENT);
        let ordinary = ColorRef::from_rgba8(Rgba8::rgba(1, 2, 3, 255));
        assert_eq!(ordinary.rgba8(), Rgba8::rgba(1, 2, 3, 255));
        assert!(!ordinary.is_full());
    }
}
