// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style field hashing rules.
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;
use std::sync::Arc;
use wave_text::bidi_segment::{LineBreakStrictnessMode, OverflowWrap, WhiteSpaceMode, WordBreak};
use wave_text::fonts::{FontStyle, GenericFamily};

use super::anchor::{AnchorRare, AnchorSide};
use super::content::ContentPiece;
use super::enums::{
    AlignValue, BorderCollapse, BoxSizing, BreakValue, CaptionSide, ClearSide, ColumnFill,
    ColumnSpan, ColumnWrap, DisplayMode, FlexDirection, FlexWrap, FloatSide, IndentedLines,
    ListStyleType, OverflowMode, PositionKind, RubyAlign, RubyOverhang, TableLayoutMode, TextAlign,
    TextOrientation, TextWrapStyle, TextBox, VerticalAlign,
};
use super::font::FontFamilies;
use super::grid::{GridRareStyle, TrackSize};
use super::length::{LengthPct, LengthPctAuto};
use super::rare::{ColdRare, RareBoxStyle};
use super::transform::{DeferredSlot, DeferredTransform};
use crate::geometry::{Direction, WritingMode};
use crate::sand_style::counter_styles::CounterStyleRef;

/// Canonical bits of a float for hashing: both zeros hash alike and every NaN alike.
pub(super) fn hash_f32_bits(value: f32) -> u32 {
    if value == 0.0 {
        0
    } else if value.is_nan() {
        f32::NAN.to_bits()
    } else {
        value.to_bits()
    }
}

/// A float that hashes equal values alike, matching the style equality rules.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HashF32(pub f32);

impl Hash for HashF32 {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_f32_bits(self.0).hash(state);
    }
}

/// Hashes one style field with the same canonical bits as equality.
pub(super) trait StyleHash {
    fn style_hash<H: Hasher>(&self, state: &mut H);
}

impl StyleHash for f32 {
    fn style_hash<H: Hasher>(&self, state: &mut H) {
        HashF32(*self).hash(state);
    }
}

impl StyleHash for (f32, f32) {
    fn style_hash<H: Hasher>(&self, state: &mut H) {
        self.0.style_hash(state);
        self.1.style_hash(state);
    }
}

impl<T: StyleHash> StyleHash for Option<T> {
    fn style_hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Some(value) => {
                1u8.style_hash(state);
                value.style_hash(state);
            }
            None => 0u8.style_hash(state),
        }
    }
}

impl<T: StyleHash + ?Sized> StyleHash for Box<T> {
    fn style_hash<H: Hasher>(&self, state: &mut H) {
        (**self).style_hash(state);
    }
}

impl<T: StyleHash + ?Sized> StyleHash for Arc<T> {
    fn style_hash<H: Hasher>(&self, state: &mut H) {
        (**self).style_hash(state);
    }
}

impl<T: StyleHash> StyleHash for [T] {
    fn style_hash<H: Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        for value in self {
            value.style_hash(state);
        }
    }
}

impl<T: StyleHash, const N: usize> StyleHash for [T; N] {
    fn style_hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().style_hash(state);
    }
}

macro_rules! style_hash_via_hash {
    ($($ty:ty),* $(,)?) => {
        $(impl StyleHash for $ty {
            fn style_hash<H: Hasher>(&self, state: &mut H) {
                Hash::hash(self, state);
            }
        })*
    };
}

style_hash_via_hash! {
    bool, u8, u16, u32, i32, NonZeroU32, String,
    DisplayMode, PositionKind, FloatSide, ClearSide, BoxSizing, OverflowMode,
    TextAlign, AlignValue, FlexDirection, FlexWrap, TableLayoutMode, BorderCollapse,
    CaptionSide, BreakValue, ColumnFill, ColumnWrap, ColumnSpan, ListStyleType,
    TextOrientation, RubyAlign, RubyOverhang, TextWrapStyle, IndentedLines, TextBox,
    WritingMode, Direction, GenericFamily, FontFamilies, LengthPct, LengthPctAuto,
    VerticalAlign, TrackSize, GridRareStyle, AnchorRare, ColdRare, ContentPiece,
    DeferredTransform, DeferredSlot, RareBoxStyle,
}

/// A fieldless style enum that hashes as its discriminant byte.
macro_rules! style_hash_u8 {
    ($($ty:ty),* $(,)?) => {
        $(impl StyleHash for $ty {
            fn style_hash<H: Hasher>(&self, state: &mut H) {
                (*self as u8).hash(state);
            }
        })*
    };
}

style_hash_u8!(
    WhiteSpaceMode,
    WordBreak,
    OverflowWrap,
    LineBreakStrictnessMode
);

impl StyleHash for FontStyle {
    fn style_hash<H: Hasher>(&self, state: &mut H) {
        let (tag, degrees) = match *self {
            Self::Normal => (0u8, 0.0),
            Self::Italic => (1u8, 0.0),
            Self::Oblique(degrees) => (2u8, degrees),
        };
        tag.hash(state);
        HashF32(degrees).hash(state);
    }
}

/// One `Hash` for a style enum: the variant tag, then its fields in declaration order.
macro_rules! style_hash_enum {
    ($name:ident { $($variant:pat => [$($field:ident),*] $tag:expr),* $(,)? }) => {
        impl Hash for $name {
            fn hash<H: Hasher>(&self, state: &mut H) {
                match self {
                    $( $variant => {
                        $tag.style_hash(state);
                        $( $field.style_hash(state); )*
                    } )*
                }
            }
        }
    };
}

style_hash_enum!(VerticalAlign {
    Self::Baseline => [] 0u8,
    Self::Sub => [] 1u8,
    Self::Super => [] 2u8,
    Self::Top => [] 3u8,
    Self::TextTop => [] 4u8,
    Self::Middle => [] 5u8,
    Self::Bottom => [] 6u8,
    Self::TextBottom => [] 7u8,
    Self::Length(px) => [px] 8u8,
    Self::Percent(pct) => [pct] 9u8,
    Self::Calc { px, pct } => [px, pct] 10u8,
    Self::Math(value) => [value] 11u8,
});

style_hash_enum!(LengthPct {
    Self::Px(px) => [px] 0u8,
    Self::Percent(pct) => [pct] 1u8,
    Self::Calc { px, pct } => [px, pct] 2u8,
    Self::MinConstPct { px, pct } => [px, pct] 3u8,
    Self::MaxConstPct { px, pct } => [px, pct] 4u8,
    Self::CalcExpr(index) => [index] 5u8,
});

style_hash_enum!(LengthPctAuto {
    Self::Auto => [] 0u8,
    Self::Px(px) => [px] 1u8,
    Self::Percent(pct) => [pct] 2u8,
    Self::Calc { px, pct } => [px, pct] 3u8,
    Self::MinConstPct { px, pct } => [px, pct] 4u8,
    Self::MaxConstPct { px, pct } => [px, pct] 5u8,
    Self::CalcExpr(index) => [index] 6u8,
    Self::MinContent => [] 7u8,
    Self::MaxContent => [] 8u8,
    Self::FitContent => [] 9u8,
    Self::Stretch => [] 10u8,
    Self::CalcSize { index } => [index] 11u8,
});

style_hash_enum!(TrackSize {
    Self::Px(px) => [px] 0u8,
    Self::Percent(pct) => [pct] 1u8,
    Self::Calc { px, pct } => [px, pct] 2u8,
    Self::Math(math) => [math] 3u8,
    Self::Fr(fr) => [fr] 4u8,
    Self::Auto => [] 5u8,
    Self::MinContent => [] 6u8,
    Self::MaxContent => [] 7u8,
    Self::MinMax(min, max) => [min, max] 8u8,
    Self::FitContent(limit) => [limit] 9u8,
});

style_hash_enum!(AnchorSide {
    Self::Inside => [] 0u8,
    Self::Outside => [] 1u8,
    Self::Top => [] 2u8,
    Self::Right => [] 3u8,
    Self::Bottom => [] 4u8,
    Self::Left => [] 5u8,
    Self::Start => [] 6u8,
    Self::End => [] 7u8,
    Self::SelfStart => [] 8u8,
    Self::SelfEnd => [] 9u8,
    Self::Center => [] 10u8,
    Self::Percent(pct) => [pct] 11u8,
});

style_hash_enum!(ContentPiece {
    Self::String(value) => [value] 0u8,
    Self::Image(url) => [url] 1u8,
    Self::Counter { name, style } => [name, style] 2u8,
    Self::Counters { name, separator, style } => [name, separator, style] 3u8,
    Self::OpenQuote => [] 4u8,
    Self::CloseQuote => [] 5u8,
    Self::NoOpenQuote => [] 6u8,
    Self::NoCloseQuote => [] 7u8,
});

impl StyleHash for CounterStyleRef {
    fn style_hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Name(name) => {
                0u8.style_hash(state);
                name.style_hash(state);
            }
            Self::Symbols { system, symbols } => {
                1u8.style_hash(state);
                (*system as u8).style_hash(state);
                symbols.style_hash(state);
            }
        }
    }
}

impl Hash for ColdRare {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.content_text.style_hash(state);
        self.content_pieces.style_hash(state);
        self.content_none.style_hash(state);
        self.content_image.style_hash(state);
        self.align_self_unsafe.style_hash(state);
        self.justify_self_unsafe.style_hash(state);
        self.safe_align_items.style_hash(state);
        self.safe_align_self.style_hash(state);
        self.safe_align_content.style_hash(state);
        self.safe_justify_content.style_hash(state);
        self.safe_justify_items.style_hash(state);
        self.safe_justify_self.style_hash(state);
        self.will_change_cb.style_hash(state);
        self.will_change_stacking.style_hash(state);
        self.column_fill.style_hash(state);
        self.column_wrap.style_hash(state);
        self.column_span.style_hash(state);
        self.text_overflow_ellipsis.style_hash(state);
        self.clone_decoration.style_hash(state);
        self.contain_intrinsic_width.style_hash(state);
        self.contain_intrinsic_height.style_hash(state);
        self.contain_intrinsic_width_auto.style_hash(state);
        self.contain_intrinsic_height_auto.style_hash(state);
        self.keeps_auto_min.style_hash(state);
        self.hides_baselines.style_hash(state);
    }
}

impl Hash for DeferredTransform {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.sample.style_hash(state);
        self.origin_pct.style_hash(state);
        self.origin_px.style_hash(state);
    }
}

impl Hash for DeferredSlot {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.deferred().is_some().style_hash(state);
        if let Some(deferred) = self.deferred() {
            deferred.style_hash(state);
        }
    }
}
