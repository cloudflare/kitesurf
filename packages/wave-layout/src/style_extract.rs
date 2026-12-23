// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Concrete CSS layout style extraction from Stylo computed values.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;
use std::ops::Deref;
use std::sync::{Arc, OnceLock, RwLock};

use rustc_hash::{FxHashMap, FxHasher};

pub use wave_text::bidi_segment::{LineBreakStrictnessMode, OverflowWrap, WordBreak};
use wave_text::bidi_segment::WhiteSpaceMode;
use wave_text::fonts::{FontStyle, GenericFamily};

use style::counter_style::CounterStyle;
use style::properties::{ComputedValues, LonghandId};
use style::Atom;
use style::values::computed::font::{GenericFontFamily, SingleFontFamily};
use style::values::computed::length::NonNegativeLengthPercentageOrNormal;
use style::values::computed::length_percentage::{CalcLengthPercentage, Unpacked};
use style::values::computed::table::CaptionSide as StyloCaptionSide;
use style::values::computed::{
    AlignmentBaseline, AspectRatio, BaselineShift, Blend, BorderCollapse as StyloBorderCollapse,
    BorderSideWidth, BorderStyle, BoxDecorationBreak, BoxOrient, BoxSizing as StyloBoxSizing,
    BreakBetween, BreakWithin, Clear, ColumnCount, ColumnFill as StyloColumnFill,
    ColumnSpan as StyloColumnSpan, Contain, ContainIntrinsicSize, ContainerType, Content,
    ContentItem, ContentVisibility, DirectionProperty, Display as StyloDisplay, FlexBasis,
    FlexDirection as StyloFlexDirection, FlexWrap as StyloFlexWrap, Float, FontFamily, FontKerning,
    FontStyle as StyloFontStyle, FontVariantLigatures, GridAutoFlow, GridLine as StyloGridLine,
    GridTemplateAreas, GridTemplateComponent, Hyphens, Image, ImplicitGridTracks, Inset, Isolation,
    Length, LengthPercentage, LineBreak as StyloLineBreak, LineClamp, LineHeight,
    ListStylePosition, Margin, MaxSize, NonNegativeLengthOrNumber, Overflow as StyloOverflow,
    OverflowWrap as StyloOverflowWrap, Perspective, PointerEvents, PositionProperty, Rotate, Scale,
    Size, TableLayout as StyloTableLayout, TextAlign as StyloTextAlign, TextAlignLast, TextBoxEdge,
    TextBoxTrim, TextTransform, TextOrientation as StyloTextOrientation, TextWrapMode,
    TextSpacingTrim as StyloTextSpacingTrim, TextWrapStyle as StyloTextWrapStyle,
    TrackList as StyloTrackList, TransformOperation, Translate, Visibility, WhiteSpaceCollapse,
    WillChange, WordBreak as StyloWordBreak, WritingModeProperty, ZIndex,
};
use style::values::computed::ColumnWrap as StyloColumnWrap;
use style::values::computed::basic_shape::ClipPath;
use style::values::generics::box_::BaselineShiftKeyword;
use style::values::generics::length::LengthPercentageOrAuto as StyloLengthPercentageOrAuto;
use style::values::generics::grid::{
    RepeatCount, TrackBreadth, TrackListValue, TrackSize as StyloTrackSize,
};
use style::properties::style_structs::Position;
use style::values::computed::position::{AnchorSide as StyloAnchorSide, PositionAreaAxis};
use style::values::computed::PositionArea as StyloPositionArea;
use style::values::generics::length::AnchorSizeKeyword;
use style::values::generics::position::{AnchorSideKeyword, PreferredRatio, TreeScoped};
use style::values::specified::align::AlignFlags;
use style::values::specified::position::{
    PositionAnchorKeyword, PositionAreaKeyword, PositionAreaTrack,
};
use style::values::DashedIdent;
use style::values::specified::text::{TextEdge, TextEdgeKeyword, TextOverflowSide};
use style::values::CustomIdent;
use style::OwnedSlice;
use style::values::specified::box_::{DisplayInside, DisplayOutside, WillChangeBits};

use crate::geometry::{Direction, WritingMode};

const MAX_REPEAT_TRACKS: usize = 10_000;
const MAX_EXPANDED_TRACKS: usize = 1024;

macro_rules! simple_enums {
    ($( $(#[$meta:meta])* $name:ident default $default:ident { $($variant:ident),* $(,)? } );* $(;)?) => {
        $(
            $(#[$meta])*
            #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
            #[repr(u8)]
            pub enum $name { $($variant),* }
            impl Default for $name { fn default() -> Self { Self::$default } }
        )*
    };
}

macro_rules! map_fn {
    ($name:ident($value:ident: $input:ty $(, $extra:ident: $extra_ty:ty)*) -> $output:ty; $($pattern:pat $(if $guard:expr)? => $result:expr),* $(,)?) => {
        fn $name($value: $input $(, $extra: $extra_ty)*) -> $output {
            match $value { $($pattern $(if $guard)? => $result),* }
        }
    };
}

simple_enums! {
    #[doc = "Outer and inner display mode."] DisplayMode default Inline { None, Contents, Block, Inline, InlineBlock, Flex, InlineFlex, Grid, InlineGrid, Table, InlineTable, TableRowGroup, TableHeaderGroup, TableFooterGroup, TableRow, TableCell, TableColumn, TableColumnGroup, TableCaption, ListItem, FlowRoot, Ruby, BlockRuby, RubyBase, RubyBaseContainer, RubyText, RubyTextContainer };
    #[doc = "CSS `position` value."] PositionKind default Static { Static, Relative, Absolute, Fixed, Sticky };
    #[doc = "Physical float side."] FloatSide default None { None, Left, Right };
    #[doc = "Physical clear side."] ClearSide default None { None, Left, Right, Both };
    #[doc = "Box sizing mode."] BoxSizing default ContentBox { ContentBox, BorderBox };
    #[doc = "Overflow behavior on one axis."] OverflowMode default Visible { Visible, Hidden, Clip, Scroll, Auto };
    #[doc = "CSS `text-align` keyword."] TextAlign default Start { Start, End, Left, Right, Center, Justify };
    #[doc = "Box alignment keyword."] AlignValue default Normal { Auto, Normal, Stretch, Start, End, FlexStart, FlexEnd, SelfStart, SelfEnd, Left, Right, Center, Baseline, LastBaseline, SpaceBetween, SpaceAround, SpaceEvenly };
    #[doc = "Flex main axis direction."] FlexDirection default Row { Row, RowReverse, Column, ColumnReverse };
    #[doc = "Flex line wrapping mode."] FlexWrap default NoWrap { NoWrap, Wrap, WrapReverse };
    #[doc = "Table layout algorithm."] TableLayoutMode default Auto { Auto, Fixed };
    #[doc = "Border collapse model."] BorderCollapse default Separate { Separate, Collapse };
    #[doc = "Table caption side."] CaptionSide default Top { Top, Bottom };
    #[doc = "Fragmentation break behavior."] BreakValue default Auto { Auto, Avoid, Always, Page, Column };
    #[doc = "Multi-column fill mode."] ColumnFill default Balance { Balance, Auto };
    #[doc = "Multi-column wrapping mode."] ColumnWrap default Auto { Auto, Nowrap, Wrap };
    #[doc = "Whether an element spans all columns."] ColumnSpan default None { None, All };
    #[doc = "List marker style."] ListStyleType default Disc { None, Disc, Circle, Square, Decimal, DecimalLeadingZero, LowerRoman, UpperRoman, LowerAlpha, UpperAlpha, LowerGreek, Armenian, Georgian, DisclosureOpen, DisclosureClosed, Other };
    #[doc = "CSS `text-orientation` value."] TextOrientation default Mixed { Mixed, Upright, Sideways };
    #[doc = "CSS `ruby-align` value."] RubyAlign default SpaceAround { Start, Center, SpaceBetween, SpaceAround };
    #[doc = "CSS `ruby-overhang` value."] RubyOverhang default Auto { Auto, Spaces, None };
    #[doc = "CSS `text-wrap-style` value."] TextWrapStyle default Auto { Auto, Balance, Pretty };
    #[doc = "The lines that `text-indent` applies to."] IndentedLines default First { First, EachFirst, Hanging, HangingEachFirst };
    #[doc = "Over edge metric for `text-box-edge`."] OverEdge default Text { Text, Cap, Ex };
    #[doc = "Under edge metric for `text-box-edge`."] UnderEdge default Text { Text, Alphabetic };
}

impl IndentedLines {
    fn new(hanging: bool, each_line: bool) -> Self {
        match (hanging, each_line) {
            (false, false) => Self::First,
            (false, true) => Self::EachFirst,
            (true, false) => Self::Hanging,
            (true, true) => Self::HangingEachFirst,
        }
    }

    /// Whether a line after a forced break counts as a first line.
    pub(crate) fn is_each_line(self) -> bool {
        matches!(self, Self::EachFirst | Self::HangingEachFirst)
    }

    /// Whether the indented lines are the ones that are not first.
    pub(crate) fn is_hanging(self) -> bool {
        matches!(self, Self::Hanging | Self::HangingEachFirst)
    }
}

impl BreakValue {
    pub(crate) fn is_forced_in_columns(self) -> bool {
        matches!(self, Self::Always | Self::Page | Self::Column)
    }
}

/// `text-box-trim` flags and the `text-box-edge` metrics of a box, in one byte.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct TextBox(u8);

impl TextBox {
    const TRIM_START: u8 = 1;
    const TRIM_END: u8 = 1 << 1;
    const CAP: u8 = 1 << 2;
    const EX: u8 = 1 << 3;
    const ALPHABETIC: u8 = 1 << 4;

    pub fn new(trim_start: bool, trim_end: bool, over: OverEdge, under: UnderEdge) -> Self {
        let over = match over {
            OverEdge::Text => 0,
            OverEdge::Cap => Self::CAP,
            OverEdge::Ex => Self::EX,
        };
        let under = match under {
            UnderEdge::Text => 0,
            UnderEdge::Alphabetic => Self::ALPHABETIC,
        };
        Self(u8::from(trim_start) | (u8::from(trim_end) << 1) | over | under)
    }

    pub fn trim_start(self) -> bool {
        self.0 & Self::TRIM_START != 0
    }

    pub fn trim_end(self) -> bool {
        self.0 & Self::TRIM_END != 0
    }

    pub fn over(self) -> OverEdge {
        match self.0 & (Self::CAP | Self::EX) {
            Self::CAP => OverEdge::Cap,
            Self::EX => OverEdge::Ex,
            _ => OverEdge::Text,
        }
    }

    pub fn under(self) -> UnderEdge {
        if self.0 & Self::ALPHABETIC != 0 {
            UnderEdge::Alphabetic
        } else {
            UnderEdge::Text
        }
    }

    /// The same edges without the trim flags, for a derived box.
    #[inline]
    pub fn without_trim(self) -> Self {
        Self(self.0 & !(Self::TRIM_START | Self::TRIM_END))
    }
}

/// Vertical alignment of inline content relative to the line box.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum VerticalAlign {
    #[default]
    Baseline,
    Sub,
    Super,
    Top,
    TextTop,
    Middle,
    Bottom,
    TextBottom,
    Length(f32),
    Percent(f32),
    Calc {
        px: f32,
        pct: f32,
    },
}

/// Bit flags packing boolean layout triggers on [`BoxStyle`].
pub const FLAG_HAS_INLINE_EDGES: u32 = 1 << 0;
pub const FLAG_HAS_TRANSFORM: u32 = 1 << 1;
pub const FLAG_HAS_BACKDROP_FILTER: u32 = 1 << 2;
pub const FLAG_HAS_FILTER: u32 = 1 << 3;
pub const FLAG_HAS_ISOLATION: u32 = 1 << 4;
pub const FLAG_HAS_MIX_BLEND_MODE: u32 = 1 << 5;
pub const FLAG_HAS_CLIP_PATH: u32 = 1 << 6;
pub const FLAG_HAS_MASK: u32 = 1 << 7;
pub const FLAG_HAS_PERSPECTIVE: u32 = 1 << 8;
pub const FLAG_HAS_WILL_CHANGE_CB: u32 = 1 << 9;
pub const FLAG_HAS_CONTAIN_CB: u32 = 1 << 10;
pub const FLAG_HAS_WILL_CHANGE_STACKING: u32 = 1 << 11;
pub const FLAG_CLIPS_PAINT_CONTAIN: u32 = 1 << 12;
pub const FLAG_ASPECT_RATIO_AUTO: u32 = 1 << 13;
pub const FLAG_INLINE_LIST_ITEM: u32 = 1 << 14;
pub const FLAG_ORIGINAL_INLINE_LEVEL: u32 = 1 << 15;
pub const FLAG_IS_SIZE_CONTAINER: u32 = 1 << 16;
pub const FLAG_SAFE_ALIGN_ITEMS: u32 = 1 << 17;
pub const FLAG_SAFE_ALIGN_SELF: u32 = 1 << 18;
pub const FLAG_SAFE_ALIGN_CONTENT: u32 = 1 << 19;
pub const FLAG_SAFE_JUSTIFY_CONTENT: u32 = 1 << 20;
pub const FLAG_SAFE_JUSTIFY_ITEMS: u32 = 1 << 21;
pub const FLAG_SAFE_JUSTIFY_SELF: u32 = 1 << 22;
pub const FLAG_TEXT_TRANSFORM_UPPERCASE: u32 = 1 << 23;
pub const FLAG_TEXT_TRANSFORM_LOWERCASE: u32 = 1 << 24;
pub const FLAG_TEXT_TRANSFORM_CAPITALIZE: u32 = 1 << 25;
pub const FLAG_TEXT_SPACING_TRIM_NONE: u32 = 1 << 26;
pub const FLAG_HAS_INLINE_SIZE_CONTAINMENT: u32 = 1 << 27;
pub const FLAG_COLUMN_GAP_NORMAL: u32 = 1 << 28;
pub const FLAG_ROW_GAP_NORMAL: u32 = 1 << 29;
pub const FLAG_HAS_SIZE_CONTAINMENT: u32 = 1 << 30;
pub const FLAG_SKIPS_CONTENTS: u32 = 1 << 31;
const INHERITED_TEXT_TRANSFORM_FLAGS: u32 = FLAG_TEXT_TRANSFORM_UPPERCASE
    | FLAG_TEXT_TRANSFORM_LOWERCASE
    | FLAG_TEXT_TRANSFORM_CAPITALIZE
    | FLAG_TEXT_SPACING_TRIM_NONE;

/// Length or percentage resolved against an optional percentage basis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LengthPct {
    Px(f32),
    Percent(f32),
    Calc { px: f32, pct: f32 },
    MinConstPct { px: f32, pct: f32 },
    MaxConstPct { px: f32, pct: f32 },
    CalcExpr(u32),
}

impl Default for LengthPct {
    fn default() -> Self {
        Self::Px(0.0)
    }
}

/// Largest finite used length; infinite `calc()` results clamp to it.
const MAX_USED_LENGTH: f32 = 33_554_432.0;

fn clamp_used_length(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(-MAX_USED_LENGTH, MAX_USED_LENGTH)
    }
}

/// A length as layout adds it up: whole 1/64 px, cut towards zero.
pub(crate) fn layout_length(value: f32) -> f32 {
    (clamp_used_length(value) * 64.0).trunc() / 64.0
}

/// `pct` is a fraction such as `0.29`, which can put a whole result just below its value and get
/// it cut. The percentage as written, with five decimals, does not.
pub(crate) fn percent_of(basis: f32, pct: f32) -> f32 {
    let percent = (f64::from(pct) * 1e7).round_ties_even() / 1e5;
    basis * percent as f32 / 100.0
}

impl LengthPct {
    /// Resolve against a percentage basis in pixels. Pixels are stored rounded to 1/64.
    pub fn resolve(self, basis: f32) -> f32 {
        match self {
            Self::Px(px) => px,
            value => value.resolve_computed(basis),
        }
    }

    #[inline(never)]
    fn resolve_computed(self, basis: f32) -> f32 {
        layout_length(match self {
            Self::Percent(pct) => percent_of(basis, pct),
            Self::Calc { px, pct } => px + percent_of(basis, pct),
            Self::MinConstPct { px, pct } => px.min(percent_of(basis, pct)),
            Self::MaxConstPct { px, pct } => px.max(percent_of(basis, pct)),
            Self::CalcExpr(index) => resolve_calc_expr(index, basis),
            Self::Px(px) => px,
        })
    }

    /// Resolve against an optional basis, treating percentages as zero when absent.
    pub fn resolve_or_zero(self, basis: Option<f32>) -> f32 {
        match self {
            Self::Px(px) => px,
            value => basis.map_or(0.0, |basis| value.resolve_computed(basis)),
        }
    }
}

/// The basis of a `calc-size()` expression.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum CalcSizeBasis {
    #[default]
    Auto,
    MinContent,
    MaxContent,
    FitContent,
    Stretch,
    LengthPct(LengthPct),
}

/// The payload of a `calc-size()` value, interned to keep `LengthPctAuto` small.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CalcSizeData {
    basis: CalcSizeBasis,
    size_coeff: f32,
    px: f32,
    pct: f32,
}

/// Auto, length-percentage, or intrinsic sizing keyword.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LengthPctAuto {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
    Calc {
        px: f32,
        pct: f32,
    },
    MinConstPct {
        px: f32,
        pct: f32,
    },
    MaxConstPct {
        px: f32,
        pct: f32,
    },
    CalcExpr(u32),
    MinContent,
    MaxContent,
    FitContent,
    Stretch,
    CalcSize {
        index: u32,
    },
}

impl DisplayMode {
    /// Whether an element with this display is spread over lines and has no fragment of its own.
    pub(crate) fn is_inline_element(self) -> bool {
        matches!(self, Self::Inline | Self::Ruby)
    }

    /// Whether this is an inline part of a ruby.
    pub fn is_ruby_part(self) -> bool {
        matches!(
            self,
            Self::Ruby
                | Self::RubyBase
                | Self::RubyBaseContainer
                | Self::RubyText
                | Self::RubyTextContainer
        )
    }
}

impl LengthPctAuto {
    /// Resolve against an optional percentage basis; auto and keywords yield `None`.
    pub fn resolve(self, basis: Option<f32>) -> Option<f32> {
        match self {
            Self::Auto
            | Self::Stretch
            | Self::MinContent
            | Self::MaxContent
            | Self::FitContent
            | Self::CalcSize { .. } => None,
            Self::Px(px) => Some(px),
            value => basis.map(|basis| value.resolve_computed(basis)),
        }
    }

    #[inline(never)]
    fn resolve_computed(self, basis: f32) -> f32 {
        layout_length(match self {
            Self::Percent(pct) => percent_of(basis, pct),
            Self::Calc { px, pct } => px + percent_of(basis, pct),
            Self::MinConstPct { px, pct } => px.min(percent_of(basis, pct)),
            Self::MaxConstPct { px, pct } => px.max(percent_of(basis, pct)),
            Self::CalcExpr(index) => resolve_calc_expr(index, basis),
            _ => 0.0,
        })
    }

    /// Resolve a `calc-size()` sum against an already resolved basis value.
    pub fn resolve_calc_size(self, basis_value: f32, pct_basis: Option<f32>) -> Option<f32> {
        let Self::CalcSize { index } = self else {
            return None;
        };
        let data = calc_size_data(index)?;
        let pct_term = data.pct * pct_basis.unwrap_or(0.0);
        Some(layout_length(
            data.size_coeff * basis_value + data.px + pct_term,
        ))
    }

    /// Whether this is `calc-size(auto, ...)`, which sizes as `auto` before its sum.
    pub fn is_auto_basis_calc(self) -> bool {
        let Self::CalcSize { index } = self else {
            return false;
        };
        calc_size_data(index).is_some_and(|data| data.basis == CalcSizeBasis::Auto)
    }

    /// Whether this is `stretch` or a `calc-size()` with `stretch` as its basis.
    pub fn has_stretch_basis(self) -> bool {
        match self {
            Self::Stretch => true,
            Self::CalcSize { index } => {
                calc_size_data(index).is_some_and(|data| data.basis == CalcSizeBasis::Stretch)
            }
            _ => false,
        }
    }

    /// The content size of a value with a `stretch` basis, with a `calc-size()` sum applied.
    pub fn stretch_size(self, room: f32, pct_basis: Option<f32>) -> Option<f32> {
        if !self.has_stretch_basis() {
            return None;
        }
        if self == Self::Stretch {
            return Some(room);
        }
        self.calc_size_basis(0.0, 0.0, room, pct_basis)
    }

    /// Whether the value takes the `auto` size in its context.
    pub fn is_auto_sizing(self) -> bool {
        self.is_auto() || self.is_auto_basis_calc()
    }

    /// Whether the value names an intrinsic size or a `calc-size()` with one as its basis.
    pub fn is_intrinsic_size(self) -> bool {
        matches!(self, Self::MinContent | Self::MaxContent | Self::FitContent)
            || (matches!(self, Self::CalcSize { .. }) && !self.is_auto_basis_calc())
    }

    /// The content size after a `calc-size(auto, ...)` sum is applied to the `auto` content size.
    pub fn calc_size_auto(
        self,
        content: f32,
        extra: f32,
        sizing: BoxSizing,
        pct_basis: Option<f32>,
    ) -> f32 {
        if !self.is_auto_basis_calc() || !content.is_finite() {
            return content;
        }
        let basis = match sizing {
            BoxSizing::BorderBox => content + extra,
            BoxSizing::ContentBox => content,
        };
        let Some(resolved) = self.resolve_calc_size(basis, pct_basis) else {
            return content;
        };
        match sizing {
            BoxSizing::BorderBox => (resolved - extra).max(0.0),
            BoxSizing::ContentBox => resolved.max(0.0),
        }
    }

    /// The `auto` limit result with a `calc-size(auto, ...)` sum applied to it.
    pub fn calc_size_auto_limit(
        self,
        auto_value: f32,
        extra: f32,
        sizing: BoxSizing,
        pct_basis: Option<f32>,
    ) -> f32 {
        if self.is_auto_basis_calc() {
            self.calc_size_auto(auto_value, extra, sizing, pct_basis)
        } else {
            auto_value
        }
    }

    /// Resolve a `calc-size()` value from intrinsic sizes and the available inline space.
    pub fn calc_size_basis(
        self,
        min_content: f32,
        max_content: f32,
        available: f32,
        pct_basis: Option<f32>,
    ) -> Option<f32> {
        let Self::CalcSize { index } = self else {
            return None;
        };
        let data = calc_size_data(index)?;
        let basis_value = match data.basis {
            CalcSizeBasis::Auto | CalcSizeBasis::Stretch => available,
            CalcSizeBasis::MinContent => min_content,
            CalcSizeBasis::MaxContent => max_content,
            CalcSizeBasis::FitContent => max_content.min(available).max(min_content),
            CalcSizeBasis::LengthPct(lp) => lp.resolve_or_zero(pct_basis),
        };
        self.resolve_calc_size(basis_value, pct_basis)
    }

    /// Whether the content alone decides a block size with this value.
    pub fn fits_content(self) -> bool {
        self.is_auto_basis_calc()
            || matches!(
                self,
                Self::Auto | Self::MinContent | Self::MaxContent | Self::FitContent
            )
    }

    /// Whether this value is the CSS `auto` keyword.
    pub fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }

    /// Whether the value contains a percentage component.
    pub fn has_percentage(self) -> bool {
        match self {
            Self::Percent(_)
            | Self::Calc { .. }
            | Self::MinConstPct { .. }
            | Self::MaxConstPct { .. }
            | Self::CalcExpr(_) => true,
            Self::CalcSize { index } => calc_size_data(index).is_some_and(|data| {
                data.pct != 0.0
                    || matches!(
                        data.basis,
                        CalcSizeBasis::LengthPct(
                            LengthPct::Percent(_)
                                | LengthPct::Calc { .. }
                                | LengthPct::MinConstPct { .. }
                                | LengthPct::MaxConstPct { .. }
                                | LengthPct::CalcExpr(_)
                        )
                    )
            }),
            _ => false,
        }
    }

    fn from_lp(lp: &LengthPercentage) -> Self {
        match length_pct(lp) {
            LengthPct::Px(px) => Self::Px(px),
            LengthPct::Percent(pct) => Self::Percent(pct),
            LengthPct::Calc { px, pct } => Self::Calc { px, pct },
            LengthPct::MinConstPct { px, pct } => Self::MinConstPct { px, pct },
            LengthPct::MaxConstPct { px, pct } => Self::MaxConstPct { px, pct },
            LengthPct::CalcExpr(index) => Self::CalcExpr(index),
        }
    }
}

/// Grid track sizing function.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TrackSize {
    Px(f32),
    Percent(f32),
    Calc {
        px: f32,
        pct: f32,
    },
    /// A `min()`, `max()` or `clamp()` that depends on a percentage.
    Math(LengthPct),
    Fr(f32),
    #[default]
    Auto,
    MinContent,
    MaxContent,
    MinMax(Box<TrackSize>, Box<TrackSize>),
    FitContent(LengthPct),
}

/// Grid line placement.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum GridLine {
    #[default]
    Auto,
    Line(i16),
    Span(u16),
}

/// Grid template track list.
#[derive(Clone, Debug, PartialEq)]
pub enum GridTrackList {
    Tracks(Vec<TrackSize>),
    AutoRepeat {
        auto_fit: bool,
        before: Vec<TrackSize>,
        repeated: Vec<TrackSize>,
        after: Vec<TrackSize>,
    },
    Subgrid,
}

impl Default for GridTrackList {
    fn default() -> Self {
        Self::Tracks(Vec::new())
    }
}

/// One entry of a CSS `font-family` list in declaration order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontFamilyEntry {
    Named(Arc<str>),
    Generic(GenericFamily),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FontStyleData {
    families: Box<[FontFamilyEntry]>,
    variant_caps: FontVariantCapsMode,
    feature_settings: Box<[([u8; 4], u32)]>,
}

/// Font family list plus the caps and feature settings that shape its text.
#[derive(Clone, Debug, Default)]
pub struct FontFamilies(Option<Arc<FontStyleData>>);

impl FontFamilies {
    pub fn new(
        families: Vec<FontFamilyEntry>,
        variant_caps: FontVariantCapsMode,
        feature_settings: Vec<([u8; 4], u32)>,
    ) -> Self {
        if families.is_empty()
            && variant_caps == FontVariantCapsMode::Normal
            && feature_settings.is_empty()
        {
            return Self(None);
        }
        Self(Some(Arc::new(FontStyleData {
            families: families.into_boxed_slice(),
            variant_caps,
            feature_settings: feature_settings.into_boxed_slice(),
        })))
    }

    pub fn variant_caps(&self) -> FontVariantCapsMode {
        self.0
            .as_ref()
            .map_or(FontVariantCapsMode::Normal, |data| data.variant_caps)
    }

    pub fn feature_settings(&self) -> &[([u8; 4], u32)] {
        self.0
            .as_ref()
            .map_or(&[], |data| data.feature_settings.as_ref())
    }
}

impl Deref for FontFamilies {
    type Target = [FontFamilyEntry];

    fn deref(&self) -> &[FontFamilyEntry] {
        self.0.as_ref().map_or(&[], |data| data.families.as_ref())
    }
}

impl PartialEq for FontFamilies {
    fn eq(&self, other: &Self) -> bool {
        self.variant_caps() == other.variant_caps()
            && self.feature_settings() == other.feature_settings()
            && self.deref() == other.deref()
    }
}

impl Eq for FontFamilies {}

impl From<Vec<FontFamilyEntry>> for FontFamilies {
    fn from(families: Vec<FontFamilyEntry>) -> Self {
        Self::new(families, FontVariantCapsMode::Normal, Vec::new())
    }
}

/// The most image pieces one `content` value can keep.
pub const MAX_CONTENT_IMAGES: usize = 64;

/// One evaluated piece of a CSS `content` property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentPiece {
    String(String),
    Image(String),
    Counter {
        name: String,
        style: CounterStyle,
    },
    Counters {
        name: String,
        separator: String,
        style: CounterStyle,
    },
    OpenQuote,
    CloseQuote,
    NoOpenQuote,
    NoCloseQuote,
}

/// One named grid area, with 1-based start/end line ranges.
#[derive(Clone, Debug, PartialEq)]
pub struct GridArea {
    pub name: String,
    pub col_start: u32,
    pub col_end: u32,
    pub row_start: u32,
    pub row_end: u32,
}

/// Line names for one grid axis, kept per repeat group until expanded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridLineNameList {
    pub auto_repeat: bool,
    pub auto_fit: bool,
    pub subgrid: bool,
    pub before: Vec<Vec<String>>,
    pub repeated: Vec<Vec<String>>,
    pub after: Vec<Vec<String>>,
}

/// A named grid line placement with an optional occurrence number or span.
#[derive(Clone, Debug, PartialEq)]
pub struct NamedGridLine {
    pub name: String,
    pub line_num: i16,
    pub is_span: bool,
}

/// Cold grid metadata kept out of line to keep [`BoxStyle`] small.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridRareStyle {
    pub col_names: GridLineNameList,
    pub row_names: GridLineNameList,
    pub areas: Vec<GridArea>,
    /// Columns and rows of the area template, counting cells that name no area.
    pub area_extent: (u16, u16),
    pub auto_columns: Vec<TrackSize>,
    pub auto_rows: Vec<TrackSize>,
    pub col_start: Option<NamedGridLine>,
    pub col_end: Option<NamedGridLine>,
    pub row_start: Option<NamedGridLine>,
    pub row_end: Option<NamedGridLine>,
}

/// Which side of the anchor an `anchor()` function asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorSide {
    Inside,
    Outside,
    Top,
    Right,
    Bottom,
    Left,
    Start,
    End,
    SelfStart,
    SelfEnd,
    Center,
    /// A percentage between the axis's start and end sides.
    Percent(f32),
}

/// Which size of the anchor an `anchor-size()` function asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnchorSizeKind {
    /// No keyword: the axis of the property the function is used in.
    PropertyAxis,
    Width,
    Height,
    Block,
    Inline,
    SelfBlock,
    SelfInline,
}

/// What an `anchor()` or `anchor-size()` function reads from its anchor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorFnKind {
    Side(AnchorSide),
    Size(AnchorSizeKind),
}

/// An `anchor()` or `anchor-size()` function kept for layout-time resolution.
#[derive(Clone, Debug, PartialEq)]
pub struct AnchorFn {
    /// The anchor name, or `None` for the default anchor of `position-anchor`.
    pub name: Option<Atom>,
    pub kind: AnchorFnKind,
    /// The fallback length, or `None` when the property keeps its initial value.
    pub fallback: Option<LengthPctAuto>,
}

/// One axis of `position-area`: which track around the anchor the box spans.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AreaTrack {
    Start,
    Center,
    End,
    SpanStart,
    SpanEnd,
    SpanAll,
}

/// `position-area` resolved to the two physical axes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AnchorArea {
    pub inline_track: AreaTrack,
    pub block_track: AreaTrack,
}

/// Anchor properties kept for layout-time resolution, out of line on [`BoxStyle`].
#[derive(Clone, Debug, PartialEq)]
pub struct AnchorRare {
    /// Anchor functions of top, right, bottom, and left.
    pub insets: [Option<AnchorFn>; 4],
    /// Anchor functions of margin top, right, bottom, and left.
    pub margins: [Option<AnchorFn>; 4],
    /// Anchor functions of width and height.
    pub sizes: [Option<AnchorFn>; 2],
    /// The names this box is an anchor for.
    pub names: Box<[Atom]>,
    /// The names `anchor-scope` scopes to this box's subtree.
    pub scope: Box<[Atom]>,
    pub scope_all: bool,
    /// The `position-anchor` name, when it names one.
    pub default_anchor: Option<Atom>,
    pub area: Option<AnchorArea>,
    pub justify_anchor_center: bool,
    pub align_anchor_center: bool,
}

impl AnchorRare {
    /// Whether the box is placed or sized by an anchor. One that only is an anchor, or limits who
    /// sees the ones in it, looks the same without that.
    pub fn refers_to_anchor(&self) -> bool {
        self.default_anchor.is_some()
            || self.insets.iter().any(Option::is_some)
            || self.margins.iter().any(Option::is_some)
            || self.sizes.iter().any(Option::is_some)
    }
}

/// Cold style fields stored out of line so [`BoxStyle`] stays compact and cheap to clone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RareBoxStyle {
    pub transform: Option<[f32; 6]>,
    pub transform_perspective: Option<Box<[f32; 16]>>,
    pub transform_origin_pct: [f32; 2],
    pub content_text: Option<String>,
    pub content_pieces: Box<[ContentPiece]>,
    pub content_none: bool,
    pub content_image: bool,
    pub align_content_unsafe: bool,
    pub align_self_unsafe: bool,
    pub justify_self_unsafe: bool,
    pub grid: Option<Box<GridRareStyle>>,
    pub column_count: u16,
    pub column_width: Option<f32>,
    pub column_height: Option<f32>,
    pub column_fill: ColumnFill,
    pub column_wrap: ColumnWrap,
    pub column_span: ColumnSpan,
    pub text_overflow_ellipsis: bool,
    /// `box-decoration-break: clone`: every line fragment gets both inline edges.
    pub clone_decoration: bool,
    /// How `<center>` and the `align` attributes align the block-level children: `Left`, `Center`
    /// or `Right`.
    pub block_align: Option<AlignValue>,
    pub contain_intrinsic_width: Option<f32>,
    pub contain_intrinsic_height: Option<f32>,
    /// Whether the width or height uses the `auto` keyword, which remembers the last size.
    pub contain_intrinsic_width_auto: bool,
    pub contain_intrinsic_height_auto: bool,
    /// Whether the automatic minimum of a flex item holds next to `min-width` and `min-height`.
    pub keeps_auto_min: [bool; 2],
    /// Whether layout containment hides the baselines inside the box.
    pub hides_baselines: bool,
    pub anchor: Option<Box<AnchorRare>>,
}

/// Deferred transform coefficients in border-box width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeferredTransform {
    c: [f32; 16],
    w: [f32; 16],
    h: [f32; 16],
    is_3d: bool,
    origin_pct: [f32; 2],
    origin_px: [f32; 2],
}

/// Resolved state for a transform deferred until the used box size is known.
#[derive(Clone)]
struct TransformState {
    deferred: DeferredTransform,
    resolved: Cell<Option<[f32; 6]>>,
    resolved_perspective: Cell<Option<[f32; 16]>>,
    origin_pct: Cell<[f32; 2]>,
}

thread_local! {
    static DEFERRED_TRANSFORMS: RefCell<FxHashMap<usize, TransformState>> =
        RefCell::new(FxHashMap::default());
}

impl Drop for RareBoxStyle {
    fn drop(&mut self) {
        let key = self as *const RareBoxStyle as usize;
        let _ = DEFERRED_TRANSFORMS.try_with(|map| {
            map.borrow_mut().remove(&key);
        });
    }
}

/// Concrete layout style values for one box.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxStyle {
    pub display: DisplayMode,
    pub position: PositionKind,
    pub float: FloatSide,
    pub clear: ClearSide,
    pub box_sizing: BoxSizing,
    pub writing_mode: WritingMode,
    pub text_orientation: TextOrientation,
    pub direction: Direction,
    pub width: LengthPctAuto,
    pub height: LengthPctAuto,
    pub min_width: LengthPctAuto,
    pub min_height: LengthPctAuto,
    pub max_width: LengthPctAuto,
    pub max_height: LengthPctAuto,
    pub aspect_ratio: Option<f32>,
    pub margin: [LengthPctAuto; 4],
    pub padding: [LengthPct; 4],
    pub border: [f32; 4],
    pub inset: [LengthPctAuto; 4],
    pub overflow_x: OverflowMode,
    pub overflow_y: OverflowMode,
    pub z_index: Option<i32>,
    pub opacity: f32,
    pub flags: u32,
    pub order: i32,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: LengthPctAuto,
    pub align_items: AlignValue,
    pub align_self: AlignValue,
    pub align_content: AlignValue,
    pub justify_content: AlignValue,
    pub justify_items: AlignValue,
    pub justify_self: AlignValue,
    pub row_gap: LengthPct,
    pub column_gap: LengthPct,
    pub grid_template_columns: GridTrackList,
    pub grid_template_rows: GridTrackList,
    pub grid_auto_columns: TrackSize,
    pub grid_auto_rows: TrackSize,
    pub grid_auto_flow_column: bool,
    pub grid_auto_flow_dense: bool,
    pub grid_column: (GridLine, GridLine),
    pub grid_row: (GridLine, GridLine),
    pub table_layout: TableLayoutMode,
    pub border_collapse: BorderCollapse,
    pub border_spacing: (f32, f32),
    pub caption_side: CaptionSide,
    pub font_size: f32,
    pub line_height: Option<f32>,
    pub font_families: FontFamilies,
    pub generic_family: GenericFamily,
    pub font_weight: f32,
    pub font_style: FontStyle,
    pub font_stretch: f32,
    pub font_kerning: bool,
    pub font_ligatures: bool,
    pub text_align: TextAlign,
    /// How the last line and lines with a forced break are aligned, unless that is `auto`.
    pub text_align_last: Option<TextAlign>,
    pub white_space: WhiteSpaceMode,
    /// How lines are distributed in the block, as `text-wrap-style` asks.
    pub text_wrap: TextWrapStyle,
    pub text_indent: LengthPct,
    pub indented_lines: IndentedLines,
    pub word_break: WordBreak,
    pub overflow_wrap: OverflowWrap,
    pub line_break: LineBreakStrictnessMode,
    /// `hyphens: none`, which also turns off the breaks at soft hyphens.
    pub hyphens_none: bool,
    pub orphans: u8,
    pub widows: u8,
    pub vertical_align: VerticalAlign,
    pub tab_size: f32,
    pub tab_size_is_length: bool,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub visibility_hidden: bool,
    pub pointer_events_none: bool,
    pub list_style_type: ListStyleType,
    pub list_style_inside: bool,
    /// Whether ruby annotations go under their base.
    pub ruby_under: bool,
    /// How ruby base and annotation content is aligned within their box.
    pub ruby_align: RubyAlign,
    pub ruby_overhang: RubyOverhang,
    pub rare: Option<Arc<RareBoxStyle>>,
    pub line_clamp: Option<NonZeroU32>,
    pub text_box: TextBox,
    pub break_before: BreakValue,
    pub break_after: BreakValue,
    pub break_inside: BreakValue,
}

impl Default for BoxStyle {
    fn default() -> Self {
        Self {
            display: DisplayMode::Inline,
            position: PositionKind::Static,
            float: FloatSide::None,
            clear: ClearSide::None,
            box_sizing: BoxSizing::ContentBox,
            writing_mode: WritingMode::HorizontalTb,
            text_orientation: TextOrientation::Mixed,
            direction: Direction::Ltr,
            width: LengthPctAuto::Auto,
            height: LengthPctAuto::Auto,
            min_width: LengthPctAuto::Auto,
            min_height: LengthPctAuto::Auto,
            max_width: LengthPctAuto::Auto,
            max_height: LengthPctAuto::Auto,
            aspect_ratio: None,
            margin: [LengthPctAuto::Px(0.0); 4],
            padding: [LengthPct::Px(0.0); 4],
            border: [0.0; 4],
            inset: [LengthPctAuto::Auto; 4],
            overflow_x: OverflowMode::Visible,
            overflow_y: OverflowMode::Visible,
            z_index: None,
            opacity: 1.0,
            flags: FLAG_COLUMN_GAP_NORMAL | FLAG_ROW_GAP_NORMAL,
            order: 0,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: LengthPctAuto::Auto,
            align_items: AlignValue::Normal,
            align_self: AlignValue::Auto,
            align_content: AlignValue::Normal,
            justify_content: AlignValue::Normal,
            justify_items: AlignValue::Normal,
            justify_self: AlignValue::Auto,
            row_gap: LengthPct::Px(0.0),
            column_gap: LengthPct::Px(0.0),
            grid_template_columns: GridTrackList::Tracks(Vec::new()),
            grid_template_rows: GridTrackList::Tracks(Vec::new()),
            grid_auto_columns: TrackSize::Auto,
            grid_auto_rows: TrackSize::Auto,
            grid_auto_flow_column: false,
            grid_auto_flow_dense: false,
            grid_column: (GridLine::Auto, GridLine::Auto),
            grid_row: (GridLine::Auto, GridLine::Auto),
            table_layout: TableLayoutMode::Auto,
            border_collapse: BorderCollapse::Separate,
            border_spacing: (0.0, 0.0),
            caption_side: CaptionSide::Top,
            font_size: 16.0,
            line_height: None,
            font_families: FontFamilies::default(),
            generic_family: GenericFamily::Serif,
            font_weight: 400.0,
            font_style: FontStyle::Normal,
            font_stretch: 100.0,
            font_kerning: true,
            font_ligatures: true,
            text_align: TextAlign::Start,
            text_align_last: None,
            white_space: WhiteSpaceMode::Normal,
            text_wrap: TextWrapStyle::Auto,
            text_indent: LengthPct::Px(0.0),
            indented_lines: IndentedLines::First,
            word_break: WordBreak::Normal,
            overflow_wrap: OverflowWrap::Normal,
            line_break: LineBreakStrictnessMode::Auto,
            hyphens_none: false,
            orphans: 2,
            widows: 2,
            vertical_align: VerticalAlign::Baseline,
            tab_size: 8.0,
            tab_size_is_length: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            visibility_hidden: false,
            pointer_events_none: false,
            list_style_type: ListStyleType::Disc,
            list_style_inside: false,
            ruby_under: false,
            ruby_align: RubyAlign::SpaceAround,
            ruby_overhang: RubyOverhang::Auto,
            rare: None,
            line_clamp: None,
            text_box: TextBox::default(),
            break_before: BreakValue::Auto,
            break_after: BreakValue::Auto,
            break_inside: BreakValue::Auto,
        }
    }
}

impl BoxStyle {
    #[inline]
    fn flag(&self, bit: u32) -> bool {
        self.flags & bit != 0
    }

    /// Whether this inline box paints padding, border, margin, or opacity.
    #[inline]
    pub fn has_inline_edges(&self) -> bool {
        self.flag(FLAG_HAS_INLINE_EDGES)
    }

    /// Which capitals variant the style requests.
    #[inline]
    pub fn font_variant_caps(&self) -> FontVariantCapsMode {
        self.font_families.variant_caps()
    }

    /// OpenType feature settings from `font-feature-settings`.
    #[inline]
    pub fn font_feature_settings(&self) -> &[([u8; 4], u32)] {
        self.font_families.feature_settings()
    }

    /// Hash of every field that decides which font a piece of text gets.
    pub fn font_choice_key(&self) -> u64 {
        use wave_text::font_choice::fnv1a;
        let (slant, degrees) = match self.font_style {
            FontStyle::Normal => (0, 0.0),
            FontStyle::Italic => (1, 0.0),
            FontStyle::Oblique(degrees) => (2, degrees),
        };
        let mut key = fnv1a(
            0xcbf2_9ce4_8422_2325,
            [slant, self.generic_family as u8].into_iter(),
        );
        for value in [degrees, self.font_weight, self.font_stretch] {
            key = fnv1a(key, value.to_bits().to_le_bytes().into_iter());
        }
        for family in self.font_families.iter() {
            key = match family {
                // No UTF-8 name contains 0xff.
                FontFamilyEntry::Named(name) => fnv1a(key, name.bytes().chain([0xff])),
                FontFamilyEntry::Generic(generic) => fnv1a(key, [0xfe, *generic as u8].into_iter()),
            };
        }
        key
    }

    /// Whether the element has any transform, translate, rotate, or scale.
    #[inline]
    pub fn has_transform(&self) -> bool {
        self.flag(FLAG_HAS_TRANSFORM)
    }

    /// Whether the element has a backdrop-filter.
    #[inline]
    pub fn has_backdrop_filter(&self) -> bool {
        self.flag(FLAG_HAS_BACKDROP_FILTER)
    }

    /// Whether the element has a filter.
    #[inline]
    pub fn has_filter(&self) -> bool {
        self.flag(FLAG_HAS_FILTER)
    }

    /// Whether the element has isolation: isolate.
    #[inline]
    pub fn has_isolation(&self) -> bool {
        self.flag(FLAG_HAS_ISOLATION)
    }

    /// Whether the element has a non-normal mix-blend-mode.
    #[inline]
    pub fn has_mix_blend_mode(&self) -> bool {
        self.flag(FLAG_HAS_MIX_BLEND_MODE)
    }

    /// Whether the element has a clip-path.
    #[inline]
    pub fn has_clip_path(&self) -> bool {
        self.flag(FLAG_HAS_CLIP_PATH)
    }

    /// Whether the element has a mask image.
    #[inline]
    pub fn has_mask(&self) -> bool {
        self.flag(FLAG_HAS_MASK)
    }

    /// Whether the element has a perspective.
    #[inline]
    pub fn has_perspective(&self) -> bool {
        self.flag(FLAG_HAS_PERSPECTIVE)
    }

    /// Whether will-change hints at a fixed-position containing block.
    #[inline]
    pub fn has_will_change_cb(&self) -> bool {
        self.flag(FLAG_HAS_WILL_CHANGE_CB)
    }

    /// Whether will-change hints at a fixed-position containing block.
    #[inline]
    pub fn has_will_change_fixed_cb(&self) -> bool {
        self.flag(FLAG_HAS_WILL_CHANGE_CB)
    }

    /// Whether will-change hints at a stacking context.
    #[inline]
    pub fn has_will_change_stacking(&self) -> bool {
        self.flag(FLAG_HAS_WILL_CHANGE_STACKING)
    }

    /// Whether layout/paint containment creates a stacking context and CB.
    #[inline]
    pub fn has_contain_cb(&self) -> bool {
        self.flag(FLAG_HAS_CONTAIN_CB)
    }

    /// Whether paint containment clips this box's overflow.
    #[inline]
    pub fn clips_paint_contain(&self) -> bool {
        self.flag(FLAG_CLIPS_PAINT_CONTAIN)
    }

    /// Whether `aspect-ratio` included the `auto` keyword with a ratio.
    #[inline]
    pub fn aspect_ratio_auto(&self) -> bool {
        self.flag(FLAG_ASPECT_RATIO_AUTO)
    }

    /// Whether this box is a size container for container queries.
    #[inline]
    pub fn is_size_container(&self) -> bool {
        self.flag(FLAG_IS_SIZE_CONTAINER)
    }

    /// Whether size containment makes auto block size ignore the box's contents.
    #[inline]
    pub fn has_size_containment(&self) -> bool {
        self.flag(FLAG_HAS_SIZE_CONTAINMENT)
    }

    /// Whether inline-size containment makes the intrinsic inline size ignore the contents.
    #[inline]
    pub fn has_inline_size_containment(&self) -> bool {
        self.flag(FLAG_HAS_INLINE_SIZE_CONTAINMENT)
    }

    /// Content-box intrinsic inline size from `contain-intrinsic-size`, zero when unset.
    #[inline]
    pub fn contain_intrinsic_inline(&self, mode: WritingMode) -> f32 {
        let (width, height) = self.contain_intrinsic_sizes();
        if mode.is_vertical() {
            height
        } else {
            width
        }
    }

    /// Content-box intrinsic block size from `contain-intrinsic-size`, zero when unset.
    #[inline]
    pub fn contain_intrinsic_block(&self, mode: WritingMode) -> f32 {
        let (width, height) = self.contain_intrinsic_sizes();
        if mode.is_vertical() {
            width
        } else {
            height
        }
    }

    fn contain_intrinsic_sizes(&self) -> (f32, f32) {
        self.rare.as_ref().map_or((0.0, 0.0), |rare| {
            (
                rare.contain_intrinsic_width.unwrap_or(0.0),
                rare.contain_intrinsic_height.unwrap_or(0.0),
            )
        })
    }

    /// Whether the box skips painting and hit testing its contents.
    #[inline]
    pub fn skips_contents(&self) -> bool {
        self.flag(FLAG_SKIPS_CONTENTS)
    }

    /// Whether every line fragment of the inline box gets its own inline edges.
    #[inline]
    pub fn clones_decoration(&self) -> bool {
        self.rare.as_ref().is_some_and(|rare| rare.clone_decoration)
    }

    /// Make a `content-visibility: auto` box skip its contents while they are off screen. It
    /// takes the size of its `contain-intrinsic-size`, as a hidden box does.
    pub fn skip_auto_contents(&mut self) {
        self.flags |= FLAG_SKIPS_CONTENTS;
        if containment_applies_to_display(self.display) {
            self.flags |= FLAG_HAS_SIZE_CONTAINMENT | FLAG_HAS_INLINE_SIZE_CONTAINMENT;
        }
    }

    /// Replace the `auto` intrinsic sizes of a skipped box with its remembered content size.
    pub fn apply_remembered_size(&mut self, size: (f32, f32)) {
        let Some(rare) = self.rare.as_mut().map(Arc::make_mut) else {
            return;
        };
        if rare.contain_intrinsic_width_auto {
            rare.contain_intrinsic_width = Some(size.0.max(0.0));
        }
        if rare.contain_intrinsic_height_auto {
            rare.contain_intrinsic_height = Some(size.1.max(0.0));
        }
    }

    /// Whether this box is an inline-level list item.
    #[inline]
    pub fn is_inline_list_item(&self) -> bool {
        self.flag(FLAG_INLINE_LIST_ITEM)
    }

    /// Whether the element's original display was inline-level before blockification.
    #[inline]
    pub fn original_inline_level(&self) -> bool {
        self.flag(FLAG_ORIGINAL_INLINE_LEVEL)
    }

    /// Whether `content` was explicitly set to `none`.
    #[inline]
    pub fn content_none(&self) -> bool {
        self.rare.as_ref().is_some_and(|rare| rare.content_none)
    }

    /// Whether `content` is one generated image, which replaces the element's children.
    #[inline]
    pub fn content_image(&self) -> bool {
        self.rare.as_ref().is_some_and(|rare| rare.content_image)
    }

    /// Whether `align-items` specified the `safe` overflow keyword.
    #[inline]
    pub fn align_items_safe(&self) -> bool {
        self.flag(FLAG_SAFE_ALIGN_ITEMS)
    }

    /// Whether `align-self` specified the `safe` overflow keyword.
    #[inline]
    pub fn align_self_safe(&self) -> bool {
        self.flag(FLAG_SAFE_ALIGN_SELF)
    }

    /// Whether `align-content` specified the `safe` overflow keyword.
    #[inline]
    pub fn align_content_safe(&self) -> bool {
        self.flag(FLAG_SAFE_ALIGN_CONTENT)
    }

    /// Whether `align-content` specified the `unsafe` overflow keyword.
    #[inline]
    pub fn align_content_unsafe(&self) -> bool {
        self.rare
            .as_ref()
            .is_some_and(|rare| rare.align_content_unsafe)
    }

    /// Whether `align-self` specified the `unsafe` overflow keyword.
    #[inline]
    pub fn align_self_unsafe(&self) -> bool {
        self.rare
            .as_ref()
            .is_some_and(|rare| rare.align_self_unsafe)
    }

    /// Whether `justify-self` specified the `unsafe` overflow keyword.
    #[inline]
    pub fn justify_self_unsafe(&self) -> bool {
        self.rare
            .as_ref()
            .is_some_and(|rare| rare.justify_self_unsafe)
    }

    /// Whether `justify-content` specified the `safe` overflow keyword.
    #[inline]
    pub fn justify_content_safe(&self) -> bool {
        self.flag(FLAG_SAFE_JUSTIFY_CONTENT)
    }

    /// Whether `justify-items` specified the `safe` overflow keyword.
    #[inline]
    pub fn justify_items_safe(&self) -> bool {
        self.flag(FLAG_SAFE_JUSTIFY_ITEMS)
    }

    /// Whether `justify-self` specified the `safe` overflow keyword.
    #[inline]
    pub fn justify_self_safe(&self) -> bool {
        self.flag(FLAG_SAFE_JUSTIFY_SELF)
    }

    /// Cold grid metadata when present.
    #[inline]
    pub fn grid_rare(&self) -> Option<&GridRareStyle> {
        self.rare.as_ref().and_then(|rare| rare.grid.as_deref())
    }

    /// Anchor properties when the box names, scopes, or uses an anchor.
    #[inline]
    pub fn anchor_rare(&self) -> Option<&AnchorRare> {
        self.rare.as_ref().and_then(|rare| rare.anchor.as_deref())
    }

    /// Whether adjacent fullwidth punctuation may trim half an em.
    #[inline]
    pub fn text_spacing_trim(&self) -> bool {
        !self.flag(FLAG_TEXT_SPACING_TRIM_NONE)
    }

    /// Whether `text-transform` requests uppercase mapping.
    #[inline]
    pub fn text_transform_uppercase(&self) -> bool {
        self.flag(FLAG_TEXT_TRANSFORM_UPPERCASE)
    }

    /// Whether `text-transform` requests lowercase mapping.
    #[inline]
    pub fn text_transform_lowercase(&self) -> bool {
        self.flag(FLAG_TEXT_TRANSFORM_LOWERCASE)
    }

    /// Whether `text-transform` requests titlecase per word.
    #[inline]
    pub fn text_transform_capitalize(&self) -> bool {
        self.flag(FLAG_TEXT_TRANSFORM_CAPITALIZE)
    }

    /// Whether a clipped single-line block truncates with an ellipsis.
    #[inline]
    pub fn text_overflow_ellipsis(&self) -> bool {
        self.rare
            .as_ref()
            .is_some_and(|rare| rare.text_overflow_ellipsis)
    }

    /// Whether `column-gap` is the `normal` keyword.
    #[inline]
    pub fn column_gap_normal(&self) -> bool {
        self.flag(FLAG_COLUMN_GAP_NORMAL)
    }

    /// Requested `column-count`, or zero for `auto`.
    #[inline]
    pub fn column_count(&self) -> u16 {
        self.rare.as_ref().map_or(0, |rare| rare.column_count)
    }

    pub(crate) fn set_keeps_auto_min(&mut self, axes: [bool; 2]) {
        let mut rare = self.rare.as_deref().cloned().unwrap_or_default();
        rare.transform_origin_pct = self.transform_origin_pct();
        rare.keeps_auto_min = axes;
        let rare = Arc::new(rare);
        // The part of a transform that waits for the size of the box is kept by address.
        if let Some(old) = self.rare.as_ref() {
            DEFERRED_TRANSFORMS.with(|map| {
                let mut map = map.borrow_mut();
                let state = map.get(&(Arc::as_ptr(old) as usize)).cloned();
                state.and_then(|state| map.insert(Arc::as_ptr(&rare) as usize, state));
            });
        }
        self.rare = Some(rare);
    }

    /// Whether the automatic minimum also holds in the width (0) or the height (1).
    #[inline]
    pub(crate) fn keeps_auto_min(&self, axis: usize) -> bool {
        self.rare
            .as_ref()
            .is_some_and(|rare| rare.keeps_auto_min[axis])
    }

    /// Whether layout containment hides the baselines inside the box.
    #[inline]
    pub(crate) fn hides_baselines(&self) -> bool {
        self.rare.as_ref().is_some_and(|rare| rare.hides_baselines)
    }

    /// Requested `column-width` in px, or `None` for `auto`.
    #[inline]
    pub fn column_width(&self) -> Option<f32> {
        self.rare.as_ref().and_then(|rare| rare.column_width)
    }

    /// Requested `column-height` in px, or `None` for `auto`.
    #[inline]
    pub fn column_height(&self) -> Option<f32> {
        self.rare.as_ref().and_then(|rare| rare.column_height)
    }

    /// Requested `column-fill` mode.
    #[inline]
    pub fn column_fill(&self) -> ColumnFill {
        self.rare
            .as_ref()
            .map_or(ColumnFill::Balance, |rare| rare.column_fill)
    }

    /// Requested `column-wrap` mode.
    #[inline]
    pub fn column_wrap(&self) -> ColumnWrap {
        self.rare
            .as_ref()
            .map_or(ColumnWrap::Auto, |rare| rare.column_wrap)
    }

    /// Whether the element spans all columns.
    #[inline]
    /// Whether the box spans all columns of the multi-column box it is in the flow of.
    pub fn spans_columns(&self) -> bool {
        self.column_span() == ColumnSpan::All
            && self.float == FloatSide::None
            && !matches!(self.position, PositionKind::Absolute | PositionKind::Fixed)
    }

    pub fn column_span(&self) -> ColumnSpan {
        self.rare
            .as_ref()
            .map_or(ColumnSpan::None, |rare| rare.column_span)
    }

    /// Whether this block container establishes a multi-column formatting context.
    #[inline]
    pub fn is_multicol(&self) -> bool {
        (self.column_count() > 0 || self.column_width().is_some())
            && matches!(
                self.display,
                DisplayMode::Block
                    | DisplayMode::InlineBlock
                    | DisplayMode::FlowRoot
                    | DisplayMode::ListItem
            )
    }

    /// Whether `row-gap` is the `normal` keyword.
    #[inline]
    pub fn row_gap_normal(&self) -> bool {
        self.flag(FLAG_ROW_GAP_NORMAL)
    }

    /// CSS transform matrix, if the element has one.
    #[inline]
    pub fn transform(&self) -> Option<[f32; 6]> {
        if let Some(rare) = &self.rare {
            let key = Arc::as_ptr(rare) as *const RareBoxStyle as usize;
            if let Some(resolved) = DEFERRED_TRANSFORMS
                .try_with(|map| map.borrow().get(&key).map(|state| state.resolved.get()))
                .ok()
                .flatten()
            {
                return resolved;
            }
            return rare.transform;
        }
        None
    }

    /// Full transform matrix, when it has a perspective row.
    #[inline]
    pub fn transform_perspective(&self) -> Option<[f32; 16]> {
        if let Some(rare) = &self.rare {
            let key = Arc::as_ptr(rare) as *const RareBoxStyle as usize;
            if let Some(resolved) = DEFERRED_TRANSFORMS
                .try_with(|map| {
                    map.borrow()
                        .get(&key)
                        .map(|state| state.resolved_perspective.get())
                })
                .ok()
                .flatten()
            {
                return resolved;
            }
            return rare.transform_perspective.as_deref().copied();
        }
        None
    }

    /// Transform origin as fractions of the border box.
    #[inline]
    pub fn transform_origin_pct(&self) -> [f32; 2] {
        if let Some(rare) = &self.rare {
            let key = Arc::as_ptr(rare) as *const RareBoxStyle as usize;
            if let Some(origin) = DEFERRED_TRANSFORMS
                .try_with(|map| map.borrow().get(&key).map(|state| state.origin_pct.get()))
                .ok()
                .flatten()
            {
                return origin;
            }
            return rare.transform_origin_pct;
        }
        [0.5, 0.5]
    }

    /// Resolve a deferred transform against the used border-box size.
    pub fn resolve_deferred_transform(&self, width: f32, height: f32) {
        let Some(rare) = &self.rare else {
            return;
        };
        let key = Arc::as_ptr(rare) as *const RareBoxStyle as usize;
        let _ = DEFERRED_TRANSFORMS.try_with(|map| {
            let mut map = map.borrow_mut();
            let Some(state) = map.get_mut(&key) else {
                return;
            };
            let deferred = state.deferred;
            let mut matrix = [0.0f32; 16];
            for i in 0..16 {
                matrix[i] = deferred.c[i] + deferred.w[i] * width + deferred.h[i] * height;
            }
            let mut origin_pct = deferred.origin_pct;
            let resolved = if matrix[3] != 0.0 || matrix[7] != 0.0 {
                state.resolved_perspective.set(Some(conjugate_mat4_origin(
                    &matrix,
                    deferred.origin_px[0],
                    deferred.origin_px[1],
                )));
                None
            } else {
                state.resolved_perspective.set(None);
                project_mat4(&matrix).map(|projected| {
                    if deferred.is_3d {
                        let ox = origin_pct[0] * width + deferred.origin_px[0];
                        let oy = origin_pct[1] * height + deferred.origin_px[1];
                        origin_pct = [0.0, 0.0];
                        mul_matrix(
                            [1.0, 0.0, 0.0, 1.0, ox, oy],
                            mul_matrix(projected, [1.0, 0.0, 0.0, 1.0, -ox, -oy]),
                        )
                    } else {
                        conjugate_origin_px(projected, deferred.origin_px)
                    }
                })
            };
            state.resolved.set(resolved);
            state.origin_pct.set(origin_pct);
        });
    }

    /// Concatenated string content of a `content` property.
    #[inline]
    pub fn content_text(&self) -> Option<&str> {
        self.rare
            .as_ref()
            .and_then(|rare| rare.content_text.as_deref())
    }

    /// Structured `content` pieces in declaration order.
    #[inline]
    pub fn content_pieces(&self) -> &[ContentPiece] {
        self.rare.as_ref().map_or(&[], |rare| &rare.content_pieces)
    }

    /// Whether this box establishes a containing block for fixed descendants.
    #[inline]
    pub fn is_fixed_cb(&self) -> bool {
        self.has_transform()
            || self.has_filter()
            || self.has_backdrop_filter()
            || self.has_perspective()
            || self.has_contain_cb()
            || self.has_will_change_fixed_cb()
    }

    /// Whether this box establishes a containing block for absolute descendants.
    #[inline]
    pub fn is_abs_cb(&self) -> bool {
        self.position != PositionKind::Static || self.is_fixed_cb()
    }

    /// Whether the rect of an inline box takes in the border boxes of its children, as long as it
    /// paints nothing. Edges, a position or a stacking context of its own rule that out.
    /// Whether a side has a margin other than zero.
    pub(crate) fn has_margin(&self) -> bool {
        self.margin.iter().any(|value| margin_nonzero(*value))
    }

    pub(crate) fn joins_children(&self) -> bool {
        !self.has_inline_edges()
            && self.position == PositionKind::Static
            && !self.creates_stacking_context(false)
    }

    /// This style with the opacity of `new`. Opacity also counts as an inline edge, so the flag
    /// for edges, which no other box looks at, has to follow it.
    pub(crate) fn with_opacity_of(&self, new: &Self) -> Self {
        let mut style = self.clone();
        style.opacity = new.opacity;
        style.flags = (self.flags & !FLAG_HAS_INLINE_EDGES) | (new.flags & FLAG_HAS_INLINE_EDGES);
        style
    }

    /// Canonical stacking-context predicate shared by every formatting context.
    #[inline]
    pub fn creates_stacking_context(&self, is_flex_or_grid_item: bool) -> bool {
        let z_index_creates = self.z_index.is_some()
            && (self.position != PositionKind::Static || is_flex_or_grid_item);
        z_index_creates
            || matches!(self.position, PositionKind::Fixed | PositionKind::Sticky)
            || self.opacity < 1.0
            || self.has_transform()
            || self.has_filter()
            || self.has_backdrop_filter()
            || self.has_isolation()
            || self.has_mix_blend_mode()
            || self.has_clip_path()
            || self.has_mask()
            || self.has_perspective()
            || self.has_will_change_stacking()
            || self.has_contain_cb()
    }

    /// Whether lines in this box use the central baseline as their dominant baseline.
    pub fn uses_central_baseline(&self) -> bool {
        matches!(
            self.writing_mode,
            WritingMode::VerticalRl | WritingMode::VerticalLr
        ) && self.text_orientation != TextOrientation::Sideways
    }

    /// Fast deterministic 64-bit hash of every field that affects layout.
    pub fn hash64(&self) -> u64 {
        let mut h = StyleHasher::new();
        h.hash(&self.display);
        h.hash(&self.position);
        h.hash(&self.float);
        h.hash(&self.clear);
        h.hash(&self.box_sizing);
        h.hash(&self.writing_mode);
        h.hash(&self.text_orientation);
        h.hash(&self.direction);
        h.lpa(self.width);
        h.lpa(self.height);
        h.lpa(self.min_width);
        h.lpa(self.min_height);
        h.lpa(self.max_width);
        h.lpa(self.max_height);
        h.opt_f32(self.aspect_ratio);
        for value in self.margin {
            h.lpa(value);
        }
        for value in self.padding {
            h.lp(value);
        }
        for value in self.border {
            h.f32(value);
        }
        for value in self.inset {
            h.lpa(value);
        }
        h.hash(&self.overflow_x);
        h.hash(&self.overflow_y);
        h.opt_i32(self.z_index);
        h.f32(self.opacity);
        h.u32(u32::from(self.flags));
        h.i32(self.order);
        h.hash(&self.flex_direction);
        h.hash(&self.flex_wrap);
        h.f32(self.flex_grow);
        h.f32(self.flex_shrink);
        h.lpa(self.flex_basis);
        h.hash(&self.align_items);
        h.hash(&self.align_self);
        h.hash(&self.align_content);
        h.hash(&self.justify_content);
        h.hash(&self.justify_items);
        h.hash(&self.justify_self);
        h.lp(self.row_gap);
        h.lp(self.column_gap);
        h.track_list(&self.grid_template_columns);
        h.track_list(&self.grid_template_rows);
        h.track(&self.grid_auto_columns);
        h.track(&self.grid_auto_rows);
        h.bool(self.grid_auto_flow_column);
        h.bool(self.grid_auto_flow_dense);
        h.hash(&self.grid_column);
        h.hash(&self.grid_row);
        h.hash(&self.table_layout);
        h.hash(&self.border_collapse);
        h.f32(self.border_spacing.0);
        h.f32(self.border_spacing.1);
        h.hash(&self.caption_side);
        h.f32(self.font_size);
        h.opt_f32(self.line_height);
        h.u32(self.font_families.len() as u32);
        for family in self.font_families.iter() {
            h.font_family(family);
        }
        h.hash(&self.generic_family);
        h.f32(self.font_weight);
        h.font_style(self.font_style);
        h.f32(self.font_stretch);
        h.bool(self.font_kerning);
        h.bool(self.font_ligatures);
        h.hash(&self.font_variant_caps());
        h.u32(self.font_feature_settings().len() as u32);
        for (tag, value) in self.font_feature_settings().iter() {
            h.u32(u32::from_be_bytes(*tag));
            h.u32(*value);
        }
        h.hash(&self.text_align);
        h.hash(&self.text_align_last);
        h.white_space(self.white_space);
        h.hash(&self.text_wrap);
        h.lp(self.text_indent);
        h.hash(&self.indented_lines);
        h.word_break(self.word_break);
        h.overflow_wrap(self.overflow_wrap);
        h.line_break(self.line_break);
        h.bool(self.hyphens_none);
        h.u8(self.orphans);
        h.u8(self.widows);
        h.vertical_align(self.vertical_align);
        h.f32(self.tab_size);
        h.bool(self.tab_size_is_length);
        h.f32(self.letter_spacing);
        h.f32(self.word_spacing);
        h.bool(self.visibility_hidden);
        h.bool(self.pointer_events_none);
        h.hash(&self.list_style_type);
        h.bool(self.list_style_inside);
        h.bool(self.ruby_under);
        h.u8(self.ruby_align as u8);
        h.u8(self.ruby_overhang as u8);
        h.rare(self.rare.as_deref());
        let deferred = self.rare.as_ref().and_then(|rare| {
            let key = Arc::as_ptr(rare) as *const RareBoxStyle as usize;
            DEFERRED_TRANSFORMS
                .try_with(|map| map.borrow().get(&key).map(|state| state.deferred))
                .ok()
                .flatten()
        });
        match deferred {
            Some(deferred) => {
                h.u8(1);
                for value in deferred
                    .c
                    .iter()
                    .chain(deferred.w.iter())
                    .chain(deferred.h.iter())
                {
                    h.f32(*value);
                }
                h.bool(deferred.is_3d);
                h.f32(deferred.origin_pct[0]);
                h.f32(deferred.origin_pct[1]);
                h.f32(deferred.origin_px[0]);
                h.f32(deferred.origin_px[1]);
            }
            None => h.u8(0),
        }
        h.opt_u32(self.line_clamp.map(NonZeroU32::get));
        h.hash(&self.text_box);
        h.hash(&self.break_before);
        h.hash(&self.break_after);
        h.hash(&self.break_inside);
        h.finish()
    }

    /// Style of the anonymous flex or grid container for the content of a fieldset: how it
    /// arranges its items comes from the fieldset, everything else is initial or inherited.
    pub fn for_fieldset_content(fieldset: &Self) -> Self {
        const CONTAINER_FLAGS: u32 = FLAG_SAFE_ALIGN_ITEMS
            | FLAG_SAFE_ALIGN_CONTENT
            | FLAG_SAFE_JUSTIFY_CONTENT
            | FLAG_SAFE_JUSTIFY_ITEMS
            | FLAG_COLUMN_GAP_NORMAL
            | FLAG_ROW_GAP_NORMAL;
        let display = match fieldset.display {
            DisplayMode::InlineFlex => DisplayMode::Flex,
            DisplayMode::InlineGrid => DisplayMode::Grid,
            display => display,
        };
        let mut style = Self::inherited_for_anonymous(fieldset, display);
        style.flags |= fieldset.flags & CONTAINER_FLAGS;
        style.flex_direction = fieldset.flex_direction;
        style.flex_wrap = fieldset.flex_wrap;
        style.align_items = fieldset.align_items;
        style.align_content = fieldset.align_content;
        style.justify_content = fieldset.justify_content;
        style.justify_items = fieldset.justify_items;
        style.row_gap = fieldset.row_gap;
        style.column_gap = fieldset.column_gap;
        style.grid_template_columns = fieldset.grid_template_columns.clone();
        style.grid_template_rows = fieldset.grid_template_rows.clone();
        style.grid_auto_columns = fieldset.grid_auto_columns.clone();
        style.grid_auto_rows = fieldset.grid_auto_rows.clone();
        style.grid_auto_flow_column = fieldset.grid_auto_flow_column;
        style.grid_auto_flow_dense = fieldset.grid_auto_flow_dense;
        if let Some(source) = fieldset.rare.as_ref() {
            let mut rare = RareBoxStyle::default();
            rare.grid = source.grid.clone();
            rare.align_content_unsafe = source.align_content_unsafe;
            style.rare = Some(Arc::new(rare));
        }
        style
    }

    /// Build an anonymous box style inheriting only CSS inherited properties.
    pub fn inherited_for_anonymous(parent: &BoxStyle, display: DisplayMode) -> Self {
        Self {
            display,
            font_size: parent.font_size,
            line_height: parent.line_height,
            font_families: parent.font_families.clone(),
            generic_family: parent.generic_family,
            font_weight: parent.font_weight,
            font_style: parent.font_style,
            font_stretch: parent.font_stretch,
            font_kerning: parent.font_kerning,
            font_ligatures: parent.font_ligatures,
            text_align: parent.text_align,
            text_align_last: parent.text_align_last,
            white_space: parent.white_space,
            text_wrap: parent.text_wrap,
            text_indent: parent.text_indent,
            indented_lines: parent.indented_lines,
            word_break: parent.word_break,
            overflow_wrap: parent.overflow_wrap,
            line_break: parent.line_break,
            hyphens_none: parent.hyphens_none,
            orphans: parent.orphans,
            widows: parent.widows,
            direction: parent.direction,
            writing_mode: parent.writing_mode,
            text_orientation: parent.text_orientation,
            tab_size: parent.tab_size,
            tab_size_is_length: parent.tab_size_is_length,
            letter_spacing: parent.letter_spacing,
            word_spacing: parent.word_spacing,
            visibility_hidden: parent.visibility_hidden,
            pointer_events_none: parent.pointer_events_none,
            list_style_type: parent.list_style_type,
            list_style_inside: parent.list_style_inside,
            ruby_under: parent.ruby_under,
            ruby_align: parent.ruby_align,
            ruby_overhang: parent.ruby_overhang,
            flags: parent.flags & INHERITED_TEXT_TRANSFORM_FLAGS,
            text_box: parent.text_box.without_trim(),
            ..BoxStyle::default()
        }
    }
}

struct StyleHasher {
    h: FxHasher,
}

impl StyleHasher {
    fn new() -> Self {
        Self {
            h: FxHasher::default(),
        }
    }

    fn finish(self) -> u64 {
        self.h.finish()
    }

    fn u8(&mut self, value: u8) {
        self.h.write_u8(value);
    }

    fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    fn u32(&mut self, value: u32) {
        self.h.write_u32(value);
    }

    fn i32(&mut self, value: i32) {
        self.h.write_i32(value);
    }

    fn f32(&mut self, value: f32) {
        let bits = if value == 0.0 {
            0
        } else if value.is_nan() {
            f32::NAN.to_bits()
        } else {
            value.to_bits()
        };
        self.h.write_u32(bits);
    }

    fn opt_f32(&mut self, value: Option<f32>) {
        match value {
            Some(value) => {
                self.u8(1);
                self.f32(value);
            }
            None => self.u8(0),
        }
    }

    fn opt_i32(&mut self, value: Option<i32>) {
        match value {
            Some(value) => {
                self.u8(1);
                self.i32(value);
            }
            None => self.u8(0),
        }
    }

    fn opt_u32(&mut self, value: Option<u32>) {
        match value {
            Some(value) => {
                self.u8(1);
                self.u32(value);
            }
            None => self.u8(0),
        }
    }

    fn str(&mut self, value: &str) {
        self.u32(value.len() as u32);
        self.h.write(value.as_bytes());
    }

    fn hash<T: Hash>(&mut self, value: &T) {
        value.hash(&mut self.h);
    }

    fn lp(&mut self, value: LengthPct) {
        match value {
            LengthPct::Px(px) => {
                self.u8(0);
                self.f32(px);
            }
            LengthPct::Percent(pct) => {
                self.u8(1);
                self.f32(pct);
            }
            LengthPct::Calc { px, pct } => {
                self.u8(2);
                self.f32(px);
                self.f32(pct);
            }
            LengthPct::MinConstPct { px, pct } => {
                self.u8(3);
                self.f32(px);
                self.f32(pct);
            }
            LengthPct::MaxConstPct { px, pct } => {
                self.u8(4);
                self.f32(px);
                self.f32(pct);
            }
            LengthPct::CalcExpr(index) => {
                self.u8(5);
                self.u32(index);
            }
        }
    }

    fn lpa(&mut self, value: LengthPctAuto) {
        match value {
            LengthPctAuto::Auto => self.u8(0),
            LengthPctAuto::Px(px) => {
                self.u8(1);
                self.f32(px);
            }
            LengthPctAuto::Percent(pct) => {
                self.u8(2);
                self.f32(pct);
            }
            LengthPctAuto::Calc { px, pct } => {
                self.u8(3);
                self.f32(px);
                self.f32(pct);
            }
            LengthPctAuto::MinConstPct { px, pct } => {
                self.u8(7);
                self.f32(px);
                self.f32(pct);
            }
            LengthPctAuto::MaxConstPct { px, pct } => {
                self.u8(8);
                self.f32(px);
                self.f32(pct);
            }
            LengthPctAuto::CalcExpr(index) => {
                self.u8(9);
                self.u32(index);
            }
            LengthPctAuto::MinContent => self.u8(4),
            LengthPctAuto::MaxContent => self.u8(5),
            LengthPctAuto::FitContent => self.u8(6),
            LengthPctAuto::Stretch => self.u8(10),
            LengthPctAuto::CalcSize { index } => {
                self.u8(11);
                self.u32(index);
            }
        }
    }

    fn track(&mut self, value: &TrackSize) {
        match value {
            TrackSize::Px(px) => {
                self.u8(0);
                self.f32(*px);
            }
            TrackSize::Percent(pct) => {
                self.u8(1);
                self.f32(*pct);
            }
            TrackSize::Calc { px, pct } => {
                self.u8(2);
                self.f32(*px);
                self.f32(*pct);
            }
            TrackSize::Fr(fr) => {
                self.u8(3);
                self.f32(*fr);
            }
            TrackSize::Auto => self.u8(4),
            TrackSize::MinContent => self.u8(5),
            TrackSize::MaxContent => self.u8(6),
            TrackSize::MinMax(min, max) => {
                self.u8(7);
                self.track(min);
                self.track(max);
            }
            TrackSize::FitContent(limit) => {
                self.u8(8);
                self.lp(*limit);
            }
            TrackSize::Math(math) => {
                self.u8(9);
                self.lp(*math);
            }
        }
    }

    fn track_list(&mut self, value: &GridTrackList) {
        match value {
            GridTrackList::Tracks(tracks) => {
                self.u8(0);
                self.tracks(tracks);
            }
            GridTrackList::AutoRepeat {
                auto_fit,
                before,
                repeated,
                after,
            } => {
                self.u8(1);
                self.bool(*auto_fit);
                self.tracks(before);
                self.tracks(repeated);
                self.tracks(after);
            }
            GridTrackList::Subgrid => self.u8(2),
        }
    }

    fn tracks(&mut self, tracks: &[TrackSize]) {
        self.u32(tracks.len() as u32);
        for track in tracks {
            self.track(track);
        }
    }

    fn font_style(&mut self, value: FontStyle) {
        match value {
            FontStyle::Normal => self.u8(0),
            FontStyle::Italic => self.u8(1),
            FontStyle::Oblique(degrees) => {
                self.u8(2);
                self.f32(degrees);
            }
        }
    }

    fn font_family(&mut self, value: &FontFamilyEntry) {
        match value {
            FontFamilyEntry::Named(name) => {
                self.u8(0);
                self.str(name);
            }
            FontFamilyEntry::Generic(family) => {
                self.u8(1);
                self.hash(family);
            }
        }
    }

    fn vertical_align(&mut self, value: VerticalAlign) {
        match value {
            VerticalAlign::Baseline => self.u8(0),
            VerticalAlign::Sub => self.u8(1),
            VerticalAlign::Super => self.u8(2),
            VerticalAlign::Top => self.u8(3),
            VerticalAlign::TextTop => self.u8(4),
            VerticalAlign::Middle => self.u8(5),
            VerticalAlign::Bottom => self.u8(6),
            VerticalAlign::TextBottom => self.u8(7),
            VerticalAlign::Length(px) => {
                self.u8(8);
                self.f32(px);
            }
            VerticalAlign::Percent(pct) => {
                self.u8(9);
                self.f32(pct);
            }
            VerticalAlign::Calc { px, pct } => {
                self.u8(10);
                self.f32(px);
                self.f32(pct);
            }
        }
    }

    fn white_space(&mut self, value: WhiteSpaceMode) {
        let tag = match value {
            WhiteSpaceMode::Normal => 0,
            WhiteSpaceMode::Nowrap => 1,
            WhiteSpaceMode::Pre => 2,
            WhiteSpaceMode::PreWrap => 3,
            WhiteSpaceMode::PreLine => 4,
            WhiteSpaceMode::BreakSpaces => 5,
        };
        self.u8(tag);
    }

    fn word_break(&mut self, value: WordBreak) {
        let tag = match value {
            WordBreak::Normal => 0,
            WordBreak::BreakAll => 1,
            WordBreak::KeepAll => 2,
        };
        self.u8(tag);
    }

    fn overflow_wrap(&mut self, value: OverflowWrap) {
        let tag = match value {
            OverflowWrap::Normal => 0,
            OverflowWrap::BreakWord => 1,
            OverflowWrap::Anywhere => 2,
        };
        self.u8(tag);
    }

    fn line_break(&mut self, value: LineBreakStrictnessMode) {
        let tag = match value {
            LineBreakStrictnessMode::Auto => 0,
            LineBreakStrictnessMode::Loose => 1,
            LineBreakStrictnessMode::Normal => 2,
            LineBreakStrictnessMode::Strict => 3,
            LineBreakStrictnessMode::Anywhere => 4,
        };
        self.u8(tag);
    }

    /// Styles made by `symbols()` share a hash. They are rare, and whoever finds two styles with
    /// one hash compares them.
    fn counter_style(&mut self, style: &CounterStyle) {
        match style {
            CounterStyle::Name(name) => self.str(&name.0),
            _ => self.str(""),
        }
    }

    fn content_piece(&mut self, piece: &ContentPiece) {
        match piece {
            ContentPiece::String(value) => {
                self.u8(0);
                self.str(value);
            }
            ContentPiece::Counter { name, style } => {
                self.u8(2);
                self.str(name);
                self.counter_style(style);
            }
            ContentPiece::Counters {
                name,
                separator,
                style,
            } => {
                self.u8(3);
                self.str(name);
                self.str(separator);
                self.counter_style(style);
            }
            ContentPiece::Image(url) => {
                self.u8(8);
                self.str(url);
            }
            ContentPiece::OpenQuote => self.u8(4),
            ContentPiece::CloseQuote => self.u8(5),
            ContentPiece::NoOpenQuote => self.u8(6),
            ContentPiece::NoCloseQuote => self.u8(7),
        }
    }

    fn rare(&mut self, value: Option<&RareBoxStyle>) {
        let Some(rare) = value else {
            self.u8(0);
            return;
        };
        self.u8(1);
        match rare.transform {
            Some(matrix) => {
                self.u8(1);
                for value in matrix {
                    self.f32(value);
                }
            }
            None => self.u8(0),
        }
        match &rare.transform_perspective {
            Some(matrix) => {
                self.u8(1);
                for value in matrix.iter() {
                    self.f32(*value);
                }
            }
            None => self.u8(0),
        }
        self.f32(rare.transform_origin_pct[0]);
        self.f32(rare.transform_origin_pct[1]);
        match &rare.content_text {
            Some(text) => {
                self.u8(1);
                self.str(text);
            }
            None => self.u8(0),
        }
        self.u32(rare.content_pieces.len() as u32);
        for piece in rare.content_pieces.iter() {
            self.content_piece(piece);
        }
        self.bool(rare.content_none);
        self.bool(rare.content_image);
        self.bool(rare.align_content_unsafe);
        self.bool(rare.align_self_unsafe);
        self.bool(rare.justify_self_unsafe);
        self.bool(rare.keeps_auto_min[0]);
        self.bool(rare.keeps_auto_min[1]);
        self.bool(rare.hides_baselines);
        match &rare.grid {
            Some(grid) => {
                self.u8(1);
                self.grid_rare(grid);
            }
            None => self.u8(0),
        }
        self.u32(u32::from(rare.column_count));
        self.opt_f32(rare.column_width);
        self.opt_f32(rare.column_height);
        self.u8(rare.column_fill as u8);
        self.u8(rare.column_wrap as u8);
        self.u8(rare.column_span as u8);
        self.bool(rare.text_overflow_ellipsis);
        self.bool(rare.clone_decoration);
        self.opt_f32(rare.contain_intrinsic_width);
        self.opt_f32(rare.contain_intrinsic_height);
        self.bool(rare.contain_intrinsic_width_auto);
        self.bool(rare.contain_intrinsic_height_auto);
        match &rare.anchor {
            Some(anchor) => {
                self.u8(1);
                self.anchor_rare(anchor);
            }
            None => self.u8(0),
        }
    }

    fn anchor_rare(&mut self, anchor: &AnchorRare) {
        for slot in anchor
            .insets
            .iter()
            .chain(anchor.margins.iter())
            .chain(anchor.sizes.iter())
        {
            match slot {
                Some(f) => {
                    self.u8(1);
                    match &f.name {
                        Some(name) => {
                            self.u8(1);
                            self.str(name);
                        }
                        None => self.u8(0),
                    }
                    match f.kind {
                        AnchorFnKind::Side(side) => {
                            self.u8(1);
                            match side {
                                AnchorSide::Percent(p) => {
                                    self.u8(1);
                                    self.f32(p);
                                }
                                other => {
                                    self.u8(0);
                                    self.u8(anchor_side_tag(other));
                                }
                            }
                        }
                        AnchorFnKind::Size(kind) => {
                            self.u8(2);
                            self.u8(kind as u8);
                        }
                    }
                    match f.fallback {
                        Some(value) => {
                            self.u8(1);
                            self.lpa(value);
                        }
                        None => self.u8(0),
                    }
                }
                None => self.u8(0),
            }
        }
        self.u32(anchor.names.len() as u32);
        for name in anchor.names.iter() {
            self.str(name);
        }
        self.u32(anchor.scope.len() as u32);
        for name in anchor.scope.iter() {
            self.str(name);
        }
        self.bool(anchor.scope_all);
        match &anchor.default_anchor {
            Some(name) => {
                self.u8(1);
                self.str(name);
            }
            None => self.u8(0),
        }
        match anchor.area {
            Some(area) => {
                self.u8(1);
                self.u8(area.inline_track as u8);
                self.u8(area.block_track as u8);
            }
            None => self.u8(0),
        }
        self.bool(anchor.justify_anchor_center);
        self.bool(anchor.align_anchor_center);
    }

    fn grid_rare(&mut self, grid: &GridRareStyle) {
        self.line_names(&grid.col_names);
        self.line_names(&grid.row_names);
        self.u32(grid.areas.len() as u32);
        for area in &grid.areas {
            self.str(&area.name);
            self.u32(area.col_start);
            self.u32(area.col_end);
            self.u32(area.row_start);
            self.u32(area.row_end);
        }
        self.tracks(&grid.auto_columns);
        self.tracks(&grid.auto_rows);
        for line in [
            &grid.col_start,
            &grid.col_end,
            &grid.row_start,
            &grid.row_end,
        ] {
            match line {
                Some(line) => {
                    self.u8(1);
                    self.str(&line.name);
                    self.u32(line.line_num as u32);
                    self.bool(line.is_span);
                }
                None => self.u8(0),
            }
        }
    }

    fn line_names(&mut self, value: &GridLineNameList) {
        self.bool(value.auto_repeat);
        self.bool(value.auto_fit);
        self.bool(value.subgrid);
        self.name_groups(&value.before);
        self.name_groups(&value.repeated);
        self.name_groups(&value.after);
    }

    fn name_groups(&mut self, groups: &[Vec<String>]) {
        self.u32(groups.len() as u32);
        for group in groups {
            self.u32(group.len() as u32);
            for name in group {
                self.str(name);
            }
        }
    }
}

/// Whether an inline box paints a background, an outline or a box shadow of its own.
pub fn paints_own_box(cv: &ComputedValues) -> bool {
    let background = cv.get_background();
    let current = cv.get_inherited_text().color;
    if background
        .background_color
        .resolve_to_absolute(&current)
        .alpha
        > 0.0
    {
        return true;
    }
    if background
        .background_image
        .0
        .iter()
        .any(|image| !matches!(image, Image::None))
    {
        return true;
    }
    let outline = cv.get_outline();
    if !outline.outline_style.none_or_hidden() && outline.outline_width.0.to_f32_px() > 0.0 {
        return true;
    }
    !cv.get_effects().box_shadow.0.is_empty()
}

/// How far text shadows and decoration lines reach around a text box: left, right, top, bottom.
pub fn text_ink_edges(
    cv: &ComputedValues,
    font_size: f32,
    underline_offset: f32,
    underline_thickness: f32,
) -> [f32; 4] {
    let mut edges = [0.0f32; 4];
    for shadow in cv.get_inherited_text().text_shadow.0.iter() {
        let dx = shadow.horizontal.px();
        let dy = shadow.vertical.px();
        let grow = shadow.blur.0.px() * 3.0;
        edges[0] = edges[0].max(grow - dx);
        edges[1] = edges[1].max(grow + dx);
        edges[2] = edges[2].max(grow - dy);
        edges[3] = edges[3].max(grow + dy);
    }
    let line = cv.get_text().text_decoration_line;
    if line.contains(style::values::computed::TextDecorationLine::UNDERLINE)
        || line.contains(style::values::computed::TextDecorationLine::OVERLINE)
        || line.contains(style::values::computed::TextDecorationLine::LINE_THROUGH)
    {
        let reach = underline_offset.abs() + underline_thickness.max(font_size * 0.1).max(1.0);
        edges[2] = edges[2].max(reach);
        edges[3] = edges[3].max(reach);
    }
    edges
}

/// How far the outline and outer box shadows of a box reach past its border box.
pub fn paint_ink_edges(cv: &ComputedValues) -> [f32; 4] {
    let outline = cv.get_outline();
    let width = outline.outline_width.0.to_f32_px();
    let mut edges = [0.0f32; 4];
    if width > 0.0 && !outline.outline_style.none_or_hidden() {
        let offset = match outline.outline_offset {
            style::values::computed::BorderSideOffset::Length(length) => length.to_f32_px(),
            style::values::computed::BorderSideOffset::Inset => 0.0,
        };
        edges = [(width + offset).max(0.0); 4];
    }
    for shadow in cv.get_effects().box_shadow.0.iter() {
        if shadow.inset {
            continue;
        }
        let grow = (shadow.spread.px() + shadow.base.blur.0.px()).max(0.0);
        let ox = shadow.base.horizontal.px();
        let oy = shadow.base.vertical.px();
        edges[0] = edges[0].max(grow - oy);
        edges[1] = edges[1].max(grow + ox);
        edges[2] = edges[2].max(grow + oy);
        edges[3] = edges[3].max(grow - ox);
    }
    edges
}

/// Whether the element generates no box, without extracting its whole style.
pub fn is_display_none(cv: &ComputedValues) -> bool {
    display_mode(cv.get_box().display) == DisplayMode::None
}

fn is_inline(cv: &ComputedValues) -> bool {
    display_mode(cv.get_box().display).is_inline_element()
}

/// Whether an inline element has a filter, even one that changes no pixels.
pub(crate) fn is_filtered_inline(cv: &ComputedValues) -> bool {
    let effects = cv.get_effects();
    (!effects.filter.0.is_empty() || !effects.backdrop_filter.0.is_empty()) && is_inline(cv)
}

pub(crate) fn is_relative_inline(cv: &ComputedValues) -> bool {
    cv.get_box().position == PositionProperty::Relative && is_inline(cv)
}

/// Extract concrete layout style values from a Stylo computed style.
pub fn extract_box_style(cv: &ComputedValues) -> BoxStyle {
    let box_style = cv.get_box();
    let display = display_mode(box_style.display);
    let pos = cv.get_position();
    let column = cv.get_column();
    let column_count = match column.column_count {
        ColumnCount::Integer(value) => value.0.clamp(1, 1024) as u16,
        ColumnCount::Auto => 0,
    };
    let column_width = match column.column_width {
        StyloLengthPercentageOrAuto::LengthPercentage(value) => Some(value.px().max(0.0)),
        StyloLengthPercentageOrAuto::Auto => None,
    };
    let column_height = match column.column_height {
        StyloLengthPercentageOrAuto::LengthPercentage(value) => Some(value.px().max(0.0)),
        StyloLengthPercentageOrAuto::Auto => None,
    };
    let column_fill = match column.column_fill {
        StyloColumnFill::Auto => ColumnFill::Auto,
        StyloColumnFill::Balance | StyloColumnFill::BalanceAll => ColumnFill::Balance,
    };
    let column_wrap = match column.column_wrap {
        StyloColumnWrap::Auto => ColumnWrap::Auto,
        StyloColumnWrap::Nowrap => ColumnWrap::Nowrap,
        StyloColumnWrap::Wrap => ColumnWrap::Wrap,
    };
    let column_span = match column.column_span {
        StyloColumnSpan::All => ColumnSpan::All,
        StyloColumnSpan::None => ColumnSpan::None,
    };
    let margin = cv.get_margin();
    let padding = cv.get_padding();
    let border = cv.get_border();
    let effects = cv.get_effects();
    let font = cv.get_font();
    let text = cv.get_inherited_text();
    let inherited_box = cv.get_inherited_box();
    let inherited_table = cv.get_inherited_table();
    let inherited_ui = cv.get_inherited_ui();
    let list = cv.get_list();
    let svg = cv.get_svg();

    let font_size = font.font_size.used_size.0.px();
    let adjusted_font_size = adjusted_font_size(font, font_size);
    let direction = direction(*inherited_box.get_direction());
    let ltr = direction == Direction::Ltr;
    let aspect_ratio_value = aspect_ratio(pos.aspect_ratio);
    let z_index = match *cv.get_z_index() {
        ZIndex::Integer(value) => Some(value),
        ZIndex::Auto => None,
    };
    let (tab_size, tab_size_is_length) = match text.tab_size {
        NonNegativeLengthOrNumber::Number(number) => (number.0, false),
        NonNegativeLengthOrNumber::Length(length) => (length.px(), true),
    };
    let clamp = box_style.slow_clone_line_clamp();
    let webkit_box = box_style.display.inside() == DisplayInside::WebkitBox;
    let flex_dir = if webkit_box {
        match cv.get_xul().slow_clone__moz_box_orient() {
            BoxOrient::Vertical => FlexDirection::Column,
            _ => FlexDirection::Row,
        }
    } else {
        flex_direction(pos.flex_direction)
    };
    let (font_families, generic_family) = font_families(&font.font_family);
    let font_caps = font_variant_caps_mode(font.font_variant_caps);
    let font_settings = font_feature_settings(&font.font_feature_settings);
    let transform_list_has = !box_style.transform.0.is_empty()
        || !matches!(box_style.translate, Translate::None)
        || !matches!(box_style.rotate, Rotate::None)
        || !matches!(box_style.scale, Scale::None);
    let margin_values = [
        margin_value(&margin.margin_top),
        margin_value(&margin.margin_right),
        margin_value(&margin.margin_bottom),
        margin_value(&margin.margin_left),
    ];
    let padding_values = [
        length_pct(&padding.padding_top.0),
        length_pct(&padding.padding_right.0),
        length_pct(&padding.padding_bottom.0),
        length_pct(&padding.padding_left.0),
    ];
    let border_values = [
        border_width(&border.border_top_width, border.border_top_style),
        border_width(&border.border_right_width, border.border_right_style),
        border_width(&border.border_bottom_width, border.border_bottom_style),
        border_width(&border.border_left_width, border.border_left_style),
    ];
    let has_inline_edges = padding_values
        .iter()
        .any(|&value| length_pct_nonzero(value))
        || border_values.iter().any(|&width| width != 0.0)
        || margin_values.iter().any(|&value| margin_nonzero(value))
        || effects.opacity < 1.0;
    let mut flags = 0u32;
    if has_inline_edges {
        flags |= FLAG_HAS_INLINE_EDGES;
    }
    if transform_list_has {
        flags |= FLAG_HAS_TRANSFORM;
    }
    if !effects.backdrop_filter.0.is_empty() {
        flags |= FLAG_HAS_BACKDROP_FILTER;
    }
    if !effects.filter.0.is_empty() {
        flags |= FLAG_HAS_FILTER;
    }
    if matches!(box_style.isolation, Isolation::Isolate) {
        flags |= FLAG_HAS_ISOLATION;
    }
    if !matches!(effects.mix_blend_mode, Blend::Normal) {
        flags |= FLAG_HAS_MIX_BLEND_MODE;
    }
    if !matches!(svg.clip_path, ClipPath::None) {
        flags |= FLAG_HAS_CLIP_PATH;
    }
    if svg
        .mask_image
        .iter()
        .any(|image| !matches!(image, Image::None))
    {
        flags |= FLAG_HAS_MASK;
    }
    if !matches!(box_style.perspective, Perspective::None) {
        flags |= FLAG_HAS_PERSPECTIVE;
    }
    if will_change_fixed_cb(&box_style.will_change) {
        flags |= FLAG_HAS_WILL_CHANGE_CB;
    }
    if will_change_stacking(&box_style.will_change) {
        flags |= FLAG_HAS_WILL_CHANGE_STACKING;
    }
    let contain = box_style.contain;
    let content_visibility = *box_style.get_content_visibility();
    let skips_contents = content_visibility == ContentVisibility::Hidden;
    let content_visibility_contained =
        skips_contents || content_visibility == ContentVisibility::Auto;
    let container_type = box_style.get_container_type();
    let contain_cb = contain.contains(Contain::LAYOUT)
        || contain.contains(Contain::PAINT)
        || contain.contains(Contain::STRICT)
        || contain.contains(Contain::CONTENT)
        || content_visibility_contained
        || box_style
            .will_change
            .bits
            .intersects(WillChangeBits::CONTAIN);
    if contain_cb {
        flags |= FLAG_HAS_CONTAIN_CB;
    }
    let clips_paint_contain = contain.contains(Contain::PAINT)
        || contain.contains(Contain::STRICT)
        || contain.contains(Contain::CONTENT)
        || content_visibility_contained;
    if clips_paint_contain {
        flags |= FLAG_CLIPS_PAINT_CONTAIN;
    }
    let containment_applies = containment_applies_to_display(display);
    let block_size_containment = containment_applies
        && (contain.contains(Contain::BLOCK_SIZE)
            || skips_contents
            || container_type.contains(ContainerType::SIZE));
    let inline_size_containment = containment_applies
        && (block_size_containment
            || contain.contains(Contain::INLINE_SIZE)
            || container_type.contains(ContainerType::INLINE_SIZE));
    if block_size_containment {
        flags |= FLAG_HAS_SIZE_CONTAINMENT;
    }
    if inline_size_containment {
        flags |= FLAG_HAS_INLINE_SIZE_CONTAINMENT;
    }
    if skips_contents {
        flags |= FLAG_SKIPS_CONTENTS;
    }
    if pos.aspect_ratio.auto && aspect_ratio_value.is_some() {
        flags |= FLAG_ASPECT_RATIO_AUTO;
    }
    if container_type.is_size_container_type() {
        flags |= FLAG_IS_SIZE_CONTAINER;
    }
    if box_style.display.is_list_item() && box_style.display.outside() == DisplayOutside::Inline {
        flags |= FLAG_INLINE_LIST_ITEM;
    }
    if matches!(
        position_kind(box_style.position),
        PositionKind::Absolute | PositionKind::Fixed
    ) && box_style.original_display.outside() == DisplayOutside::Inline
    {
        flags |= FLAG_ORIGINAL_INLINE_LEVEL;
    }
    let align_items_flags = pos.align_items.0;
    let align_self_flags = pos.align_self.0;
    let align_content_flags = pos.align_content.primary();
    let justify_content_flags = pos.justify_content.primary();
    let justify_items_flags = (pos.justify_items.computed.0).0;
    let justify_self_flags = pos.justify_self.0;
    if align_items_flags.contains(AlignFlags::SAFE) {
        flags |= FLAG_SAFE_ALIGN_ITEMS;
    }
    if align_self_flags.contains(AlignFlags::SAFE) {
        flags |= FLAG_SAFE_ALIGN_SELF;
    }
    if align_content_flags.contains(AlignFlags::SAFE) {
        flags |= FLAG_SAFE_ALIGN_CONTENT;
    }
    if justify_content_flags.contains(AlignFlags::SAFE) {
        flags |= FLAG_SAFE_JUSTIFY_CONTENT;
    }
    if justify_items_flags.contains(AlignFlags::SAFE) {
        flags |= FLAG_SAFE_JUSTIFY_ITEMS;
    }
    if justify_self_flags.contains(AlignFlags::SAFE) {
        flags |= FLAG_SAFE_JUSTIFY_SELF;
    }
    let white_space_value = text_white_space(cv);
    if matches!(text.text_spacing_trim, StyloTextSpacingTrim::SpaceAll) {
        flags |= FLAG_TEXT_SPACING_TRIM_NONE;
    }
    if text.text_transform.contains(TextTransform::UPPERCASE) {
        flags |= FLAG_TEXT_TRANSFORM_UPPERCASE;
    } else if text.text_transform.contains(TextTransform::LOWERCASE) {
        flags |= FLAG_TEXT_TRANSFORM_LOWERCASE;
    } else if text.text_transform.contains(TextTransform::CAPITALIZE) {
        flags |= FLAG_TEXT_TRANSFORM_CAPITALIZE;
    }
    let overflow_x_value = overflow_mode(*cv.get_overflow_x());
    let text_overflow = &cv.get_text().text_overflow;
    let ellipsis_end = if text_overflow.sides_are_logical || ltr {
        matches!(&text_overflow.second, TextOverflowSide::Ellipsis)
    } else {
        matches!(&text_overflow.first, TextOverflowSide::Ellipsis)
    };
    let text_overflow_ellipsis = ellipsis_end
        && !white_space_value.allows_wrap()
        && !matches!(overflow_x_value, OverflowMode::Visible);
    let clone_decoration = matches!(border.box_decoration_break, BoxDecorationBreak::Clone);
    if matches!(&pos.column_gap, NonNegativeLengthPercentageOrNormal::Normal) {
        flags |= FLAG_COLUMN_GAP_NORMAL;
    }
    if matches!(&pos.row_gap, NonNegativeLengthPercentageOrNormal::Normal) {
        flags |= FLAG_ROW_GAP_NORMAL;
    }
    let auto_columns = implicit_tracks(&pos.grid_auto_columns);
    let auto_rows = implicit_tracks(&pos.grid_auto_rows);
    let grid_rare = build_grid_rare(
        &pos.grid_template_columns,
        &pos.grid_template_rows,
        &pos.grid_template_areas,
        auto_columns.clone(),
        auto_rows.clone(),
        &pos.grid_column_start,
        &pos.grid_column_end,
        &pos.grid_row_start,
        &pos.grid_row_end,
    );
    let reference_size = transform_reference_size(
        size_value(&pos.width),
        size_value(&pos.height),
        &padding_values,
        &border_values,
        box_sizing(*cv.get_box_sizing()),
    );
    let transform_origin = &box_style.transform_origin;
    let (origin_px_x, origin_pct_x) = origin_parts(&transform_origin.horizontal);
    let (origin_px_y, origin_pct_y) = origin_parts(&transform_origin.vertical);
    let transform_origin_px = [origin_px_x, origin_px_y];
    let mut transform_origin_pct = [origin_pct_x, origin_pct_y];
    let mut transform_state: Option<TransformState> = None;
    let mut transform_perspective: Option<Box<[f32; 16]>> = None;
    let transform = if transform_list_has {
        compose_transform_mat4(
            &box_style.transform,
            &box_style.translate,
            &box_style.rotate,
            &box_style.scale,
            (Some(0.0), Some(0.0)),
        )
        .and_then(|(base, is_3d)| {
            let (width_matrix, _) = compose_transform_mat4(
                &box_style.transform,
                &box_style.translate,
                &box_style.rotate,
                &box_style.scale,
                (Some(1.0), Some(0.0)),
            )?;
            let (height_matrix, _) = compose_transform_mat4(
                &box_style.transform,
                &box_style.translate,
                &box_style.rotate,
                &box_style.scale,
                (Some(0.0), Some(1.0)),
            )?;
            let mut coeff_w = [0.0f32; 16];
            let mut coeff_h = [0.0f32; 16];
            let mut has_percent = false;
            for i in 0..16 {
                coeff_w[i] = width_matrix[i] - base[i];
                coeff_h[i] = height_matrix[i] - base[i];
                if coeff_w[i] != 0.0 || coeff_h[i] != 0.0 {
                    has_percent = true;
                }
            }
            if let (Some(width), Some(height)) = reference_size {
                let mut matrix = base;
                for i in 0..16 {
                    matrix[i] += coeff_w[i] * width + coeff_h[i] * height;
                }
                if matrix[3] != 0.0 || matrix[7] != 0.0 {
                    transform_perspective = Some(Box::new(conjugate_mat4_origin(
                        &matrix,
                        transform_origin_px[0],
                        transform_origin_px[1],
                    )));
                    return None;
                }
                let projected = project_mat4(&matrix)?;
                if is_3d {
                    let ox = transform_origin_pct[0] * width + transform_origin_px[0];
                    let oy = transform_origin_pct[1] * height + transform_origin_px[1];
                    transform_origin_pct = [0.0, 0.0];
                    return Some(mul_matrix(
                        [1.0, 0.0, 0.0, 1.0, ox, oy],
                        mul_matrix(projected, [1.0, 0.0, 0.0, 1.0, -ox, -oy]),
                    ));
                }
                Some(conjugate_origin_px(projected, transform_origin_px))
            } else if has_percent || is_3d || base[3] != 0.0 || base[7] != 0.0 {
                transform_state = Some(TransformState {
                    deferred: DeferredTransform {
                        c: base,
                        w: coeff_w,
                        h: coeff_h,
                        is_3d,
                        origin_pct: transform_origin_pct,
                        origin_px: transform_origin_px,
                    },
                    resolved: Cell::new(None),
                    resolved_perspective: Cell::new(None),
                    origin_pct: Cell::new(transform_origin_pct),
                });
                None
            } else {
                Some(conjugate_origin_px(
                    project_mat4(&base)?,
                    transform_origin_px,
                ))
            }
        })
    } else {
        None
    };
    let content_none = matches!(cv.get_content(), Content::None);
    let content_image = content_has_image(cv.get_content());
    let content_text = content_text(cv.get_content());
    let content_pieces = content_pieces(cv.get_content());
    let (contain_intrinsic_width, contain_intrinsic_width_auto) =
        contain_intrinsic_length(pos.get_contain_intrinsic_width());
    let (contain_intrinsic_height, contain_intrinsic_height_auto) =
        contain_intrinsic_length(pos.get_contain_intrinsic_height());
    let anchor_rare_value = anchor_rare(cv, &pos, align_self_flags, justify_self_flags);
    let align_content_unsafe = align_content_flags.contains(AlignFlags::UNSAFE);
    let align_self_unsafe = align_self_flags.contains(AlignFlags::UNSAFE);
    let justify_self_unsafe = justify_self_flags.contains(AlignFlags::UNSAFE);
    let block_align = match *cv.get_text_align() {
        StyloTextAlign::MozLeft => Some(AlignValue::Left),
        StyloTextAlign::MozCenter => Some(AlignValue::Center),
        StyloTextAlign::MozRight => Some(AlignValue::Right),
        _ => None,
    };
    let hides_baselines = contain.contains(Contain::LAYOUT) || content_visibility_contained;
    let has_rare = transform.is_some()
        || transform_perspective.is_some()
        || transform_state.is_some()
        || transform_origin_pct != [0.5, 0.5]
        || content_text.is_some()
        || !content_pieces.is_empty()
        || content_none
        || content_image
        || align_content_unsafe
        || align_self_unsafe
        || justify_self_unsafe
        || grid_rare.is_some()
        || column_count > 0
        || column_width.is_some()
        || column_height.is_some()
        || column_fill != ColumnFill::Balance
        || column_wrap != ColumnWrap::Auto
        || column_span != ColumnSpan::None
        || text_overflow_ellipsis
        || clone_decoration
        || block_align.is_some()
        || contain_intrinsic_width.is_some()
        || contain_intrinsic_height.is_some()
        || contain_intrinsic_width_auto
        || contain_intrinsic_height_auto
        || hides_baselines
        || anchor_rare_value.is_some();
    let rare = has_rare.then(|| {
        Arc::new(RareBoxStyle {
            transform,
            transform_perspective,
            transform_origin_pct,
            content_text,
            content_pieces,
            content_none,
            content_image,
            align_content_unsafe,
            align_self_unsafe,
            justify_self_unsafe,
            grid: grid_rare,
            column_count,
            column_width,
            column_height,
            column_fill,
            column_wrap,
            column_span,
            text_overflow_ellipsis,
            clone_decoration,
            block_align,
            contain_intrinsic_width,
            contain_intrinsic_height,
            contain_intrinsic_width_auto,
            contain_intrinsic_height_auto,
            keeps_auto_min: [false; 2],
            hides_baselines,
            anchor: anchor_rare_value,
        })
    });
    if let (Some(state), Some(rare_ref)) = (transform_state, rare.as_ref()) {
        let key = Arc::as_ptr(rare_ref) as *const RareBoxStyle as usize;
        DEFERRED_TRANSFORMS.with(|map| {
            map.borrow_mut().insert(key, state);
        });
    }

    let subgrid_allowed = !matches!(
        position_kind(box_style.position),
        PositionKind::Absolute | PositionKind::Fixed
    ) && !(box_style.contain.contains(Contain::LAYOUT)
        || box_style.contain.contains(Contain::PAINT)
        || box_style.contain.contains(Contain::STRICT)
        || box_style.contain.contains(Contain::CONTENT))
        && !box_style.get_container_type().is_size_container_type();
    let grid_template_columns = track_list(&pos.grid_template_columns, subgrid_allowed);
    let grid_template_rows = track_list(&pos.grid_template_rows, subgrid_allowed);
    BoxStyle {
        display,
        position: position_kind(box_style.position),
        float: float_side(box_style.float, ltr),
        clear: clear_side(box_style.clear, ltr),
        box_sizing: box_sizing(*cv.get_box_sizing()),
        writing_mode: writing_mode(*inherited_box.get_writing_mode()),
        text_orientation: text_orientation(*inherited_box.get_text_orientation()),
        direction,
        width: size_value(&pos.width),
        height: size_value(&pos.height),
        min_width: size_value(&pos.min_width),
        min_height: size_value(&pos.min_height),
        max_width: max_size_value(&pos.max_width),
        max_height: max_size_value(&pos.max_height),
        aspect_ratio: aspect_ratio_value,
        margin: margin_values,
        padding: padding_values,
        border: border_values,
        inset: [
            inset_value(&pos.top),
            inset_value(&pos.right),
            inset_value(&pos.bottom),
            inset_value(&pos.left),
        ],
        overflow_x: overflow_x_value,
        overflow_y: overflow_mode(*cv.get_overflow_y()),
        z_index,
        opacity: effects.opacity,
        flags,
        order: *cv.get_order(),
        flex_direction: flex_dir,
        flex_wrap: flex_wrap(pos.flex_wrap),
        flex_grow: pos.flex_grow.0,
        flex_shrink: pos.flex_shrink.0,
        flex_basis: flex_basis(&pos.flex_basis),
        align_items: align_value(align_items_flags),
        align_self: align_value(align_self_flags),
        align_content: align_value(align_content_flags),
        justify_content: align_value(justify_content_flags),
        justify_items: align_value(justify_items_flags),
        justify_self: align_value(justify_self_flags),
        row_gap: gap_length(&pos.row_gap),
        column_gap: gap_length(&pos.column_gap),
        grid_template_columns,
        grid_template_rows,
        grid_auto_columns: auto_columns.first().cloned().unwrap_or(TrackSize::Auto),
        grid_auto_rows: auto_rows.first().cloned().unwrap_or(TrackSize::Auto),
        grid_auto_flow_column: !pos.grid_auto_flow.contains(GridAutoFlow::ROW),
        grid_auto_flow_dense: pos.grid_auto_flow.contains(GridAutoFlow::DENSE),
        grid_column: (
            grid_line(&pos.grid_column_start),
            grid_line(&pos.grid_column_end),
        ),
        grid_row: (grid_line(&pos.grid_row_start), grid_line(&pos.grid_row_end)),
        table_layout: table_layout(*cv.get_table_layout()),
        border_collapse: border_collapse(inherited_table.border_collapse),
        border_spacing: (
            layout_length(inherited_table.border_spacing.0.width.px()),
            layout_length(inherited_table.border_spacing.0.height.px()),
        ),
        caption_side: caption_side(inherited_table.caption_side),
        font_size: used_font_size(adjusted_font_size),
        line_height: line_height(font.line_height, font_size),
        font_families: FontFamilies::new(font_families, font_caps, font_settings),
        generic_family,
        font_weight: font.font_weight.value(),
        font_style: font_style(font.font_style),
        font_stretch: font.font_width.to_percentage().0 * 100.0,
        font_kerning: !matches!(font.font_kerning, FontKerning::None),
        font_ligatures: font_ligatures(font.font_variant_ligatures),
        text_align: text_align(*cv.get_text_align()),
        text_align_last: text_align_last(text.text_align_last),
        white_space: white_space_value,
        text_wrap: text_wrap_style(text.text_wrap_style),
        text_indent: length_pct(&text.text_indent.length),
        indented_lines: IndentedLines::new(text.text_indent.hanging, text.text_indent.each_line),
        word_break: word_break(text.word_break),
        overflow_wrap: if matches!(text.word_break, StyloWordBreak::BreakWord) {
            OverflowWrap::Anywhere
        } else {
            overflow_wrap(text.overflow_wrap)
        },
        line_break: line_break(text.line_break),
        hyphens_none: matches!(text.hyphens, Hyphens::None),
        orphans: inherited_box.orphans.clamp(1, 255) as u8,
        widows: inherited_box.widows.clamp(1, 255) as u8,
        vertical_align: vertical_align(box_style.alignment_baseline, &box_style.baseline_shift),
        tab_size,
        tab_size_is_length,
        letter_spacing: clamp_used_length(
            text.letter_spacing.0.resolve(Length::new(font_size)).px(),
        ),
        word_spacing: clamp_used_length(text.word_spacing.resolve(Length::new(font_size)).px()),
        visibility_hidden: !matches!(inherited_box.visibility, Visibility::Visible),
        pointer_events_none: matches!(inherited_ui.pointer_events, PointerEvents::None),
        list_style_type: list_style_type(&list.list_style_type.0),
        list_style_inside: matches!(list.list_style_position, ListStylePosition::Inside),
        ruby_under: matches!(
            text.ruby_position,
            style::values::computed::RubyPosition::Under
                | style::values::computed::RubyPosition::AlternateUnder
        ),
        ruby_overhang: match text.ruby_overhang {
            style::values::computed::RubyOverhang::Auto => RubyOverhang::Auto,
            style::values::computed::RubyOverhang::Spaces => RubyOverhang::Spaces,
            style::values::computed::RubyOverhang::None => RubyOverhang::None,
        },
        ruby_align: match text.ruby_align {
            style::values::computed::RubyAlign::Start => RubyAlign::Start,
            style::values::computed::RubyAlign::Center => RubyAlign::Center,
            style::values::computed::RubyAlign::SpaceBetween => RubyAlign::SpaceBetween,
            style::values::computed::RubyAlign::SpaceAround => RubyAlign::SpaceAround,
        },
        rare,
        // Other boxes than a vertical `-webkit-box` show all their lines.
        line_clamp: line_clamp(&clamp).filter(|_| {
            cv.flags.contains(
                style::computed_value_flags::ComputedValueFlags::IS_WEBKIT_LINE_CLAMP_CONTEXT,
            )
        }),
        text_box: text_box_value(cv.get_text().text_box_trim, text.text_box_edge),
        break_before: break_between(box_style.break_before),
        break_after: break_between(box_style.break_after),
        break_inside: break_within(box_style.break_inside),
    }
}

/// The Stylo style struct pointers that a BoxStyle is extracted from, plus the line clamp flag.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct StylePtrs {
    box_: usize,
    position: usize,
    column: usize,
    margin: usize,
    padding: usize,
    border: usize,
    effects: usize,
    font: usize,
    inherited_text: usize,
    inherited_box: usize,
    inherited_table: usize,
    inherited_ui: usize,
    list: usize,
    svg: usize,
    counters: usize,
    text: usize,
    xul: usize,
    table: usize,
    line_clamp_context: bool,
}

pub(crate) const CHANGE_BOX: u16 = 1 << 0;
pub(crate) const CHANGE_POSITION: u16 = 1 << 1;
pub(crate) const CHANGE_MARGIN: u16 = 1 << 2;
pub(crate) const CHANGE_PADDING: u16 = 1 << 3;
pub(crate) const CHANGE_BORDER: u16 = 1 << 4;
pub(crate) const CHANGE_INHERITED_TEXT: u16 = 1 << 5;

fn addr<T>(value: &T) -> usize {
    value as *const T as usize
}

impl StylePtrs {
    pub(crate) fn of(cv: &ComputedValues) -> Self {
        Self {
            box_: addr(cv.get_box()),
            position: addr(cv.get_position()),
            column: addr(cv.get_column()),
            margin: addr(cv.get_margin()),
            padding: addr(cv.get_padding()),
            border: addr(cv.get_border()),
            effects: addr(cv.get_effects()),
            font: addr(cv.get_font()),
            inherited_text: addr(cv.get_inherited_text()),
            inherited_box: addr(cv.get_inherited_box()),
            inherited_table: addr(cv.get_inherited_table()),
            inherited_ui: addr(cv.get_inherited_ui()),
            list: addr(cv.get_list()),
            svg: addr(cv.get_svg()),
            counters: addr(cv.get_counters()),
            text: addr(cv.get_text()),
            xul: addr(cv.get_xul()),
            table: addr(cv.get_table()),
            line_clamp_context: cv.flags.contains(
                style::computed_value_flags::ComputedValueFlags::IS_WEBKIT_LINE_CLAMP_CONTEXT,
            ),
        }
    }

    /// Which style structs changed, or None when a struct outside the partial set changed.
    pub(crate) fn changes(&self, other: &Self) -> Option<u16> {
        let mut mask = 0;
        if self.box_ != other.box_ {
            mask |= CHANGE_BOX;
        }
        if self.position != other.position {
            mask |= CHANGE_POSITION;
        }
        if self.column != other.column
            || self.effects != other.effects
            || self.font != other.font
            || self.inherited_box != other.inherited_box
            || self.inherited_table != other.inherited_table
            || self.inherited_ui != other.inherited_ui
            || self.list != other.list
            || self.svg != other.svg
            || self.counters != other.counters
            || self.text != other.text
            || self.xul != other.xul
            || self.table != other.table
            || self.line_clamp_context != other.line_clamp_context
        {
            return None;
        }
        if self.margin != other.margin {
            mask |= CHANGE_MARGIN;
        }
        if self.padding != other.padding {
            mask |= CHANGE_PADDING;
        }
        if self.border != other.border {
            mask |= CHANGE_BORDER;
        }
        if self.inherited_text != other.inherited_text {
            mask |= CHANGE_INHERITED_TEXT;
        }
        Some(mask)
    }
}

fn set_flag(style: &mut BoxStyle, flag: u32, on: bool) {
    if on {
        style.flags |= flag;
    } else {
        style.flags &= !flag;
    }
}

fn inline_edges(style: &BoxStyle) -> bool {
    style.padding.iter().any(|&value| length_pct_nonzero(value))
        || style.border.iter().any(|&width| width != 0.0)
        || style.margin.iter().any(|&value| margin_nonzero(value))
        || style.opacity < 1.0
}

fn update_edges(cv: &ComputedValues, style: &mut BoxStyle, change: u16) -> bool {
    match change {
        CHANGE_MARGIN => {
            let pos = cv.get_position();
            let anchor = anchor_rare(cv, &pos, pos.align_self.0, pos.justify_self.0);
            if anchor.is_some() && style.rare.is_none() {
                return false;
            }
            let margin = cv.get_margin();
            style.margin = [
                margin_value(&margin.margin_top),
                margin_value(&margin.margin_right),
                margin_value(&margin.margin_bottom),
                margin_value(&margin.margin_left),
            ];
            if let Some(rare) = style.rare.as_mut() {
                Arc::make_mut(rare).anchor = anchor;
            }
        }
        CHANGE_PADDING => {
            if style.flags & FLAG_HAS_TRANSFORM != 0 {
                return false;
            }
            let padding = cv.get_padding();
            style.padding = [
                length_pct(&padding.padding_top.0),
                length_pct(&padding.padding_right.0),
                length_pct(&padding.padding_bottom.0),
                length_pct(&padding.padding_left.0),
            ];
        }
        CHANGE_BORDER => {
            if style.flags & FLAG_HAS_TRANSFORM != 0 {
                return false;
            }
            let border = cv.get_border();
            let clone_decoration = matches!(border.box_decoration_break, BoxDecorationBreak::Clone);
            if clone_decoration && style.rare.is_none() {
                return false;
            }
            style.border = [
                border_width(&border.border_top_width, border.border_top_style),
                border_width(&border.border_right_width, border.border_right_style),
                border_width(&border.border_bottom_width, border.border_bottom_style),
                border_width(&border.border_left_width, border.border_left_style),
            ];
            if let Some(rare) = style.rare.as_mut() {
                Arc::make_mut(rare).clone_decoration = clone_decoration;
            }
        }
        _ => return false,
    }
    set_flag(style, FLAG_HAS_INLINE_EDGES, inline_edges(style));
    true
}

fn update_box_fields(
    cv: &ComputedValues,
    box_style: &style::properties::style_structs::Box,
    display: DisplayMode,
    style: &mut BoxStyle,
) {
    let ltr = style.direction == Direction::Ltr;
    style.display = display;
    style.position = position_kind(box_style.position);
    style.float = float_side(box_style.float, ltr);
    style.clear = clear_side(box_style.clear, ltr);
    style.overflow_x = overflow_mode(*cv.get_overflow_x());
    style.overflow_y = overflow_mode(*cv.get_overflow_y());
    style.vertical_align = vertical_align(box_style.alignment_baseline, &box_style.baseline_shift);
    style.break_before = break_between(box_style.break_before);
    style.break_after = break_between(box_style.break_after);
    style.break_inside = break_within(box_style.break_inside);
    let clamp = box_style.slow_clone_line_clamp();
    style.line_clamp = line_clamp(&clamp).filter(|_| {
        cv.flags
            .contains(style::computed_value_flags::ComputedValueFlags::IS_WEBKIT_LINE_CLAMP_CONTEXT)
    });
}

fn update_box_flags(
    cv: &ComputedValues,
    box_style: &style::properties::style_structs::Box,
    display: DisplayMode,
    style: &mut BoxStyle,
) {
    let contain = box_style.contain;
    let content_visibility = *box_style.get_content_visibility();
    let skips_contents = content_visibility == ContentVisibility::Hidden;
    let contained = skips_contents || content_visibility == ContentVisibility::Auto;
    let container_type = box_style.get_container_type();
    let contain_cb = contain.contains(Contain::LAYOUT)
        || contain.contains(Contain::PAINT)
        || contain.contains(Contain::STRICT)
        || contain.contains(Contain::CONTENT)
        || contained
        || box_style
            .will_change
            .bits
            .intersects(WillChangeBits::CONTAIN);
    let clips_paint_contain = contain.contains(Contain::PAINT)
        || contain.contains(Contain::STRICT)
        || contain.contains(Contain::CONTENT)
        || contained;
    let applies = containment_applies_to_display(display);
    let block_size = applies
        && (contain.contains(Contain::BLOCK_SIZE)
            || skips_contents
            || container_type.contains(ContainerType::SIZE));
    let inline_size = applies
        && (block_size
            || contain.contains(Contain::INLINE_SIZE)
            || container_type.contains(ContainerType::INLINE_SIZE));
    set_flag(style, FLAG_HAS_TRANSFORM, false);
    set_flag(
        style,
        FLAG_HAS_ISOLATION,
        matches!(box_style.isolation, Isolation::Isolate),
    );
    set_flag(
        style,
        FLAG_HAS_PERSPECTIVE,
        !matches!(box_style.perspective, Perspective::None),
    );
    set_flag(
        style,
        FLAG_HAS_WILL_CHANGE_CB,
        will_change_fixed_cb(&box_style.will_change),
    );
    set_flag(
        style,
        FLAG_HAS_WILL_CHANGE_STACKING,
        will_change_stacking(&box_style.will_change),
    );
    set_flag(style, FLAG_HAS_CONTAIN_CB, contain_cb);
    set_flag(style, FLAG_CLIPS_PAINT_CONTAIN, clips_paint_contain);
    set_flag(style, FLAG_HAS_SIZE_CONTAINMENT, block_size);
    set_flag(style, FLAG_HAS_INLINE_SIZE_CONTAINMENT, inline_size);
    set_flag(style, FLAG_SKIPS_CONTENTS, skips_contents);
    set_flag(
        style,
        FLAG_IS_SIZE_CONTAINER,
        container_type.is_size_container_type(),
    );
    set_flag(
        style,
        FLAG_INLINE_LIST_ITEM,
        box_style.display.is_list_item() && box_style.display.outside() == DisplayOutside::Inline,
    );
    set_flag(
        style,
        FLAG_ORIGINAL_INLINE_LEVEL,
        matches!(
            position_kind(box_style.position),
            PositionKind::Absolute | PositionKind::Fixed
        ) && box_style.original_display.outside() == DisplayOutside::Inline,
    );
    let pos = cv.get_position();
    if matches!(pos.grid_template_columns, GridTemplateComponent::Subgrid(_))
        || matches!(pos.grid_template_rows, GridTemplateComponent::Subgrid(_))
    {
        let subgrid_allowed =
            !matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
                && !(contain.contains(Contain::LAYOUT)
                    || contain.contains(Contain::PAINT)
                    || contain.contains(Contain::STRICT)
                    || contain.contains(Contain::CONTENT))
                && !container_type.is_size_container_type();
        style.grid_template_columns = track_list(&pos.grid_template_columns, subgrid_allowed);
        style.grid_template_rows = track_list(&pos.grid_template_rows, subgrid_allowed);
    }
}

fn update_box_rare(
    cv: &ComputedValues,
    box_style: &style::properties::style_structs::Box,
    style: &mut BoxStyle,
) -> bool {
    let pos = cv.get_position();
    let origin = &box_style.transform_origin;
    let (_, origin_pct_x) = origin_parts(&origin.horizontal);
    let (_, origin_pct_y) = origin_parts(&origin.vertical);
    let origin_pct = [origin_pct_x, origin_pct_y];
    let content_visibility = *box_style.get_content_visibility();
    let contained = content_visibility == ContentVisibility::Hidden
        || content_visibility == ContentVisibility::Auto;
    let hides_baselines = box_style.contain.contains(Contain::LAYOUT) || contained;
    let (ellipsis, _) = text_rare(cv, style, style.white_space);
    let anchor = anchor_rare(cv, &pos, pos.align_self.0, pos.justify_self.0);
    let needs = origin_pct != [0.5, 0.5] || hides_baselines || ellipsis || anchor.is_some();
    if needs && style.rare.is_none() {
        return false;
    }
    if let Some(rare) = style.rare.as_mut() {
        let rare = Arc::make_mut(rare);
        rare.transform_origin_pct = origin_pct;
        rare.hides_baselines = hides_baselines;
        rare.text_overflow_ellipsis = ellipsis;
        rare.anchor = anchor;
    }
    true
}

fn update_box(cv: &ComputedValues, style: &mut BoxStyle) -> bool {
    let box_style = cv.get_box();
    let transform_list_has = !box_style.transform.0.is_empty()
        || !matches!(box_style.translate, Translate::None)
        || !matches!(box_style.rotate, Rotate::None)
        || !matches!(box_style.scale, Scale::None);
    if style.flags & FLAG_HAS_TRANSFORM != 0 || transform_list_has {
        return false;
    }
    let display = display_mode(box_style.display);
    update_box_fields(cv, box_style, display, style);
    update_box_flags(cv, box_style, display, style);
    update_box_rare(cv, box_style, style)
}

struct PositionRare {
    grid: Option<Box<GridRareStyle>>,
    contain_w: Option<f32>,
    contain_h: Option<f32>,
    contain_w_auto: bool,
    contain_h_auto: bool,
    anchor: Option<Box<AnchorRare>>,
}

impl PositionRare {
    fn any(&self) -> bool {
        self.grid.is_some()
            || self.contain_w.is_some()
            || self.contain_h.is_some()
            || self.contain_w_auto
            || self.contain_h_auto
            || self.anchor.is_some()
    }
}

fn position_rare(
    cv: &ComputedValues,
    pos: &Position,
    align_self: AlignFlags,
    justify_self: AlignFlags,
    auto_columns: &[TrackSize],
    auto_rows: &[TrackSize],
) -> PositionRare {
    let grid = build_grid_rare(
        &pos.grid_template_columns,
        &pos.grid_template_rows,
        &pos.grid_template_areas,
        auto_columns.to_vec(),
        auto_rows.to_vec(),
        &pos.grid_column_start,
        &pos.grid_column_end,
        &pos.grid_row_start,
        &pos.grid_row_end,
    );
    let (contain_w, contain_w_auto) = contain_intrinsic_length(pos.get_contain_intrinsic_width());
    let (contain_h, contain_h_auto) = contain_intrinsic_length(pos.get_contain_intrinsic_height());
    PositionRare {
        grid,
        contain_w,
        contain_h,
        contain_w_auto,
        contain_h_auto,
        anchor: anchor_rare(cv, pos, align_self, justify_self),
    }
}

fn update_position_sizes(cv: &ComputedValues, pos: &Position, style: &mut BoxStyle) {
    let aspect = aspect_ratio(pos.aspect_ratio);
    style.box_sizing = box_sizing(*cv.get_box_sizing());
    style.width = size_value(&pos.width);
    style.height = size_value(&pos.height);
    style.min_width = size_value(&pos.min_width);
    style.min_height = size_value(&pos.min_height);
    style.max_width = max_size_value(&pos.max_width);
    style.max_height = max_size_value(&pos.max_height);
    style.aspect_ratio = aspect;
    style.inset = [
        inset_value(&pos.top),
        inset_value(&pos.right),
        inset_value(&pos.bottom),
        inset_value(&pos.left),
    ];
    style.z_index = match *cv.get_z_index() {
        ZIndex::Integer(value) => Some(value),
        ZIndex::Auto => None,
    };
    style.order = *cv.get_order();
    set_flag(
        style,
        FLAG_ASPECT_RATIO_AUTO,
        pos.aspect_ratio.auto && aspect.is_some(),
    );
}

fn update_position_flex(pos: &Position, not_webkit_box: bool, style: &mut BoxStyle) {
    let align_items = pos.align_items.0;
    let align_self = pos.align_self.0;
    let align_content = pos.align_content.primary();
    let justify_content = pos.justify_content.primary();
    let justify_items = (pos.justify_items.computed.0).0;
    let justify_self = pos.justify_self.0;
    if not_webkit_box {
        style.flex_direction = flex_direction(pos.flex_direction);
    }
    style.flex_wrap = flex_wrap(pos.flex_wrap);
    style.flex_grow = pos.flex_grow.0;
    style.flex_shrink = pos.flex_shrink.0;
    style.flex_basis = flex_basis(&pos.flex_basis);
    style.align_items = align_value(align_items);
    style.align_self = align_value(align_self);
    style.align_content = align_value(align_content);
    style.justify_content = align_value(justify_content);
    style.justify_items = align_value(justify_items);
    style.justify_self = align_value(justify_self);
    style.row_gap = gap_length(&pos.row_gap);
    style.column_gap = gap_length(&pos.column_gap);
    set_flag(
        style,
        FLAG_SAFE_ALIGN_ITEMS,
        align_items.contains(AlignFlags::SAFE),
    );
    set_flag(
        style,
        FLAG_SAFE_ALIGN_SELF,
        align_self.contains(AlignFlags::SAFE),
    );
    set_flag(
        style,
        FLAG_SAFE_ALIGN_CONTENT,
        align_content.contains(AlignFlags::SAFE),
    );
    set_flag(
        style,
        FLAG_SAFE_JUSTIFY_CONTENT,
        justify_content.contains(AlignFlags::SAFE),
    );
    set_flag(
        style,
        FLAG_SAFE_JUSTIFY_ITEMS,
        justify_items.contains(AlignFlags::SAFE),
    );
    set_flag(
        style,
        FLAG_SAFE_JUSTIFY_SELF,
        justify_self.contains(AlignFlags::SAFE),
    );
    set_flag(
        style,
        FLAG_COLUMN_GAP_NORMAL,
        matches!(&pos.column_gap, NonNegativeLengthPercentageOrNormal::Normal),
    );
    set_flag(
        style,
        FLAG_ROW_GAP_NORMAL,
        matches!(&pos.row_gap, NonNegativeLengthPercentageOrNormal::Normal),
    );
}

fn update_position_grid(
    pos: &Position,
    subgrid_allowed: bool,
    auto_columns: &[TrackSize],
    auto_rows: &[TrackSize],
    style: &mut BoxStyle,
) {
    style.grid_template_columns = track_list(&pos.grid_template_columns, subgrid_allowed);
    style.grid_template_rows = track_list(&pos.grid_template_rows, subgrid_allowed);
    style.grid_auto_columns = auto_columns.first().cloned().unwrap_or(TrackSize::Auto);
    style.grid_auto_rows = auto_rows.first().cloned().unwrap_or(TrackSize::Auto);
    style.grid_auto_flow_column = !pos.grid_auto_flow.contains(GridAutoFlow::ROW);
    style.grid_auto_flow_dense = pos.grid_auto_flow.contains(GridAutoFlow::DENSE);
    style.grid_column = (
        grid_line(&pos.grid_column_start),
        grid_line(&pos.grid_column_end),
    );
    style.grid_row = (grid_line(&pos.grid_row_start), grid_line(&pos.grid_row_end));
}

fn update_position(cv: &ComputedValues, style: &mut BoxStyle) -> bool {
    if style.flags & FLAG_HAS_TRANSFORM != 0 {
        return false;
    }
    let pos = cv.get_position();
    let box_style = cv.get_box();
    let auto_columns = implicit_tracks(&pos.grid_auto_columns);
    let auto_rows = implicit_tracks(&pos.grid_auto_rows);
    let rare = position_rare(
        cv,
        &pos,
        pos.align_self.0,
        pos.justify_self.0,
        &auto_columns,
        &auto_rows,
    );
    if rare.any() && style.rare.is_none() {
        return false;
    }
    let subgrid_allowed = !matches!(
        position_kind(box_style.position),
        PositionKind::Absolute | PositionKind::Fixed
    ) && !(box_style.contain.contains(Contain::LAYOUT)
        || box_style.contain.contains(Contain::PAINT)
        || box_style.contain.contains(Contain::STRICT)
        || box_style.contain.contains(Contain::CONTENT))
        && !box_style.get_container_type().is_size_container_type();
    update_position_sizes(cv, &pos, style);
    let not_webkit_box = box_style.display.inside() != DisplayInside::WebkitBox;
    update_position_flex(&pos, not_webkit_box, style);
    update_position_grid(&pos, subgrid_allowed, &auto_columns, &auto_rows, style);
    if let Some(entry) = style.rare.as_mut() {
        let entry = Arc::make_mut(entry);
        entry.align_content_unsafe = pos.align_content.primary().contains(AlignFlags::UNSAFE);
        entry.align_self_unsafe = pos.align_self.0.contains(AlignFlags::UNSAFE);
        entry.justify_self_unsafe = pos.justify_self.0.contains(AlignFlags::UNSAFE);
        entry.grid = rare.grid;
        entry.contain_intrinsic_width = rare.contain_w;
        entry.contain_intrinsic_height = rare.contain_h;
        entry.contain_intrinsic_width_auto = rare.contain_w_auto;
        entry.contain_intrinsic_height_auto = rare.contain_h_auto;
        entry.anchor = rare.anchor;
    }
    true
}

fn text_rare(
    cv: &ComputedValues,
    style: &BoxStyle,
    white_space: WhiteSpaceMode,
) -> (bool, Option<AlignValue>) {
    let text_overflow = &cv.get_text().text_overflow;
    let ellipsis = if text_overflow.sides_are_logical || style.direction == Direction::Ltr {
        matches!(&text_overflow.second, TextOverflowSide::Ellipsis)
    } else {
        matches!(&text_overflow.first, TextOverflowSide::Ellipsis)
    };
    let ellipsis = ellipsis
        && !white_space.allows_wrap()
        && !matches!(style.overflow_x, OverflowMode::Visible);
    let block_align = match *cv.get_text_align() {
        StyloTextAlign::MozLeft => Some(AlignValue::Left),
        StyloTextAlign::MozCenter => Some(AlignValue::Center),
        StyloTextAlign::MozRight => Some(AlignValue::Right),
        _ => None,
    };
    (ellipsis, block_align)
}

fn update_text_metrics(
    cv: &ComputedValues,
    text: &style::properties::style_structs::InheritedText,
    style: &mut BoxStyle,
) {
    let font_size = cv.get_font().font_size.used_size.0.px();
    let (tab_size, tab_size_is_length) = match text.tab_size {
        NonNegativeLengthOrNumber::Number(number) => (number.0, false),
        NonNegativeLengthOrNumber::Length(length) => (length.px(), true),
    };
    style.tab_size = tab_size;
    style.tab_size_is_length = tab_size_is_length;
    style.letter_spacing =
        clamp_used_length(text.letter_spacing.0.resolve(Length::new(font_size)).px());
    style.word_spacing = clamp_used_length(text.word_spacing.resolve(Length::new(font_size)).px());
    style.ruby_under = matches!(
        text.ruby_position,
        style::values::computed::RubyPosition::Under
            | style::values::computed::RubyPosition::AlternateUnder
    );
    style.ruby_overhang = match text.ruby_overhang {
        style::values::computed::RubyOverhang::Auto => RubyOverhang::Auto,
        style::values::computed::RubyOverhang::Spaces => RubyOverhang::Spaces,
        style::values::computed::RubyOverhang::None => RubyOverhang::None,
    };
    style.ruby_align = match text.ruby_align {
        style::values::computed::RubyAlign::Start => RubyAlign::Start,
        style::values::computed::RubyAlign::Center => RubyAlign::Center,
        style::values::computed::RubyAlign::SpaceBetween => RubyAlign::SpaceBetween,
        style::values::computed::RubyAlign::SpaceAround => RubyAlign::SpaceAround,
    };
    style.text_box = text_box_value(cv.get_text().text_box_trim, text.text_box_edge);
}

fn update_inherited_text(cv: &ComputedValues, style: &mut BoxStyle) -> bool {
    let text = cv.get_inherited_text();
    let white_space_value = text_white_space(cv);
    let (text_overflow_ellipsis, block_align) = text_rare(cv, style, white_space_value);
    if (text_overflow_ellipsis || block_align.is_some()) && style.rare.is_none() {
        return false;
    }
    style.text_align = text_align(*cv.get_text_align());
    style.text_align_last = text_align_last(text.text_align_last);
    style.white_space = white_space_value;
    style.text_wrap = text_wrap_style(text.text_wrap_style);
    style.text_indent = length_pct(&text.text_indent.length);
    style.indented_lines = IndentedLines::new(text.text_indent.hanging, text.text_indent.each_line);
    style.word_break = word_break(text.word_break);
    style.overflow_wrap = if matches!(text.word_break, StyloWordBreak::BreakWord) {
        OverflowWrap::Anywhere
    } else {
        overflow_wrap(text.overflow_wrap)
    };
    style.line_break = line_break(text.line_break);
    style.hyphens_none = matches!(text.hyphens, Hyphens::None);
    update_text_metrics(cv, text, style);
    set_flag(
        style,
        FLAG_TEXT_SPACING_TRIM_NONE,
        matches!(text.text_spacing_trim, StyloTextSpacingTrim::SpaceAll),
    );
    let transform = text.text_transform;
    set_flag(
        style,
        FLAG_TEXT_TRANSFORM_UPPERCASE,
        transform.contains(TextTransform::UPPERCASE),
    );
    set_flag(
        style,
        FLAG_TEXT_TRANSFORM_LOWERCASE,
        transform.contains(TextTransform::LOWERCASE),
    );
    set_flag(
        style,
        FLAG_TEXT_TRANSFORM_CAPITALIZE,
        transform.contains(TextTransform::CAPITALIZE),
    );
    if let Some(rare) = style.rare.as_mut() {
        let rare = Arc::make_mut(rare);
        rare.text_overflow_ellipsis = text_overflow_ellipsis;
        rare.block_align = block_align;
    }
    true
}

/// Update a copied BoxStyle from the one style struct that changed, or return false to extract it
/// again. A transform, or a rare field that appears for the first time, needs the whole style.
pub(crate) fn update_box_style(cv: &ComputedValues, style: &mut BoxStyle, changes: u16) -> bool {
    if changes & CHANGE_BOX != 0 && !update_box(cv, style) {
        return false;
    }
    for change in [CHANGE_MARGIN, CHANGE_PADDING, CHANGE_BORDER] {
        if changes & change != 0 && !update_edges(cv, style, change) {
            return false;
        }
    }
    if changes & CHANGE_POSITION != 0 && !update_position(cv, style) {
        return false;
    }
    changes & CHANGE_INHERITED_TEXT == 0 || update_inherited_text(cv, style)
}

fn font_families(value: &FontFamily) -> (Vec<FontFamilyEntry>, GenericFamily) {
    let mut singles = value.families.iter();
    match (singles.next(), singles.next()) {
        (None, _) => return (Vec::new(), GenericFamily::Serif),
        (Some(SingleFontFamily::Generic(GenericFontFamily::Serif)), None) => {
            return (Vec::new(), GenericFamily::Serif);
        }
        _ => {}
    }
    let mut families = Vec::new();
    let mut generic = GenericFamily::Serif;
    let mut has_generic = false;
    for single in value.families.iter() {
        match single {
            SingleFontFamily::FamilyName(name) => {
                families.push(FontFamilyEntry::Named(Arc::from(&*name.name)));
            }
            SingleFontFamily::Generic(g) => {
                let mapped = generic_family(*g);
                if !has_generic {
                    generic = mapped;
                    has_generic = true;
                }
                families.push(FontFamilyEntry::Generic(mapped));
            }
        }
    }
    (families, generic)
}

fn generic_family(value: GenericFontFamily) -> GenericFamily {
    match value {
        GenericFontFamily::Serif => GenericFamily::Serif,
        GenericFontFamily::SansSerif => GenericFamily::SansSerif,
        GenericFontFamily::Monospace => GenericFamily::Monospace,
        GenericFontFamily::Cursive => GenericFamily::Cursive,
        GenericFontFamily::Fantasy => GenericFamily::Fantasy,
        GenericFontFamily::SystemUi => GenericFamily::SystemUi,
        _ => GenericFamily::Serif,
    }
}

fn font_style(value: StyloFontStyle) -> FontStyle {
    if value == StyloFontStyle::ITALIC {
        return FontStyle::Italic;
    }
    let degrees = value.oblique_degrees();
    if degrees == 0.0 {
        FontStyle::Normal
    } else {
        FontStyle::Oblique(degrees)
    }
}

fn font_ligatures(value: FontVariantLigatures) -> bool {
    !value.contains(FontVariantLigatures::NONE)
        && !value.contains(FontVariantLigatures::NO_COMMON_LIGATURES)
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum FontVariantCapsMode {
    #[default]
    Normal,
    SmallCaps,
    AllSmallCaps,
    PetiteCaps,
    AllPetiteCaps,
    Unicase,
    TitlingCaps,
}

fn font_variant_caps_mode(value: style::values::computed::FontVariantCaps) -> FontVariantCapsMode {
    use style::values::computed::FontVariantCaps as Caps;
    match value {
        Caps::Normal => FontVariantCapsMode::Normal,
        Caps::SmallCaps => FontVariantCapsMode::SmallCaps,
        Caps::AllSmallCaps => FontVariantCapsMode::AllSmallCaps,
        Caps::PetiteCaps => FontVariantCapsMode::PetiteCaps,
        Caps::AllPetiteCaps => FontVariantCapsMode::AllPetiteCaps,
        Caps::Unicase => FontVariantCapsMode::Unicase,
        Caps::TitlingCaps => FontVariantCapsMode::TitlingCaps,
    }
}

fn font_feature_settings(
    settings: &style::values::computed::FontFeatureSettings,
) -> Vec<([u8; 4], u32)> {
    settings
        .0
        .iter()
        .map(|setting| {
            (
                setting.tag.0.to_be_bytes(),
                u32::try_from(setting.value).unwrap_or(0),
            )
        })
        .collect()
}

/// Whether a computed style is inline, and whether its position is static.
pub(crate) fn inline_position(cv: &ComputedValues) -> (bool, bool) {
    let b = cv.get_box();
    (
        display_mode(b.display) == DisplayMode::Inline,
        position_kind(b.position) == PositionKind::Static,
    )
}

/// Whether an atomic box can be placed by the quick line breaker: static position and baseline.
pub(crate) fn atomic_quick_ok(cv: &ComputedValues) -> bool {
    let b = cv.get_box();
    position_kind(b.position) == PositionKind::Static
        && matches!(
            vertical_align(b.alignment_baseline, &b.baseline_shift),
            VerticalAlign::Baseline
        )
}

fn vertical_align(baseline: AlignmentBaseline, shift: &BaselineShift) -> VerticalAlign {
    match shift {
        BaselineShift::Keyword(keyword) => match keyword {
            BaselineShiftKeyword::Sub => VerticalAlign::Sub,
            BaselineShiftKeyword::Super => VerticalAlign::Super,
            BaselineShiftKeyword::Top => VerticalAlign::Top,
            BaselineShiftKeyword::Center => VerticalAlign::Middle,
            BaselineShiftKeyword::Bottom => VerticalAlign::Bottom,
        },
        BaselineShift::Length(lp) => match length_pct(lp) {
            LengthPct::Px(0.0) => alignment_baseline(baseline),
            LengthPct::Px(px) => VerticalAlign::Length(px),
            LengthPct::Percent(pct) => VerticalAlign::Percent(pct),
            LengthPct::Calc { px: 0.0, pct } => VerticalAlign::Percent(pct),
            LengthPct::Calc { px, pct: 0.0 } => VerticalAlign::Length(px),
            LengthPct::Calc { px, pct } => VerticalAlign::Calc { px, pct },
            LengthPct::MinConstPct { .. }
            | LengthPct::MaxConstPct { .. }
            | LengthPct::CalcExpr(_) => VerticalAlign::Length(0.0),
        },
    }
}

fn alignment_baseline(value: AlignmentBaseline) -> VerticalAlign {
    match value {
        AlignmentBaseline::TextTop => VerticalAlign::TextTop,
        AlignmentBaseline::TextBottom => VerticalAlign::TextBottom,
        AlignmentBaseline::Middle | AlignmentBaseline::Central => VerticalAlign::Middle,
        _ => VerticalAlign::Baseline,
    }
}

fn list_style_type(value: &CounterStyle) -> ListStyleType {
    match value {
        CounterStyle::None => ListStyleType::None,
        CounterStyle::Name(name) => {
            let name: &str = &name.0;
            match name {
                "disc" => ListStyleType::Disc,
                "circle" => ListStyleType::Circle,
                "square" => ListStyleType::Square,
                "decimal" => ListStyleType::Decimal,
                "decimal-leading-zero" => ListStyleType::DecimalLeadingZero,
                "lower-roman" => ListStyleType::LowerRoman,
                "upper-roman" => ListStyleType::UpperRoman,
                "lower-alpha" | "lower-latin" => ListStyleType::LowerAlpha,
                "upper-alpha" | "upper-latin" => ListStyleType::UpperAlpha,
                "lower-greek" => ListStyleType::LowerGreek,
                "armenian" => ListStyleType::Armenian,
                "georgian" => ListStyleType::Georgian,
                "disclosure-open" => ListStyleType::DisclosureOpen,
                "disclosure-closed" => ListStyleType::DisclosureClosed,
                _ => ListStyleType::Other,
            }
        }
        _ => ListStyleType::Other,
    }
}

/// Whether `content` is one generated image, which replaces the element's contents. A `url()`
/// image keeps the element's children: its natural size is not known here.
fn content_has_image(value: &Content) -> bool {
    let Content::Items(items) = value else {
        return false;
    };
    let end = items.alt_start.min(items.items.len());
    matches!(
        items.items.get(..end),
        Some([ContentItem::Image(image)]) if !matches!(image, style::values::generics::image::GenericImage::Url(_))
    )
}

fn content_text(value: &Content) -> Option<String> {
    let Content::Items(items) = value else {
        return None;
    };
    let end = items.alt_start.min(items.items.len());
    let mut text = String::new();
    for item in &items.items[..end] {
        if let ContentItem::String(value) = item {
            text.push_str(value);
        }
    }
    Some(text)
}

fn content_pieces(value: &Content) -> Box<[ContentPiece]> {
    let Content::Items(items) = value else {
        return Box::new([]);
    };
    let end = items.alt_start.min(items.items.len());
    let mut pieces = Vec::new();
    let mut images = 0usize;
    for item in &items.items[..end] {
        let piece = match item {
            ContentItem::String(value) => ContentPiece::String(value.to_string()),
            ContentItem::Image(image) => {
                let style::values::generics::image::GenericImage::Url(url) = image else {
                    continue;
                };
                let Some(url) = url.url() else {
                    continue;
                };
                if images >= MAX_CONTENT_IMAGES {
                    continue;
                }
                images += 1;
                ContentPiece::Image(url.as_str().to_string())
            }
            ContentItem::Counter(name, style) => ContentPiece::Counter {
                name: name.0.to_string(),
                style: style.clone(),
            },
            ContentItem::Counters(name, separator, style) => ContentPiece::Counters {
                name: name.0.to_string(),
                separator: separator.to_string(),
                style: style.clone(),
            },
            ContentItem::OpenQuote => ContentPiece::OpenQuote,
            ContentItem::CloseQuote => ContentPiece::CloseQuote,
            ContentItem::NoOpenQuote => ContentPiece::NoOpenQuote,
            ContentItem::NoCloseQuote => ContentPiece::NoCloseQuote,
            _ => continue,
        };
        pieces.push(piece);
    }
    pieces.into_boxed_slice()
}

fn will_change_fixed_cb(value: &WillChange) -> bool {
    value.bits.intersects(
        WillChangeBits::TRANSFORM
            | WillChangeBits::PERSPECTIVE
            | WillChangeBits::FIXPOS_CB_NON_SVG
            | WillChangeBits::CONTAIN,
    )
}

fn will_change_stacking(value: &WillChange) -> bool {
    will_change_fixed_cb(value)
        || value.bits.intersects(
            WillChangeBits::OPACITY
                | WillChangeBits::STACKING_CONTEXT_UNCONDITIONAL
                | WillChangeBits::BACKDROP_ROOT,
        )
}

fn origin_parts(lp: &LengthPercentage) -> (f32, f32) {
    match lp.unpack() {
        Unpacked::Length(length) => (length.px(), 0.0),
        Unpacked::Percentage(percentage) => (0.0, percentage.0),
        Unpacked::Calc(calc) => calc_parts(calc),
    }
}

fn conjugate_origin_px(matrix: [f32; 6], px: [f32; 2]) -> [f32; 6] {
    if px == [0.0, 0.0] {
        return matrix;
    }
    mul_matrix(
        [1.0, 0.0, 0.0, 1.0, px[0], px[1]],
        mul_matrix(matrix, [1.0, 0.0, 0.0, 1.0, -px[0], -px[1]]),
    )
}

fn mul_matrix(lhs: [f32; 6], rhs: [f32; 6]) -> [f32; 6] {
    let [a1, b1, c1, d1, e1, f1] = lhs;
    let [a2, b2, c2, d2, e2, f2] = rhs;
    [
        a1 * a2 + c1 * b2,
        b1 * a2 + d1 * b2,
        a1 * c2 + c1 * d2,
        b1 * c2 + d1 * d2,
        a1 * e2 + c1 * f2 + e1,
        b1 * e2 + d1 * f2 + f1,
    ]
}

fn transform_reference_size(
    width: LengthPctAuto,
    height: LengthPctAuto,
    padding: &[LengthPct; 4],
    border: &[f32; 4],
    sizing: BoxSizing,
) -> (Option<f32>, Option<f32>) {
    let px = |value: LengthPct| match value {
        LengthPct::Px(px) => Some(px),
        LengthPct::Calc { px, pct } if pct == 0.0 => Some(px),
        _ => None,
    };
    let definite = |value: LengthPctAuto| match value {
        LengthPctAuto::Px(px) => Some(px),
        LengthPctAuto::Calc { px, pct } if pct == 0.0 => Some(px),
        _ => None,
    };
    let (Some(width), Some(height)) = (definite(width), definite(height)) else {
        return (None, None);
    };
    if sizing == BoxSizing::BorderBox {
        return (Some(width), Some(height));
    }
    let (Some(pl), Some(pr)) = (px(padding[3]), px(padding[1])) else {
        return (None, None);
    };
    let (Some(pt), Some(pb)) = (px(padding[0]), px(padding[2])) else {
        return (None, None);
    };
    (
        Some(width + pl + pr + border[3] + border[1]),
        Some(height + pt + pb + border[0] + border[2]),
    )
}

pub(crate) type Mat4 = [f32; 16];
const IDENTITY4: Mat4 = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

pub(crate) fn mul_mat4(lhs: &Mat4, rhs: &Mat4) -> Mat4 {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0f32;
            for k in 0..4 {
                sum += lhs[k * 4 + row] * rhs[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

fn project_mat4(matrix: &Mat4) -> Option<[f32; 6]> {
    if matrix[3] != 0.0 || matrix[7] != 0.0 {
        return None;
    }
    let w = matrix[15];
    if !w.is_finite() || w == 0.0 {
        return None;
    }
    let inv = 1.0 / w;
    let affine = [
        matrix[0] * inv,
        matrix[1] * inv,
        matrix[4] * inv,
        matrix[5] * inv,
        matrix[12] * inv,
        matrix[13] * inv,
    ];
    affine
        .iter()
        .all(|value| value.is_finite())
        .then_some(affine)
}

pub(crate) fn translate_mat4(x: f32, y: f32, z: f32) -> Mat4 {
    [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, x, y, z, 1.0,
    ]
}

fn conjugate_mat4_origin(matrix: &Mat4, ox: f32, oy: f32) -> Mat4 {
    mul_mat4(
        &translate_mat4(ox, oy, 0.0),
        &mul_mat4(matrix, &translate_mat4(-ox, -oy, 0.0)),
    )
}

fn scale_mat4(x: f32, y: f32, z: f32) -> Mat4 {
    [
        x, 0.0, 0.0, 0.0, 0.0, y, 0.0, 0.0, 0.0, 0.0, z, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
}

fn rotation_mat4(x: f32, y: f32, z: f32, radians: f32) -> Mat4 {
    let length = (x * x + y * y + z * z).sqrt();
    if length == 0.0 || !length.is_finite() {
        return IDENTITY4;
    }
    let (x, y, z) = (x / length, y / length, z / length);
    let (sin, cos) = radians.sin_cos();
    let t = 1.0 - cos;
    [
        t * x * x + cos,
        t * x * y + sin * z,
        t * x * z - sin * y,
        0.0,
        t * x * y - sin * z,
        t * y * y + cos,
        t * y * z + sin * x,
        0.0,
        t * x * z + sin * y,
        t * y * z - sin * x,
        t * z * z + cos,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ]
}

fn resolve_lp(lp: &LengthPercentage, basis: Option<f32>) -> Option<f32> {
    match lp.unpack() {
        Unpacked::Length(length) => Some(length.px()),
        Unpacked::Percentage(percentage) => basis.map(|basis| percentage.0 * basis),
        Unpacked::Calc(calc) => match calc_length_pct(calc) {
            LengthPct::Px(px) => Some(px),
            LengthPct::Percent(pct) => basis.map(|basis| pct * basis),
            LengthPct::Calc { px, pct } if pct == 0.0 => Some(px),
            LengthPct::Calc { px, pct } => basis.map(|basis| px + pct * basis),
            LengthPct::MinConstPct { px, pct } => basis.map(|basis| px.min(pct * basis)),
            LengthPct::MaxConstPct { px, pct } => basis.map(|basis| px.max(pct * basis)),
            LengthPct::CalcExpr(index) => basis.map(|basis| resolve_calc_expr(index, basis)),
        },
    }
}

fn absolute_length(length: &Length) -> f32 {
    length.px()
}

fn transform_op(
    op: &TransformOperation,
    reference: (Option<f32>, Option<f32>),
) -> Option<(Mat4, bool)> {
    let (width, height) = reference;
    let matrix = match op {
        TransformOperation::Matrix(m) => [
            m.a, m.b, 0.0, 0.0, m.c, m.d, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, m.e, m.f, 0.0, 1.0,
        ],
        TransformOperation::Matrix3D(m) => [
            m.m11, m.m12, m.m13, m.m14, m.m21, m.m22, m.m23, m.m24, m.m31, m.m32, m.m33, m.m34,
            m.m41, m.m42, m.m43, m.m44,
        ],
        TransformOperation::Skew(ax, ay) => [
            1.0,
            ay.radians().tan(),
            0.0,
            0.0,
            ax.radians().tan(),
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ],
        TransformOperation::SkewX(ax) => [
            1.0,
            0.0,
            0.0,
            0.0,
            ax.radians().tan(),
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ],
        TransformOperation::SkewY(ay) => [
            1.0,
            ay.radians().tan(),
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ],
        TransformOperation::Translate(x, y) => {
            translate_mat4(resolve_lp(x, width)?, resolve_lp(y, height)?, 0.0)
        }
        TransformOperation::TranslateX(x) => translate_mat4(resolve_lp(x, width)?, 0.0, 0.0),
        TransformOperation::TranslateY(y) => translate_mat4(0.0, resolve_lp(y, height)?, 0.0),
        TransformOperation::TranslateZ(z) => translate_mat4(0.0, 0.0, absolute_length(z)),
        TransformOperation::Translate3D(x, y, z) => translate_mat4(
            resolve_lp(x, width)?,
            resolve_lp(y, height)?,
            absolute_length(z),
        ),
        TransformOperation::Scale(x, y) => scale_mat4(*x, *y, 1.0),
        TransformOperation::ScaleX(x) => scale_mat4(*x, 1.0, 1.0),
        TransformOperation::ScaleY(y) => scale_mat4(1.0, *y, 1.0),
        TransformOperation::ScaleZ(z) => scale_mat4(1.0, 1.0, *z),
        TransformOperation::Scale3D(x, y, z) => scale_mat4(*x, *y, *z),
        TransformOperation::Rotate(angle) => rotation_mat4(0.0, 0.0, 1.0, angle.radians()),
        TransformOperation::RotateZ(angle) => rotation_mat4(0.0, 0.0, 1.0, angle.radians()),
        TransformOperation::Rotate3D(x, y, z, angle) => rotation_mat4(*x, *y, *z, angle.radians()),
        TransformOperation::RotateX(angle) => rotation_mat4(1.0, 0.0, 0.0, angle.radians()),
        TransformOperation::RotateY(angle) => rotation_mat4(0.0, 1.0, 0.0, angle.radians()),
        TransformOperation::Perspective(p) => {
            let distance = p.infinity_or(absolute_length);
            if distance.is_finite() && distance > 0.0 {
                let mut matrix = IDENTITY4;
                matrix[11] = -1.0 / distance;
                matrix
            } else {
                IDENTITY4
            }
        }
        _ => return None,
    };
    Some((matrix, transform_op_is_3d(op)))
}

fn transform_op_is_3d(op: &TransformOperation) -> bool {
    matches!(
        op,
        TransformOperation::Matrix3D(_)
            | TransformOperation::TranslateZ(_)
            | TransformOperation::Translate3D(..)
            | TransformOperation::ScaleZ(_)
            | TransformOperation::Scale3D(..)
            | TransformOperation::Rotate3D(..)
            | TransformOperation::RotateX(_)
            | TransformOperation::RotateY(_)
            | TransformOperation::RotateZ(_)
            | TransformOperation::Perspective(_)
    )
}

fn translate_op(value: &Translate, reference: (Option<f32>, Option<f32>)) -> Option<(Mat4, bool)> {
    match value {
        Translate::None => Some((IDENTITY4, false)),
        Translate::Translate(x, y, z) => {
            let z = absolute_length(z);
            Some((
                translate_mat4(resolve_lp(x, reference.0)?, resolve_lp(y, reference.1)?, z),
                z != 0.0,
            ))
        }
    }
}

fn rotate_op(value: &Rotate) -> Option<(Mat4, bool)> {
    match value {
        Rotate::None => Some((IDENTITY4, false)),
        Rotate::Rotate(angle) => Some((rotation_mat4(0.0, 0.0, 1.0, angle.radians()), false)),
        Rotate::Rotate3D(x, y, z, angle) => {
            Some((rotation_mat4(*x, *y, *z, angle.radians()), true))
        }
    }
}

fn scale_op(value: &Scale) -> Option<(Mat4, bool)> {
    match value {
        Scale::None => Some((IDENTITY4, false)),
        Scale::Scale(x, y, z) => Some((scale_mat4(*x, *y, *z), *z != 1.0)),
    }
}

fn compose_transform_mat4(
    transform: &style::values::computed::Transform,
    translate: &Translate,
    rotate: &Rotate,
    scale: &Scale,
    reference: (Option<f32>, Option<f32>),
) -> Option<(Mat4, bool)> {
    let (mut matrix, mut is_3d) = translate_op(translate, reference)?;
    let (rotation, rotate_3d) = rotate_op(rotate)?;
    matrix = mul_mat4(&matrix, &rotation);
    is_3d |= rotate_3d;
    let (scale, scale_3d) = scale_op(scale)?;
    matrix = mul_mat4(&matrix, &scale);
    is_3d |= scale_3d;
    for op in transform.0.iter() {
        let (next, op_3d) = transform_op(op, reference)?;
        matrix = mul_mat4(&matrix, &next);
        is_3d |= op_3d;
    }
    Some((matrix, is_3d))
}

fn length_pct_nonzero(value: LengthPct) -> bool {
    match value {
        LengthPct::Px(px) => px != 0.0,
        LengthPct::Percent(pct) => pct != 0.0,
        LengthPct::Calc { px, pct } => px != 0.0 || pct != 0.0,
        LengthPct::MinConstPct { px, pct } | LengthPct::MaxConstPct { px, pct } => {
            px != 0.0 || pct != 0.0
        }
        LengthPct::CalcExpr(index) => {
            let (px, pct) = calc_expr_parts(index);
            px != 0.0 || pct != 0.0
        }
    }
}

fn margin_nonzero(value: LengthPctAuto) -> bool {
    match value {
        LengthPctAuto::Px(px) => px != 0.0,
        LengthPctAuto::Percent(pct) => pct != 0.0,
        LengthPctAuto::Calc { px, pct } => px != 0.0 || pct != 0.0,
        LengthPctAuto::CalcExpr(index) => {
            let (px, pct) = calc_expr_parts(index);
            px != 0.0 || pct != 0.0
        }
        _ => false,
    }
}

fn length_pct(lp: &LengthPercentage) -> LengthPct {
    match lp.unpack() {
        Unpacked::Length(length) => LengthPct::Px(layout_length(length.px())),
        Unpacked::Percentage(percentage) => LengthPct::Percent(percentage.0),
        Unpacked::Calc(calc) => match calc_length_pct(calc) {
            LengthPct::Calc { px, pct } if pct == 0.0 => LengthPct::Calc {
                px: layout_length(px),
                pct,
            },
            value => value,
        },
    }
}

struct InternedCalc {
    calc: CalcLengthPercentage,
    px: f32,
    pct: f32,
}

/// Entries live as long as the isolate, so scripts that keep producing new expressions hit this
/// bound and then get the linear approximation.
const MAX_INTERNED_CALCS: usize = 1024;

static INTERNED_CALCS: OnceLock<RwLock<Vec<InternedCalc>>> = OnceLock::new();

static INTERNED_CALC_SIZES: OnceLock<RwLock<Vec<CalcSizeData>>> = OnceLock::new();

fn intern_calc_size(data: CalcSizeData) -> Option<u32> {
    let table = INTERNED_CALC_SIZES.get_or_init(|| RwLock::new(Vec::new()));
    let mut entries = table
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(index) = entries.iter().position(|entry| *entry == data) {
        return u32::try_from(index).ok();
    }
    if entries.len() >= MAX_INTERNED_CALCS {
        return None;
    }
    entries.push(data);
    u32::try_from(entries.len() - 1).ok()
}

fn calc_size_data(index: u32) -> Option<CalcSizeData> {
    let table = INTERNED_CALC_SIZES.get()?;
    let entries = table
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    entries.get(index as usize).copied()
}

fn intern_calc(calc: &CalcLengthPercentage, px: f32, pct: f32) -> Option<u32> {
    let table = INTERNED_CALCS.get_or_init(|| RwLock::new(Vec::new()));
    let mut entries = table
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    intern_calc_in(&mut entries, calc, px, pct)
}

fn intern_calc_in(
    entries: &mut Vec<InternedCalc>,
    calc: &CalcLengthPercentage,
    px: f32,
    pct: f32,
) -> Option<u32> {
    if let Some(index) = entries.iter().position(|entry| entry.calc == *calc) {
        return Some(index as u32);
    }
    if entries.len() >= MAX_INTERNED_CALCS {
        return None;
    }
    entries.push(InternedCalc {
        calc: calc.clone(),
        px,
        pct,
    });
    Some((entries.len() - 1) as u32)
}

fn resolve_calc_expr(index: u32, basis: f32) -> f32 {
    let Some(table) = INTERNED_CALCS.get() else {
        return 0.0;
    };
    let entries = table
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    entries.get(index as usize).map_or(0.0, |entry| {
        clamp_used_length(entry.calc.resolve(Length::new(basis)).px())
    })
}

fn calc_expr_parts(index: u32) -> (f32, f32) {
    let Some(table) = INTERNED_CALCS.get() else {
        return (0.0, 0.0);
    };
    let entries = table
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    entries
        .get(index as usize)
        .map_or((0.0, 0.0), |entry| (entry.px, entry.pct))
}

fn calc_matches_line(sample: &impl Fn(f32) -> f32, px: f32, pct: f32, basis: f32) -> bool {
    let actual = sample(basis);
    let predicted = px + pct * basis;
    let tolerance = 1.0e-3 * actual.abs().max(predicted.abs()).max(1.0);
    (actual - predicted).abs() <= tolerance || (actual - predicted.max(0.0)).abs() <= tolerance
}

fn calc_fit_minmax(sample: &impl Fn(f32) -> f32) -> Option<(f32, f32, bool)> {
    let eps = 1.0e-3;
    let start = sample(0.0);
    let near = sample(eps);
    let a_pct = (near - start) / eps;
    let large = 1.0e6;
    let far = sample(large);
    let beyond = sample(large * 2.0);
    let b_pct = (beyond - far) / large;
    let b_px = far - b_pct * large;
    let (const_px, pct_px, pct) = if a_pct.abs() <= 1.0e-6 {
        (start, b_px, b_pct)
    } else if b_pct.abs() <= 1.0e-6 {
        (b_px, start, a_pct)
    } else {
        return None;
    };
    if pct_px.abs() > 1.0e-3 {
        return None;
    }
    Some((const_px, pct, a_pct > b_pct))
}

fn calc_fits_minmax(sample: &impl Fn(f32) -> f32, const_px: f32, pct: f32, min: bool) -> bool {
    [0.0, 0.5, 1.0, 10.0, 100.0, 1000.0, 1.0e6]
        .into_iter()
        .all(|basis| {
            let predicted = if min {
                const_px.min(pct * basis)
            } else {
                const_px.max(pct * basis)
            };
            let actual = sample(basis);
            let tolerance = 1.0e-3 * actual.abs().max(predicted.abs()).max(1.0);
            (actual - predicted).abs() <= tolerance
        })
}

#[cold]
fn calc_length_pct(calc: &CalcLengthPercentage) -> LengthPct {
    let sample = |basis: f32| calc.resolve(Length::new(basis)).px();
    if [0.0, 1.0, 100.0, 1000.0, 1.0e6]
        .into_iter()
        .any(|basis| !sample(basis).is_finite())
    {
        let (px, pct) = calc_parts(calc);
        return intern_calc(calc, px, pct).map_or(LengthPct::Calc { px, pct }, LengthPct::CalcExpr);
    }
    let (px, pct) = calc_parts(calc);
    if [0.0, 1.0, 100.0, 1000.0, 1.0e6]
        .into_iter()
        .all(|basis| calc_matches_line(&sample, px, pct, basis))
    {
        return LengthPct::Calc { px, pct };
    }
    if let Some((const_px, pct, min)) = calc_fit_minmax(&sample) {
        if calc_fits_minmax(&sample, const_px, pct, min) {
            return if min {
                LengthPct::MinConstPct { px: const_px, pct }
            } else {
                LengthPct::MaxConstPct { px: const_px, pct }
            };
        }
    }
    intern_calc(calc, px, pct).map_or(LengthPct::Calc { px, pct }, LengthPct::CalcExpr)
}

#[cold]
fn calc_parts(calc: &CalcLengthPercentage) -> (f32, f32) {
    let sample = |basis: f32| clamp_used_length(calc.resolve(Length::new(basis)).px());
    let start = sample(0.0);
    let unit = sample(1.0);
    if start != 0.0 && unit != 0.0 {
        let near = unit - start;
        // A large length hides digits of the percentage at 1px, but not at a wide basis. A sum
        // that must not be negative and gets smaller is a line only until it reaches zero.
        let mut basis = 4096.0;
        while basis > 1.0 && sample(basis) == 0.0 {
            basis *= 0.5;
        }
        let wide = (sample(basis) - start) / basis;
        let is_line = (wide - near).abs() <= 1.0e-5 * start.abs().max(1.0);
        return (start, if is_line { wide } else { near });
    }
    if start > 0.0 {
        let mut basis = 0.5;
        for _ in 0..32 {
            let value = sample(basis);
            if value > 0.0 {
                return (start, (value - start) / basis);
            }
            basis *= 0.5;
        }
    }
    const LARGE: f32 = 1.0e6;
    let first = sample(LARGE);
    let second = sample(LARGE * 2.0);
    let pct = (second - first) / LARGE;
    (first - pct * LARGE, pct)
}

map_fn!(plain_display_mode(display: StyloDisplay) -> DisplayMode; _ if display.is_list_item() && matches!(display.outside(), DisplayOutside::Inline) && matches!(display.inside(), DisplayInside::FlowRoot) => DisplayMode::InlineBlock, _ if display.is_list_item() => DisplayMode::ListItem, StyloDisplay::None => DisplayMode::None, StyloDisplay::Contents => DisplayMode::Contents, StyloDisplay::Block => DisplayMode::Block, StyloDisplay::Inline => DisplayMode::Inline, StyloDisplay::InlineBlock => DisplayMode::InlineBlock, StyloDisplay::Flex => DisplayMode::Flex, StyloDisplay::InlineFlex => DisplayMode::InlineFlex, StyloDisplay::Grid => DisplayMode::Grid, StyloDisplay::InlineGrid => DisplayMode::InlineGrid, StyloDisplay::Table => DisplayMode::Table, StyloDisplay::InlineTable => DisplayMode::InlineTable, StyloDisplay::TableRowGroup => DisplayMode::TableRowGroup, StyloDisplay::TableHeaderGroup => DisplayMode::TableHeaderGroup, StyloDisplay::TableFooterGroup => DisplayMode::TableFooterGroup, StyloDisplay::TableRow => DisplayMode::TableRow, StyloDisplay::TableCell => DisplayMode::TableCell, StyloDisplay::TableColumn => DisplayMode::TableColumn, StyloDisplay::TableColumnGroup => DisplayMode::TableColumnGroup, StyloDisplay::TableCaption => DisplayMode::TableCaption, StyloDisplay::FlowRoot => DisplayMode::FlowRoot, StyloDisplay::WebkitBox => DisplayMode::Flex, StyloDisplay::WebkitInlineBox => DisplayMode::InlineFlex, _ => display_fallback(display));

fn ruby_display(display: StyloDisplay) -> Option<DisplayMode> {
    if display == StyloDisplay::Ruby {
        Some(DisplayMode::Ruby)
    } else if display == StyloDisplay::RubyText {
        Some(DisplayMode::RubyText)
    } else if display.outside() == DisplayOutside::Block && display.inside() == DisplayInside::Ruby
    {
        Some(DisplayMode::BlockRuby)
    } else {
        None
    }
}

fn display_mode(display: StyloDisplay) -> DisplayMode {
    if let Some(mode) = ruby_display(display) {
        return mode;
    }
    if matches!(
        display,
        StyloDisplay::RubyBase | StyloDisplay::RubyBaseContainer | StyloDisplay::RubyTextContainer
    ) {
        return DisplayMode::Inline;
    }
    plain_display_mode(display)
}

#[cold]
fn display_fallback(display: StyloDisplay) -> DisplayMode {
    match display.outside() {
        DisplayOutside::None => DisplayMode::None,
        DisplayOutside::Inline => match display.inside() {
            DisplayInside::FlowRoot | DisplayInside::Math => DisplayMode::InlineBlock,
            DisplayInside::Flex => DisplayMode::InlineFlex,
            DisplayInside::Grid => DisplayMode::InlineGrid,
            DisplayInside::Table => DisplayMode::InlineTable,
            DisplayInside::WebkitBox => DisplayMode::InlineFlex,
            _ => DisplayMode::Inline,
        },
        _ => match display.inside() {
            DisplayInside::Contents => DisplayMode::Contents,
            DisplayInside::FlowRoot => DisplayMode::FlowRoot,
            DisplayInside::Flex => DisplayMode::Flex,
            DisplayInside::Grid => DisplayMode::Grid,
            DisplayInside::Table => DisplayMode::Table,
            DisplayInside::WebkitBox => DisplayMode::Flex,
            _ => DisplayMode::Block,
        },
    }
}

map_fn!(position_kind(value: PositionProperty) -> PositionKind; PositionProperty::Static => PositionKind::Static, PositionProperty::Relative => PositionKind::Relative, PositionProperty::Absolute => PositionKind::Absolute, PositionProperty::Fixed => PositionKind::Fixed, PositionProperty::Sticky => PositionKind::Sticky);
map_fn!(float_side(value: Float, ltr: bool) -> FloatSide; Float::None => FloatSide::None, Float::Left => FloatSide::Left, Float::Right => FloatSide::Right, Float::InlineStart if ltr => FloatSide::Left, Float::InlineStart => FloatSide::Right, Float::InlineEnd if ltr => FloatSide::Right, Float::InlineEnd => FloatSide::Left);
map_fn!(clear_side(value: Clear, ltr: bool) -> ClearSide; Clear::None => ClearSide::None, Clear::Left => ClearSide::Left, Clear::Right => ClearSide::Right, Clear::Both => ClearSide::Both, Clear::InlineStart if ltr => ClearSide::Left, Clear::InlineStart => ClearSide::Right, Clear::InlineEnd if ltr => ClearSide::Right, Clear::InlineEnd => ClearSide::Left);
map_fn!(box_sizing(value: StyloBoxSizing) -> BoxSizing; StyloBoxSizing::ContentBox => BoxSizing::ContentBox, StyloBoxSizing::BorderBox => BoxSizing::BorderBox);
map_fn!(writing_mode(value: WritingModeProperty) -> WritingMode; WritingModeProperty::HorizontalTb => WritingMode::HorizontalTb, WritingModeProperty::VerticalRl => WritingMode::VerticalRl, WritingModeProperty::VerticalLr => WritingMode::VerticalLr, WritingModeProperty::SidewaysRl => WritingMode::SidewaysRl, WritingModeProperty::SidewaysLr => WritingMode::SidewaysLr);
map_fn!(text_orientation(value: StyloTextOrientation) -> TextOrientation; StyloTextOrientation::Mixed => TextOrientation::Mixed, StyloTextOrientation::Upright => TextOrientation::Upright, StyloTextOrientation::Sideways => TextOrientation::Sideways);
map_fn!(direction(value: DirectionProperty) -> Direction; DirectionProperty::Ltr => Direction::Ltr, DirectionProperty::Rtl => Direction::Rtl);

fn calc_size_value(
    value: &style::values::generics::length::GenericCalcSize<
        style::values::computed::NonNegativeLengthPercentage,
    >,
) -> LengthPctAuto {
    use style::values::generics::length::GenericCalcSizeBasis as StyloCalcSizeBasis;
    let basis = match &value.basis {
        StyloCalcSizeBasis::Auto => CalcSizeBasis::Auto,
        StyloCalcSizeBasis::MinContent => CalcSizeBasis::MinContent,
        StyloCalcSizeBasis::MaxContent => CalcSizeBasis::MaxContent,
        StyloCalcSizeBasis::FitContent => CalcSizeBasis::FitContent,
        StyloCalcSizeBasis::Stretch => CalcSizeBasis::Stretch,
        StyloCalcSizeBasis::LengthPercentage(lp) => CalcSizeBasis::LengthPct(length_pct(&lp.0)),
    };
    let data = CalcSizeData {
        basis,
        size_coeff: value.sum.size_coeff,
        px: value.sum.px,
        pct: value.sum.pct,
    };
    // `calc-size(<keyword>, size)` is that keyword.
    if (data.size_coeff, data.px, data.pct) == (1.0, 0.0, 0.0) {
        let keyword = match basis {
            CalcSizeBasis::Auto => Some(LengthPctAuto::Auto),
            CalcSizeBasis::MinContent => Some(LengthPctAuto::MinContent),
            CalcSizeBasis::MaxContent => Some(LengthPctAuto::MaxContent),
            CalcSizeBasis::FitContent => Some(LengthPctAuto::FitContent),
            CalcSizeBasis::Stretch => Some(LengthPctAuto::Stretch),
            CalcSizeBasis::LengthPct(_) => None,
        };
        if let Some(keyword) = keyword {
            return keyword;
        }
    }
    intern_calc_size(data).map_or(LengthPctAuto::Auto, |index| LengthPctAuto::CalcSize {
        index,
    })
}

map_fn!(size_value(value: &Size) -> LengthPctAuto; Size::LengthPercentage(lp) => LengthPctAuto::from_lp(&lp.0), Size::Auto => LengthPctAuto::Auto, Size::Stretch | Size::WebkitFillAvailable => LengthPctAuto::Stretch, Size::MinContent => LengthPctAuto::MinContent, Size::MaxContent => LengthPctAuto::MaxContent, Size::FitContent => LengthPctAuto::FitContent, Size::CalcSizeFunction(f) => calc_size_value(f), Size::AnchorSizeFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Auto, size_value), Size::FitContentFunction(_) | Size::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);
map_fn!(max_size_value(value: &MaxSize) -> LengthPctAuto; MaxSize::LengthPercentage(lp) => LengthPctAuto::from_lp(&lp.0), MaxSize::MinContent => LengthPctAuto::MinContent, MaxSize::MaxContent => LengthPctAuto::MaxContent, MaxSize::FitContent => LengthPctAuto::FitContent, MaxSize::CalcSizeFunction(f) => calc_size_value(f), MaxSize::AnchorSizeFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Auto, max_size_value), MaxSize::None | MaxSize::FitContentFunction(_) | MaxSize::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto, MaxSize::Stretch | MaxSize::WebkitFillAvailable => LengthPctAuto::Stretch);
map_fn!(margin_value(value: &Margin) -> LengthPctAuto; Margin::LengthPercentage(lp) => LengthPctAuto::from_lp(lp), Margin::AnchorSizeFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Px(0.0), margin_value), Margin::Auto | Margin::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);
map_fn!(inset_value(value: &Inset) -> LengthPctAuto; Inset::LengthPercentage(lp) => LengthPctAuto::from_lp(lp), Inset::AnchorFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Auto, inset_value), Inset::AnchorSizeFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Auto, inset_value), Inset::Auto | Inset::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);

const MAX_ANCHOR_NAMES: usize = 64;

fn anchor_fn_name(value: &TreeScoped<DashedIdent>) -> Option<Atom> {
    (!value.value.0.is_empty()).then(|| value.value.0.clone())
}

fn anchor_side_value(side: &StyloAnchorSide) -> AnchorSide {
    match side {
        StyloAnchorSide::Percentage(p) => AnchorSide::Percent(p.0),
        StyloAnchorSide::Keyword(AnchorSideKeyword::Inside) => AnchorSide::Inside,
        StyloAnchorSide::Keyword(AnchorSideKeyword::Outside) => AnchorSide::Outside,
        StyloAnchorSide::Keyword(AnchorSideKeyword::Top) => AnchorSide::Top,
        StyloAnchorSide::Keyword(AnchorSideKeyword::Right) => AnchorSide::Right,
        StyloAnchorSide::Keyword(AnchorSideKeyword::Bottom) => AnchorSide::Bottom,
        StyloAnchorSide::Keyword(AnchorSideKeyword::Left) => AnchorSide::Left,
        StyloAnchorSide::Keyword(AnchorSideKeyword::Start) => AnchorSide::Start,
        StyloAnchorSide::Keyword(AnchorSideKeyword::End) => AnchorSide::End,
        StyloAnchorSide::Keyword(AnchorSideKeyword::SelfStart) => AnchorSide::SelfStart,
        StyloAnchorSide::Keyword(AnchorSideKeyword::SelfEnd) => AnchorSide::SelfEnd,
        StyloAnchorSide::Keyword(AnchorSideKeyword::Center) => AnchorSide::Center,
    }
}

fn anchor_side_tag(side: AnchorSide) -> u8 {
    match side {
        AnchorSide::Inside => 0,
        AnchorSide::Outside => 1,
        AnchorSide::Top => 2,
        AnchorSide::Right => 3,
        AnchorSide::Bottom => 4,
        AnchorSide::Left => 5,
        AnchorSide::Start => 6,
        AnchorSide::End => 7,
        AnchorSide::SelfStart => 8,
        AnchorSide::SelfEnd => 9,
        AnchorSide::Center => 10,
        AnchorSide::Percent(_) => 11,
    }
}

fn anchor_size_kind(size: AnchorSizeKeyword) -> AnchorSizeKind {
    match size {
        AnchorSizeKeyword::None => AnchorSizeKind::PropertyAxis,
        AnchorSizeKeyword::Width => AnchorSizeKind::Width,
        AnchorSizeKeyword::Height => AnchorSizeKind::Height,
        AnchorSizeKeyword::Block => AnchorSizeKind::Block,
        AnchorSizeKeyword::Inline => AnchorSizeKind::Inline,
        AnchorSizeKeyword::SelfBlock => AnchorSizeKind::SelfBlock,
        AnchorSizeKeyword::SelfInline => AnchorSizeKind::SelfInline,
    }
}

fn inset_anchor_fn(value: &Inset) -> Option<AnchorFn> {
    match value {
        Inset::AnchorFunction(f) => Some(AnchorFn {
            name: anchor_fn_name(&f.target_element),
            kind: AnchorFnKind::Side(anchor_side_value(&f.side)),
            fallback: f.fallback.as_ref().map(|fb| inset_value(fb)),
        }),
        Inset::AnchorSizeFunction(f) => Some(AnchorFn {
            name: anchor_fn_name(&f.target_element),
            kind: AnchorFnKind::Size(anchor_size_kind(f.size)),
            fallback: f.fallback.as_ref().map(|fb| inset_value(fb)),
        }),
        Inset::LengthPercentage(_) | Inset::Auto | Inset::AnchorContainingCalcFunction(_) => None,
    }
}

fn margin_anchor_fn(value: &Margin) -> Option<AnchorFn> {
    match value {
        Margin::AnchorSizeFunction(f) => Some(AnchorFn {
            name: anchor_fn_name(&f.target_element),
            kind: AnchorFnKind::Size(anchor_size_kind(f.size)),
            fallback: f.fallback.as_ref().map(|fb| margin_value(fb)),
        }),
        _ => None,
    }
}

fn size_anchor_fn(value: &Size) -> Option<AnchorFn> {
    match value {
        Size::AnchorSizeFunction(f) => Some(AnchorFn {
            name: anchor_fn_name(&f.target_element),
            kind: AnchorFnKind::Size(anchor_size_kind(f.size)),
            fallback: f.fallback.as_ref().map(|fb| size_value(fb)),
        }),
        _ => None,
    }
}

fn area_track(track: PositionAreaTrack) -> AreaTrack {
    match track {
        PositionAreaTrack::Start => AreaTrack::Start,
        PositionAreaTrack::SpanStart => AreaTrack::SpanStart,
        PositionAreaTrack::End => AreaTrack::End,
        PositionAreaTrack::SpanEnd => AreaTrack::SpanEnd,
        PositionAreaTrack::Center => AreaTrack::Center,
        PositionAreaTrack::SpanAll => AreaTrack::SpanAll,
    }
}

/// `position-area` as one track per physical axis, for a horizontal-tb containing block.
fn anchor_area(value: &StyloPositionArea) -> Option<AnchorArea> {
    if value.is_none() {
        return None;
    }
    let mut inline = AreaTrack::SpanAll;
    let mut block = AreaTrack::SpanAll;
    let mut inline_set = false;
    let mut block_set = false;
    let mut pending: Option<AreaTrack> = None;
    let paired = value.second.track().is_some();
    let both_axisless = paired && area_axisless(value.first) && area_axisless(value.second);
    for (index, keyword) in [value.first, value.second].into_iter().enumerate() {
        let Some(track) = keyword.track().map(area_track) else {
            continue;
        };
        if paired && !both_axisless && area_axisless(keyword) {
            // Beside a fixed axis, an axisless keyword takes the other axis.
            pending = Some(track);
            continue;
        }
        match keyword.axis() {
            PositionAreaAxis::None | PositionAreaAxis::Inferred => {
                // A lone axisless keyword spans both axes; in a pair the first is block.
                if !paired || index == 0 {
                    block = track;
                    block_set = true;
                }
                if !paired || index == 1 {
                    inline = track;
                    inline_set = true;
                }
            }
            PositionAreaAxis::Horizontal | PositionAreaAxis::X | PositionAreaAxis::Inline => {
                inline = track;
                inline_set = true;
            }
            PositionAreaAxis::Vertical | PositionAreaAxis::Y | PositionAreaAxis::Block => {
                block = track;
                block_set = true;
            }
        }
    }
    if let Some(track) = pending {
        if !inline_set {
            inline = track;
        } else if !block_set {
            block = track;
        }
    }
    Some(AnchorArea {
        inline_track: inline,
        block_track: block,
    })
}

/// Whether a `position-area` keyword names no axis of its own.
fn area_axisless(keyword: PositionAreaKeyword) -> bool {
    matches!(
        keyword.axis(),
        PositionAreaAxis::None | PositionAreaAxis::Inferred
    )
}

fn anchor_rare(
    cv: &ComputedValues,
    pos: &Position,
    align_self: AlignFlags,
    justify_self: AlignFlags,
) -> Option<Box<AnchorRare>> {
    let name = cv.get_anchor_name();
    let names: Box<[Atom]> = name
        .value
        .0
        .iter()
        .take(MAX_ANCHOR_NAMES)
        .map(|ident| ident.0.clone())
        .collect();
    let (scope, scope_all) = if cv.get_anchor_scope().is_none() {
        (Vec::<Atom>::new().into_boxed_slice(), false)
    } else {
        anchor_scope_names(cv)
    };
    let default_anchor = match &cv.get_position_anchor().value {
        PositionAnchorKeyword::Ident(ident) => Some(ident.0.clone()),
        PositionAnchorKeyword::Normal
        | PositionAnchorKeyword::None
        | PositionAnchorKeyword::Auto => None,
    };
    let margin = cv.get_margin();
    let anchor = AnchorRare {
        insets: [
            inset_anchor_fn(&pos.top),
            inset_anchor_fn(&pos.right),
            inset_anchor_fn(&pos.bottom),
            inset_anchor_fn(&pos.left),
        ],
        margins: [
            margin_anchor_fn(&margin.margin_top),
            margin_anchor_fn(&margin.margin_right),
            margin_anchor_fn(&margin.margin_bottom),
            margin_anchor_fn(&margin.margin_left),
        ],
        sizes: [size_anchor_fn(&pos.width), size_anchor_fn(&pos.height)],
        names,
        scope,
        scope_all,
        default_anchor,
        area: anchor_area(cv.get_position_area()),
        justify_anchor_center: justify_self.contains(AlignFlags::ANCHOR_CENTER),
        align_anchor_center: align_self.contains(AlignFlags::ANCHOR_CENTER),
    };
    let used = !anchor.names.is_empty()
        || anchor.scope_all
        || !anchor.scope.is_empty()
        || anchor.default_anchor.is_some()
        || anchor.area.is_some()
        || anchor.justify_anchor_center
        || anchor.align_anchor_center
        || anchor.insets.iter().any(Option::is_some)
        || anchor.margins.iter().any(Option::is_some)
        || anchor.sizes.iter().any(Option::is_some);
    used.then(|| Box::new(anchor))
}

fn anchor_scope_names(cv: &ComputedValues) -> (Box<[Atom]>, bool) {
    let mut text = String::new();
    if cv
        .computed_or_resolved_value(LonghandId::AnchorScope, None, &mut text)
        .is_err()
    {
        return (Box::new([]), false);
    }
    let mut names: Vec<Atom> = Vec::new();
    let mut scope_all = false;
    for part in split_css_list(&text) {
        let name = part.trim();
        if name.is_empty() || name == "none" {
            continue;
        }
        if name == "all" {
            scope_all = true;
        } else if names.len() < MAX_ANCHOR_NAMES {
            names.push(Atom::from(unescape_css_ident(name).as_str()));
        }
    }
    (names.into_boxed_slice(), scope_all)
}

fn split_css_list(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index] == b',' {
            parts.push(&value[start..index]);
            start = index + 1;
        }
        index += 1;
    }
    parts.push(&value[start..]);
    parts
}

fn unescape_css_ident(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(next) = chars.peek().copied() else {
            break;
        };
        if next.is_ascii_hexdigit() {
            let mut code = 0u32;
            let mut digits = 0;
            while digits < 6 {
                let Some(hex) = chars.peek().and_then(|c| c.to_digit(16)) else {
                    break;
                };
                code = code * 16 + hex;
                chars.next();
                digits += 1;
            }
            if chars.peek() == Some(&' ') {
                chars.next();
            }
            if let Some(decoded) = char::from_u32(code) {
                out.push(decoded);
            }
        } else {
            chars.next();
            out.push(next);
        }
    }
    out
}
fn aspect_ratio(value: AspectRatio) -> Option<f32> {
    match value.ratio {
        PreferredRatio::Ratio(ratio) if !ratio.is_degenerate() => Some(ratio.0 .0 / ratio.1 .0),
        _ => None,
    }
}

fn containment_applies_to_display(display: DisplayMode) -> bool {
    !matches!(
        display,
        DisplayMode::Inline
            | DisplayMode::Table
            | DisplayMode::InlineTable
            | DisplayMode::TableRowGroup
            | DisplayMode::TableHeaderGroup
            | DisplayMode::TableFooterGroup
            | DisplayMode::TableRow
            | DisplayMode::TableCell
            | DisplayMode::TableColumn
            | DisplayMode::TableColumnGroup
            | DisplayMode::TableCaption
    )
}

fn contain_intrinsic_length(value: &ContainIntrinsicSize) -> (Option<f32>, bool) {
    match value {
        ContainIntrinsicSize::Length(length) => (Some(layout_length(length.px())), false),
        ContainIntrinsicSize::AutoLength(length) => (Some(layout_length(length.px())), true),
        ContainIntrinsicSize::None => (None, false),
        ContainIntrinsicSize::AutoNone => (None, true),
    }
}
map_fn!(overflow_mode(value: StyloOverflow) -> OverflowMode; StyloOverflow::Visible => OverflowMode::Visible, StyloOverflow::Hidden => OverflowMode::Hidden, StyloOverflow::Clip => OverflowMode::Clip, StyloOverflow::Scroll => OverflowMode::Scroll, StyloOverflow::Auto => OverflowMode::Auto);
map_fn!(flex_direction(value: StyloFlexDirection) -> FlexDirection; StyloFlexDirection::Row => FlexDirection::Row, StyloFlexDirection::RowReverse => FlexDirection::RowReverse, StyloFlexDirection::Column => FlexDirection::Column, StyloFlexDirection::ColumnReverse => FlexDirection::ColumnReverse);
map_fn!(flex_basis(value: &FlexBasis) -> LengthPctAuto; FlexBasis::Content => LengthPctAuto::Auto, FlexBasis::Size(size) => size_value(size));
fn align_value(flags: AlignFlags) -> AlignValue {
    match flags.value() {
        AlignFlags::AUTO => AlignValue::Auto,
        AlignFlags::NORMAL => AlignValue::Normal,
        AlignFlags::STRETCH => AlignValue::Stretch,
        AlignFlags::START => AlignValue::Start,
        AlignFlags::END => AlignValue::End,
        AlignFlags::FLEX_START => AlignValue::FlexStart,
        AlignFlags::FLEX_END => AlignValue::FlexEnd,
        AlignFlags::SELF_START => AlignValue::SelfStart,
        AlignFlags::SELF_END => AlignValue::SelfEnd,
        AlignFlags::LEFT => AlignValue::Left,
        AlignFlags::RIGHT => AlignValue::Right,
        AlignFlags::CENTER | AlignFlags::ANCHOR_CENTER => AlignValue::Center,
        AlignFlags::BASELINE => AlignValue::Baseline,
        AlignFlags::LAST_BASELINE => AlignValue::LastBaseline,
        AlignFlags::SPACE_BETWEEN => AlignValue::SpaceBetween,
        AlignFlags::SPACE_AROUND => AlignValue::SpaceAround,
        AlignFlags::SPACE_EVENLY => AlignValue::SpaceEvenly,
        _ => AlignValue::Normal,
    }
}
map_fn!(gap_length(value: &NonNegativeLengthPercentageOrNormal) -> LengthPct; NonNegativeLengthPercentageOrNormal::Normal => LengthPct::Px(0.0), NonNegativeLengthPercentageOrNormal::LengthPercentage(lp) => length_pct(&lp.0));
map_fn!(grid_track_list(value: &GridTemplateComponent) -> GridTrackList; GridTemplateComponent::None => GridTrackList::Tracks(Vec::new()), GridTemplateComponent::Subgrid(_) => GridTrackList::Subgrid, GridTemplateComponent::TrackList(list) => flatten_track_list(list));
fn track_list(value: &GridTemplateComponent, subgrid_allowed: bool) -> GridTrackList {
    match grid_track_list(value) {
        GridTrackList::Subgrid if !subgrid_allowed => GridTrackList::Tracks(Vec::new()),
        other => other,
    }
}
map_fn!(table_layout(value: StyloTableLayout) -> TableLayoutMode; StyloTableLayout::Auto => TableLayoutMode::Auto, StyloTableLayout::Fixed => TableLayoutMode::Fixed);
map_fn!(border_collapse(value: StyloBorderCollapse) -> BorderCollapse; StyloBorderCollapse::Separate => BorderCollapse::Separate, StyloBorderCollapse::Collapse => BorderCollapse::Collapse);
map_fn!(caption_side(value: StyloCaptionSide) -> CaptionSide; StyloCaptionSide::Top => CaptionSide::Top, StyloCaptionSide::Bottom => CaptionSide::Bottom);
/// The font size after `font-size-adjust` scales it by the first available font's metric ratio.
fn adjusted_font_size(font: &style::properties::style_structs::Font, size: f32) -> f32 {
    use style::values::computed::font::FontSizeAdjust;
    use style::values::specified::font::QueryFontMetricsFlags;
    if size <= 0.0 {
        return size;
    }
    let (factor, flags) = match font.font_size_adjust {
        FontSizeAdjust::None => return size,
        FontSizeAdjust::ExHeight(value) => (value.0, QueryFontMetricsFlags::empty()),
        FontSizeAdjust::CapHeight(value) => (value.0, QueryFontMetricsFlags::empty()),
        FontSizeAdjust::ChWidth(value) => (value.0, QueryFontMetricsFlags::NEEDS_CH),
        FontSizeAdjust::IcWidth(value) | FontSizeAdjust::IcHeight(value) => {
            (value.0, QueryFontMetricsFlags::NEEDS_IC)
        }
    };
    let metrics = wave_dom::stylo_bridge::query_font_metrics(
        font,
        style::values::computed::CSSPixelLength::new(size),
        flags,
    );
    let ratio = metrics.and_then(|metrics| {
        let metric = match font.font_size_adjust {
            FontSizeAdjust::ExHeight(_) => metrics.x_height,
            FontSizeAdjust::CapHeight(_) => metrics.cap_height,
            FontSizeAdjust::ChWidth(_) => metrics.zero_advance_measure,
            FontSizeAdjust::IcWidth(_) | FontSizeAdjust::IcHeight(_) => metrics.ic_width,
            FontSizeAdjust::None => None,
        };
        metric
            .map(|value| value.px() / size)
            .or_else(|| match font.font_size_adjust {
                FontSizeAdjust::CapHeight(_) => Some(metrics.ascent.px() / size),
                _ => None,
            })
    });
    let fallback = match font.font_size_adjust {
        FontSizeAdjust::ChWidth(_) => 0.5,
        FontSizeAdjust::IcWidth(_) | FontSizeAdjust::IcHeight(_) => 1.0,
        FontSizeAdjust::ExHeight(_) | FontSizeAdjust::CapHeight(_) | FontSizeAdjust::None => 0.5,
    };
    let ratio = ratio.unwrap_or(fallback);
    if !(ratio > 0.0) || !factor.is_finite() {
        return size;
    }
    size * factor / ratio
}

/// The size text is shaped and painted at: whole hundredths of a pixel, rounded down. Lengths in
/// `em` and unitless line heights keep the computed size.
pub fn used_font_size(computed: f32) -> f32 {
    /// Keeps a size that is already a whole hundredth from rounding to the one below it.
    const SLACK: f32 = 1e-3;
    (computed * 100.0 + SLACK).floor() / 100.0
}

map_fn!(line_height(value: LineHeight, font_size: f32) -> Option<f32>; LineHeight::Normal => None, LineHeight::Number(number) => Some(layout_length((font_size * 64.0).round() / 64.0 * number.0)), LineHeight::Length(length) => Some((length.px() * 64.0).round() / 64.0));
map_fn!(text_align(value: StyloTextAlign) -> TextAlign; StyloTextAlign::Start => TextAlign::Start, StyloTextAlign::End => TextAlign::End, StyloTextAlign::Left | StyloTextAlign::MozLeft => TextAlign::Left, StyloTextAlign::Right | StyloTextAlign::MozRight => TextAlign::Right, StyloTextAlign::Center | StyloTextAlign::MozCenter => TextAlign::Center, StyloTextAlign::Justify => TextAlign::Justify);
map_fn!(text_wrap_style(value: StyloTextWrapStyle) -> TextWrapStyle; StyloTextWrapStyle::Balance => TextWrapStyle::Balance, StyloTextWrapStyle::Pretty => TextWrapStyle::Pretty, _ => TextWrapStyle::Auto);
map_fn!(word_break(value: StyloWordBreak) -> WordBreak; StyloWordBreak::BreakAll => WordBreak::BreakAll, StyloWordBreak::KeepAll => WordBreak::KeepAll, _ => WordBreak::Normal);
map_fn!(overflow_wrap(value: StyloOverflowWrap) -> OverflowWrap; StyloOverflowWrap::Normal => OverflowWrap::Normal, StyloOverflowWrap::BreakWord => OverflowWrap::BreakWord, StyloOverflowWrap::Anywhere => OverflowWrap::Anywhere);
map_fn!(line_break(value: StyloLineBreak) -> LineBreakStrictnessMode; StyloLineBreak::Auto => LineBreakStrictnessMode::Auto, StyloLineBreak::Loose => LineBreakStrictnessMode::Loose, StyloLineBreak::Normal => LineBreakStrictnessMode::Normal, StyloLineBreak::Strict => LineBreakStrictnessMode::Strict, StyloLineBreak::Anywhere => LineBreakStrictnessMode::Anywhere);
map_fn!(break_between(value: BreakBetween) -> BreakValue; BreakBetween::Auto => BreakValue::Auto, BreakBetween::Avoid | BreakBetween::AvoidPage | BreakBetween::AvoidColumn | BreakBetween::AvoidRegion => BreakValue::Avoid, BreakBetween::Page => BreakValue::Page, BreakBetween::Column => BreakValue::Column, BreakBetween::Always | BreakBetween::Left | BreakBetween::Right | BreakBetween::Recto | BreakBetween::Verso | BreakBetween::Region => BreakValue::Always);
map_fn!(break_within(value: BreakWithin) -> BreakValue; BreakWithin::Auto => BreakValue::Auto, BreakWithin::Avoid | BreakWithin::AvoidPage | BreakWithin::AvoidColumn | BreakWithin::AvoidRegion => BreakValue::Avoid);

map_fn!(border_width(width: &BorderSideWidth, style: BorderStyle) -> f32; _ if style.none_or_hidden() => 0.0, _ => width.0.to_f32_px());
map_fn!(flex_wrap(value: StyloFlexWrap) -> FlexWrap; _ if value.contains(StyloFlexWrap::WRAP_REVERSE) => FlexWrap::WrapReverse, _ if value.contains(StyloFlexWrap::WRAP) => FlexWrap::Wrap, _ => FlexWrap::NoWrap);

#[cold]
fn flatten_track_list(list: &StyloTrackList) -> GridTrackList {
    let mut before = Vec::new();
    let mut auto: Option<(bool, Vec<TrackSize>, Vec<TrackSize>)> = None;
    for value in list.values.iter() {
        if expanded_track_count(&before, &auto) >= MAX_EXPANDED_TRACKS {
            break;
        }
        match value {
            TrackListValue::TrackSize(size) => push_track(&mut before, &mut auto, track_size(size)),
            TrackListValue::TrackRepeat(repeat) => match repeat.count {
                RepeatCount::Number(count) => {
                    expand_repeat_count(&repeat.track_sizes, count, &mut before, &mut auto);
                }
                RepeatCount::AutoFill | RepeatCount::AutoFit => {
                    let fit = matches!(repeat.count, RepeatCount::AutoFit);
                    expand_auto_repeat(&repeat.track_sizes, fit, &before, &mut auto);
                }
            },
        }
        if expanded_track_count(&before, &auto) >= MAX_EXPANDED_TRACKS {
            break;
        }
    }
    if let Some((auto_fit, repeated, after)) = auto {
        return GridTrackList::AutoRepeat {
            auto_fit,
            before,
            repeated,
            after,
        };
    }
    GridTrackList::Tracks(before)
}

fn expanded_track_count(
    before: &[TrackSize],
    auto: &Option<(bool, Vec<TrackSize>, Vec<TrackSize>)>,
) -> usize {
    before.len() + auto.as_ref().map_or(0, |a| a.1.len() + a.2.len())
}

fn expand_repeat_count(
    track_sizes: &[StyloTrackSize<LengthPercentage>],
    count: i32,
    before: &mut Vec<TrackSize>,
    auto: &mut Option<(bool, Vec<TrackSize>, Vec<TrackSize>)>,
) {
    let count = count.clamp(0, MAX_REPEAT_TRACKS as i32) as usize;
    'outer: for _ in 0..count {
        for size in track_sizes {
            if expanded_track_count(before, auto) >= MAX_EXPANDED_TRACKS {
                break 'outer;
            }
            push_track(before, auto, track_size(size));
        }
    }
}

fn expand_auto_repeat(
    track_sizes: &[StyloTrackSize<LengthPercentage>],
    fit: bool,
    before: &[TrackSize],
    auto: &mut Option<(bool, Vec<TrackSize>, Vec<TrackSize>)>,
) {
    if auto.is_none() {
        let repeated = track_sizes
            .iter()
            .take(MAX_EXPANDED_TRACKS)
            .map(track_size)
            .collect();
        *auto = Some((fit, repeated, Vec::new()));
        return;
    }
    let Some((_, _, after)) = auto.as_mut() else {
        return;
    };
    for size in track_sizes {
        if before.len() + after.len() >= MAX_EXPANDED_TRACKS {
            break;
        }
        after.push(track_size(size));
    }
}

fn push_track(
    before: &mut Vec<TrackSize>,
    auto: &mut Option<(bool, Vec<TrackSize>, Vec<TrackSize>)>,
    track: TrackSize,
) {
    if let Some((_, _, after)) = auto.as_mut() {
        after.push(track);
    } else {
        before.push(track);
    }
}

fn implicit_tracks(value: &ImplicitGridTracks) -> Vec<TrackSize> {
    value.0.iter().map(track_size).collect()
}

fn merge_names(dst: &mut Vec<String>, src: &OwnedSlice<CustomIdent>) {
    for ident in src.iter() {
        dst.push(ident.0.to_string());
    }
}

fn names_to_strings(names: &OwnedSlice<CustomIdent>) -> Vec<String> {
    names.iter().map(|ident| ident.0.to_string()).collect()
}

#[cold]
fn merge_first(target: &mut Vec<Vec<String>>, first: Option<&OwnedSlice<CustomIdent>>) {
    if let (Some(first), Some(last)) = (first, target.last_mut()) {
        merge_names(last, first);
    }
}

fn append_repeat_names(
    target: &mut Vec<Vec<String>>,
    names: &OwnedSlice<OwnedSlice<CustomIdent>>,
    count: usize,
    rlen: usize,
) {
    for _ in 0..count {
        merge_first(target, names.iter().next());
        for j in 0..rlen {
            let boundary = names
                .iter()
                .nth(j + 1)
                .map(names_to_strings)
                .unwrap_or_default();
            target.push(boundary);
        }
    }
}

#[cold]
fn append_name_groups(
    target: &mut Vec<Vec<String>>,
    groups: &OwnedSlice<OwnedSlice<CustomIdent>>,
    count: usize,
) {
    'outer: for _ in 0..count {
        for names in groups.iter() {
            if target.len() >= MAX_EXPANDED_TRACKS {
                break 'outer;
            }
            target.push(names_to_strings(names));
        }
    }
}

#[cold]
fn flatten_subgrid_line_names(
    list: &style::values::generics::grid::LineNameList<style::values::computed::Integer>,
) -> GridLineNameList {
    use style::values::generics::grid::LineNameListValue;
    let mut out = GridLineNameList {
        subgrid: true,
        ..GridLineNameList::default()
    };
    let mut after = Vec::new();
    let mut after_mode = false;
    for value in list.line_names.iter() {
        match value {
            LineNameListValue::LineNames(names) => {
                let group = names_to_strings(names);
                if after_mode {
                    after.push(group);
                } else {
                    out.before.push(group);
                }
            }
            LineNameListValue::Repeat(repeat) => match repeat.count {
                RepeatCount::Number(count) => {
                    let count = count.clamp(0, MAX_REPEAT_TRACKS as i32) as usize;
                    let target = if after_mode {
                        &mut after
                    } else {
                        &mut out.before
                    };
                    append_name_groups(target, &repeat.line_names, count);
                }
                RepeatCount::AutoFill | RepeatCount::AutoFit => {
                    if !out.auto_repeat {
                        out.auto_repeat = true;
                        out.repeated = repeat.line_names.iter().map(names_to_strings).collect();
                        after_mode = true;
                    } else {
                        append_name_groups(&mut after, &repeat.line_names, 1);
                    }
                }
            },
        }
    }
    if after_mode {
        out.after = after;
    }
    out
}

#[cold]
fn flatten_line_names(list: &StyloTrackList) -> GridLineNameList {
    let mut out = GridLineNameList::default();
    let mut current = vec![Vec::new()];
    let mut after = vec![Vec::new()];
    let mut after_mode = false;
    for (index, value) in list.values.iter().enumerate() {
        if let Some(names) = list.line_names.iter().nth(index) {
            let target = if after_mode { &mut after } else { &mut current };
            if let Some(last) = target.last_mut() {
                merge_names(last, names);
            }
        }
        match value {
            TrackListValue::TrackSize(_) => {
                let target = if after_mode { &mut after } else { &mut current };
                target.push(Vec::new());
            }
            TrackListValue::TrackRepeat(repeat) => {
                let rlen = repeat.track_sizes.len();
                let count = match repeat.count {
                    RepeatCount::Number(count) => {
                        Some(count.clamp(0, MAX_REPEAT_TRACKS as i32) as usize)
                    }
                    RepeatCount::AutoFill | RepeatCount::AutoFit => None,
                };
                let is_fit = matches!(repeat.count, RepeatCount::AutoFit);
                if let Some(count) = count {
                    let target = if after_mode { &mut after } else { &mut current };
                    append_repeat_names(target, &repeat.line_names, count, rlen);
                } else if !out.auto_repeat {
                    out.auto_repeat = true;
                    out.auto_fit = is_fit;
                    out.before = std::mem::take(&mut current);
                    out.repeated = (0..=rlen)
                        .map(|j| {
                            repeat
                                .line_names
                                .iter()
                                .nth(j)
                                .map(names_to_strings)
                                .unwrap_or_default()
                        })
                        .collect();
                    after_mode = true;
                    after = vec![Vec::new()];
                } else {
                    append_repeat_names(&mut after, &repeat.line_names, 1, rlen);
                }
            }
        }
    }
    if let Some(names) = list.line_names.iter().nth(list.values.len()) {
        let target = if after_mode { &mut after } else { &mut current };
        if let Some(last) = target.last_mut() {
            merge_names(last, names);
        }
    }
    if after_mode {
        out.after = after;
    } else {
        out.before = current;
    }
    out
}

fn line_names_present(list: &GridLineNameList) -> bool {
    let present = |groups: &[Vec<String>]| groups.iter().any(|group| !group.is_empty());
    present(&list.before) || present(&list.repeated) || present(&list.after)
}

fn named_line(value: &StyloGridLine) -> Option<NamedGridLine> {
    let name = value.ident.0.to_string();
    if name.is_empty() {
        return None;
    }
    Some(NamedGridLine {
        name,
        line_num: value.line_num.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        is_span: value.is_span,
    })
}

#[cold]
fn build_grid_rare(
    columns: &GridTemplateComponent,
    rows: &GridTemplateComponent,
    areas: &GridTemplateAreas,
    auto_columns: Vec<TrackSize>,
    auto_rows: Vec<TrackSize>,
    col_start: &StyloGridLine,
    col_end: &StyloGridLine,
    row_start: &StyloGridLine,
    row_end: &StyloGridLine,
) -> Option<Box<GridRareStyle>> {
    let col_names = match columns {
        GridTemplateComponent::TrackList(list) => flatten_line_names(list),
        GridTemplateComponent::Subgrid(list) => flatten_subgrid_line_names(list),
        _ => GridLineNameList::default(),
    };
    let row_names = match rows {
        GridTemplateComponent::TrackList(list) => flatten_line_names(list),
        GridTemplateComponent::Subgrid(list) => flatten_subgrid_line_names(list),
        _ => GridLineNameList::default(),
    };
    let area_list = match areas {
        GridTemplateAreas::Areas(arc) => arc
            .0
            .areas
            .iter()
            .map(|area| GridArea {
                name: area.name.to_string(),
                col_start: area.columns.start,
                col_end: area.columns.end,
                row_start: area.rows.start,
                row_end: area.rows.end,
            })
            .collect(),
        _ => Vec::new(),
    };
    let area_extent = match areas {
        GridTemplateAreas::Areas(arc) => (
            u16::try_from(arc.0.width).unwrap_or(u16::MAX),
            u16::try_from(arc.0.strings.len()).unwrap_or(u16::MAX),
        ),
        _ => (0, 0),
    };
    let c_start = named_line(col_start);
    let c_end = named_line(col_end);
    let r_start = named_line(row_start);
    let r_end = named_line(row_end);
    let multi_auto = auto_columns.len() > 1 || auto_rows.len() > 1;
    let has_names = line_names_present(&col_names) || line_names_present(&row_names);
    let has_named = c_start.is_some() || c_end.is_some() || r_start.is_some() || r_end.is_some();
    if !has_names && area_extent == (0, 0) && !multi_auto && !has_named {
        return None;
    }
    Some(Box::new(GridRareStyle {
        col_names,
        row_names,
        areas: area_list,
        area_extent,
        auto_columns: if auto_columns.len() > 1 {
            auto_columns
        } else {
            Vec::new()
        },
        auto_rows: if auto_rows.len() > 1 {
            auto_rows
        } else {
            Vec::new()
        },
        col_start: c_start,
        col_end: c_end,
        row_start: r_start,
        row_end: r_end,
    }))
}

#[cold]
fn track_size(value: &StyloTrackSize<LengthPercentage>) -> TrackSize {
    match value {
        StyloTrackSize::Breadth(breadth) => track_breadth(breadth),
        StyloTrackSize::Minmax(min, max) => {
            TrackSize::MinMax(Box::new(track_breadth(min)), Box::new(track_breadth(max)))
        }
        StyloTrackSize::FitContent(limit) => match limit {
            TrackBreadth::Breadth(lp) => TrackSize::FitContent(length_pct(lp)),
            _ => TrackSize::Auto,
        },
    }
}

#[cold]
fn track_breadth(value: &TrackBreadth<LengthPercentage>) -> TrackSize {
    match value {
        TrackBreadth::Breadth(lp) => match length_pct(lp) {
            LengthPct::Px(px) => TrackSize::Px(px),
            LengthPct::Percent(pct) => TrackSize::Percent(pct),
            LengthPct::Calc { px, pct } => TrackSize::Calc { px, pct },
            math => TrackSize::Math(math),
        },
        TrackBreadth::Flex(flex) => TrackSize::Fr(flex.0),
        TrackBreadth::Auto => TrackSize::Auto,
        TrackBreadth::MinContent => TrackSize::MinContent,
        TrackBreadth::MaxContent => TrackSize::MaxContent,
    }
}

map_fn!(grid_line(value: &StyloGridLine) -> GridLine; _ if value.is_auto() => GridLine::Auto, _ if value.is_span => GridLine::Span(value.line_num.clamp(0, u16::MAX as i32) as u16), _ if value.line_num != 0 => GridLine::Line(value.line_num.clamp(i16::MIN as i32, i16::MAX as i32) as i16), _ => GridLine::Auto);

fn text_box_value(trim: TextBoxTrim, edge: TextBoxEdge) -> TextBox {
    let (over, under) = match edge {
        TextBoxEdge::Auto => (OverEdge::Text, UnderEdge::Text),
        TextBoxEdge::TextEdge(TextEdge { over, under }) => (over_edge(over), under_edge(under)),
    };
    TextBox::new(
        trim.contains(TextBoxTrim::TRIM_START),
        trim.contains(TextBoxTrim::TRIM_END),
        over,
        under,
    )
}

fn over_edge(value: TextEdgeKeyword) -> OverEdge {
    match value {
        TextEdgeKeyword::Cap => OverEdge::Cap,
        TextEdgeKeyword::Ex => OverEdge::Ex,
        _ => OverEdge::Text,
    }
}

fn under_edge(value: TextEdgeKeyword) -> UnderEdge {
    match value {
        TextEdgeKeyword::Alphabetic => UnderEdge::Alphabetic,
        _ => UnderEdge::Text,
    }
}

fn text_align_last(value: TextAlignLast) -> Option<TextAlign> {
    match value {
        TextAlignLast::Start => Some(TextAlign::Start),
        TextAlignLast::End => Some(TextAlign::End),
        TextAlignLast::Left => Some(TextAlign::Left),
        TextAlignLast::Right => Some(TextAlign::Right),
        TextAlignLast::Center => Some(TextAlign::Center),
        TextAlignLast::Justify => Some(TextAlign::Justify),
        TextAlignLast::Auto | TextAlignLast::MatchParent => None,
    }
}

/// How the text of an element treats its white space. This is all that maps between the text of a
/// node and its runs, and far cheaper to read than a whole `BoxStyle`.
pub(crate) fn text_white_space(cv: &ComputedValues) -> WhiteSpaceMode {
    let text = cv.get_inherited_text();
    white_space_mode(text.white_space_collapse, text.text_wrap_mode)
}

fn white_space_mode(collapse: WhiteSpaceCollapse, wrap: TextWrapMode) -> WhiteSpaceMode {
    match (collapse, wrap) {
        (WhiteSpaceCollapse::Collapse, TextWrapMode::Wrap) => WhiteSpaceMode::Normal,
        (WhiteSpaceCollapse::Collapse, TextWrapMode::Nowrap) => WhiteSpaceMode::Nowrap,
        (WhiteSpaceCollapse::Preserve, TextWrapMode::Wrap) => WhiteSpaceMode::PreWrap,
        (WhiteSpaceCollapse::Preserve, TextWrapMode::Nowrap) => WhiteSpaceMode::Pre,
        (WhiteSpaceCollapse::PreserveBreaks, TextWrapMode::Wrap) => WhiteSpaceMode::PreLine,
        (WhiteSpaceCollapse::PreserveBreaks, TextWrapMode::Nowrap) => WhiteSpaceMode::Pre,
        (WhiteSpaceCollapse::BreakSpaces, _) => WhiteSpaceMode::BreakSpaces,
        (WhiteSpaceCollapse::PreserveSpaces, TextWrapMode::Wrap) => WhiteSpaceMode::PreWrap,
        (WhiteSpaceCollapse::PreserveSpaces, TextWrapMode::Nowrap) => WhiteSpaceMode::Pre,
    }
}

map_fn!(line_clamp(value: &LineClamp) -> Option<NonZeroU32>; _ => value.max_lines.lines_value().and_then(|lines| NonZeroU32::new(lines.0.max(1) as u32)));

#[cfg(test)]
mod tests {
    use super::*;
    use wave_dom::element::NamespaceId;
    use wave_dom::Document;
    use markup5ever::LocalName;
    use style::properties::ComputedValues;

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-3,
            "expected {expected}, got {actual}"
        );
    }

    fn calc_of(value: LengthPctAuto) -> (f32, f32) {
        match value {
            LengthPctAuto::Calc { px, pct } => (px, pct),
            other => panic!("unexpected calc value {other:?}"),
        }
    }

    fn style_for(declarations: &str) -> BoxStyle {
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let attr = LocalName::from("style");
        doc.set_attr(div, attr, NamespaceId::None, None, declarations);
        doc.append_child(doc.root(), div);
        doc.resolve_styles();
        let computed = doc.computed_style(div).expect("computed style");
        extract_box_style(&computed)
    }

    #[test]
    fn length_pct_and_auto_resolution() {
        assert_close(LengthPct::Px(12.5).resolve(200.0), 12.5);
        assert_close(LengthPct::Percent(0.25).resolve(200.0), 50.0);
        let calc = LengthPct::Calc { px: 10.0, pct: 0.5 };
        assert_close(calc.resolve(200.0), 110.0);
        assert_close(calc.resolve_or_zero(Some(200.0)), 110.0);
        assert_close(calc.resolve_or_zero(None), 0.0);
        assert_close(LengthPct::Px(7.0).resolve_or_zero(None), 7.0);
        assert_eq!(LengthPctAuto::Auto.resolve(Some(100.0)), None);
        assert_eq!(LengthPctAuto::MinContent.resolve(Some(100.0)), None);
        assert_eq!(LengthPctAuto::Px(14.0).resolve(None), Some(14.0));
        assert_eq!(
            LengthPctAuto::Percent(0.5).resolve(Some(200.0)),
            Some(100.0)
        );
        assert_eq!(LengthPctAuto::Percent(0.5).resolve(None), None);
        assert_eq!(
            LengthPctAuto::Calc { px: 5.0, pct: 0.25 }.resolve(Some(80.0)),
            Some(25.0)
        );
        assert!(LengthPctAuto::Auto.is_auto());
        assert!(!LengthPctAuto::Px(0.0).is_auto());
        assert!(!LengthPctAuto::MinContent.is_auto());
    }

    #[test]
    fn extracts_initial_stylo_values() {
        let initial = ComputedValues::initial_values_with_font_override(
            style::properties::style_structs::Font::initial_values(),
        );
        assert_eq!(extract_box_style(&initial), BoxStyle::default());
    }

    #[test]
    fn extracts_parsed_css_properties() {
        let style = style_for(
            "display: flex; position: sticky; top: 10px; right: 5%; left: calc(2px + 10%); \
             float: left; clear: both; box-sizing: border-box; direction: rtl; \
             width: calc(50% - 10px); height: 40px; aspect-ratio: 16 / 9; \
             margin: 1px auto 3px 4px; padding: 1px 2px 3px 4px; border: 5px solid; \
             border-left: 7px none; overflow-x: hidden; overflow-y: auto; z-index: 7; \
             opacity: 0.5; transform: translateX(4px); backdrop-filter: blur(2px); order: 3; \
             flex-direction: column-reverse; flex-wrap: wrap; flex-grow: 2; flex-shrink: 0.5; \
             flex-basis: 30%; align-items: center; align-self: flex-end; \
             align-content: space-between; justify-content: space-around; justify-items: end; \
             justify-self: stretch; row-gap: 6px; column-gap: 8%; \
             grid-template-columns: 100px 1fr minmax(10px, 2fr); grid-auto-flow: column dense; \
             grid-column: 2 / span 3; grid-row: -1 / 4; table-layout: fixed; \
             border-collapse: collapse; border-spacing: 2px 4px; caption-side: bottom; \
             font-size: 20px; line-height: 1.5; text-align: right; white-space: pre-wrap; \
             text-indent: 1.5em; tab-size: 4; letter-spacing: 2px; word-spacing: 3px; \
             break-before: page; break-after: avoid; break-inside: avoid;",
        );
        assert_eq!(
            (style.display, style.position),
            (DisplayMode::Flex, PositionKind::Sticky)
        );
        assert_eq!(style.direction, Direction::Rtl);
        assert_eq!(style.float, FloatSide::Left);
        assert_eq!(style.clear, ClearSide::Both);
        assert_eq!(style.padding, [1.0, 2.0, 3.0, 4.0].map(LengthPct::Px));
        assert_eq!(style.border, [5.0, 5.0, 5.0, 0.0]);
        assert_eq!(style.inset[0], LengthPctAuto::Px(10.0));
        let (wpx, wpct) = calc_of(style.width);
        let (lpx, lpct) = calc_of(style.inset[3]);
        assert!((wpx + 10.0).abs() < 1e-3 && (wpct - 0.5).abs() < 1e-3);
        assert!((lpx - 2.0).abs() < 1e-3 && (lpct - 0.1).abs() < 1e-3);
        assert_close(style.aspect_ratio.unwrap_or(0.0), 16.0 / 9.0);
        assert_eq!((style.z_index, style.order), (Some(7), 3));
        assert!(style.has_transform() && style.has_backdrop_filter());
        assert_eq!(style.transform(), Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0]));
        assert_eq!(
            (style.flex_direction, style.flex_wrap),
            (FlexDirection::ColumnReverse, FlexWrap::Wrap)
        );
        assert_close(style.flex_grow, 2.0);
        assert_eq!(style.flex_basis, LengthPctAuto::Percent(0.3));
        assert_eq!(style.align_items, AlignValue::Center);
        assert_eq!(style.align_self, AlignValue::FlexEnd);
        assert_eq!(style.align_content, AlignValue::SpaceBetween);
        assert_eq!(style.justify_content, AlignValue::SpaceAround);
        assert_eq!(style.justify_items, AlignValue::End);
        assert_eq!(style.justify_self, AlignValue::Stretch);
        assert_eq!(
            style.grid_template_columns,
            GridTrackList::Tracks(vec![
                TrackSize::Px(100.0),
                TrackSize::Fr(1.0),
                TrackSize::MinMax(Box::new(TrackSize::Px(10.0)), Box::new(TrackSize::Fr(2.0))),
            ])
        );
        assert!(style.grid_auto_flow_column && style.grid_auto_flow_dense);
        assert_eq!(style.grid_column, (GridLine::Line(2), GridLine::Span(3)));
        assert_eq!(style.grid_row, (GridLine::Line(-1), GridLine::Line(4)));
        assert_eq!(style.table_layout, TableLayoutMode::Fixed);
        assert_eq!(style.border_collapse, BorderCollapse::Collapse);
        assert_close(style.font_size, 20.0);
        assert_eq!(style.line_height, Some(30.0));
        assert_eq!(style.text_align, TextAlign::Right);
        assert_eq!(style.white_space, WhiteSpaceMode::PreWrap);
        assert_close(style.tab_size, 4.0);
        assert_eq!(style.break_before, BreakValue::Page);
        assert!(!style.aspect_ratio_auto());
    }

    #[test]
    fn extracts_aspect_ratio_auto_keyword() {
        let auto = style_for("aspect-ratio: auto 16 / 9");
        assert_close(auto.aspect_ratio.unwrap_or(0.0), 16.0 / 9.0);
        assert!(auto.aspect_ratio_auto());
        let explicit = style_for("aspect-ratio: 16 / 9");
        assert_close(explicit.aspect_ratio.unwrap_or(0.0), 16.0 / 9.0);
        assert!(!explicit.aspect_ratio_auto());
        let bare_auto = style_for("aspect-ratio: auto");
        assert_eq!(bare_auto.aspect_ratio, None);
        assert!(!bare_auto.aspect_ratio_auto());
    }

    #[test]
    fn extracts_new_typography_and_visibility_properties() {
        let style = style_for(
            "font-family: \"Custom\", monospace; font-weight: 700; font-style: italic; \
             font-stretch: 75%; font-kerning: none; font-variant-ligatures: none; \
             vertical-align: middle; word-break: break-all; overflow-wrap: anywhere; \
             line-break: strict; visibility: hidden; pointer-events: none; \
             list-style-type: circle; list-style-position: inside;",
        );
        assert_eq!(
            &*style.font_families,
            &[
                FontFamilyEntry::Named(Arc::from("Custom")),
                FontFamilyEntry::Generic(GenericFamily::Monospace),
            ]
        );
        assert_eq!(style.generic_family, GenericFamily::Monospace);
        assert_close(style.font_weight, 700.0);
        assert_eq!(style.font_style, FontStyle::Italic);
        assert_close(style.font_stretch, 75.0);
        assert!(!style.font_kerning);
        assert!(!style.font_ligatures);
        assert_eq!(style.vertical_align, VerticalAlign::Middle);
        assert_eq!(style.word_break, WordBreak::BreakAll);
        assert_eq!(style.overflow_wrap, OverflowWrap::Anywhere);
        assert_eq!(style.line_break, LineBreakStrictnessMode::Strict);
        assert!(style.visibility_hidden);
        assert!(style.pointer_events_none);
        assert_eq!(style.list_style_type, ListStyleType::Circle);
        assert!(style.list_style_inside);
        assert_eq!(
            style_for("vertical-align: super;").vertical_align,
            VerticalAlign::Super
        );
        assert_eq!(
            style_for("vertical-align: sub;").vertical_align,
            VerticalAlign::Sub
        );
        assert_eq!(
            style_for("vertical-align: 5px;").vertical_align,
            VerticalAlign::Length(5.0)
        );
    }

    #[test]
    fn extracts_stacking_context_and_cb_triggers() {
        let style = style_for(
            "filter: blur(1px); isolation: isolate; mix-blend-mode: multiply; \
             clip-path: inset(0); \
             perspective: 10px; will-change: transform; \
             transform-origin: 25% 75%; content: \"hi\";",
        );
        assert!(style.has_filter());
        assert!(style.has_isolation());
        assert!(style.has_mix_blend_mode());
        assert!(style.has_clip_path());
        assert!(style.has_perspective());
        assert!(style.has_will_change_cb());
        assert!(style.is_abs_cb() && style.is_fixed_cb());
        assert_eq!(style.transform_origin_pct(), [0.25, 0.75]);
        assert_eq!(style.content_text(), Some("hi"));
    }

    #[test]
    fn font_family_order_preserves_generic_before_named() {
        let style = style_for("font-family: monospace, Arial, sans-serif;");
        assert_eq!(
            &*style.font_families,
            &[
                FontFamilyEntry::Generic(GenericFamily::Monospace),
                FontFamilyEntry::Named(Arc::from("Arial")),
                FontFamilyEntry::Generic(GenericFamily::SansSerif),
            ]
        );
        assert_eq!(style.generic_family, GenericFamily::Monospace);
    }

    #[test]
    fn contain_paint_sets_clip_and_containing_block_flags() {
        let paint = style_for("display: block; contain: paint;");
        assert!(paint.clips_paint_contain());
        assert!(paint.has_contain_cb());
        let strict = style_for("display: block; contain: strict;");
        assert!(strict.clips_paint_contain());
        assert!(strict.has_contain_cb());
        let content = style_for("display: block; contain: content;");
        assert!(content.clips_paint_contain());
        assert!(content.has_contain_cb());
        let layout = style_for("display: block; contain: layout;");
        assert!(!layout.clips_paint_contain());
        assert!(layout.has_contain_cb());
        let will_change = style_for("will-change: contain;");
        assert!(will_change.has_contain_cb());
        assert!(!will_change.clips_paint_contain());
    }

    #[test]
    fn will_change_opacity_is_stacking_but_not_fixed_cb() {
        let opacity = style_for("will-change: opacity;");
        assert!(opacity.has_will_change_stacking());
        assert!(!opacity.has_will_change_fixed_cb());
        assert!(!opacity.is_fixed_cb());
        assert!(opacity.creates_stacking_context(false));
        let transform = style_for("will-change: transform;");
        assert!(transform.has_will_change_stacking());
        assert!(transform.has_will_change_fixed_cb());
        assert!(transform.is_fixed_cb());
    }

    #[test]
    fn three_part_clamp_resolves_every_segment() {
        let style = style_for("width: clamp(20px, 10% + 5px, 80px);");
        assert!(style.width.has_percentage());
        for (basis, expected) in [(100.0, 20.0), (400.0, 45.0), (2000.0, 80.0)] {
            assert_close(
                style.width.resolve(Some(basis)).expect("definite"),
                expected,
            );
        }
        assert_eq!(style.width.resolve(None), None);
    }

    #[test]
    fn calc_interning_reuses_equal_expressions_and_stops_at_the_bound() {
        let calc_for = |px: usize| {
            let mut doc = Document::new();
            let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
            let css = format!("margin-left: clamp({px}px, 10% + 5px, 9999px)");
            let attr = LocalName::from("style");
            doc.set_attr(div, attr, NamespaceId::None, None, &css);
            doc.append_child(doc.root(), div);
            doc.resolve_styles();
            let computed = doc.computed_style(div).expect("computed style");
            match &computed.get_margin().margin_left {
                Margin::LengthPercentage(lp) => match lp.unpack() {
                    Unpacked::Calc(calc) => calc.clone(),
                    _ => panic!("expected a calc"),
                },
                _ => panic!("expected a length-percentage"),
            }
        };
        let mut entries = Vec::new();
        for px in 0..MAX_INTERNED_CALCS {
            let index = intern_calc_in(&mut entries, &calc_for(px + 10), 0.0, 0.0);
            assert_eq!(index, Some(px as u32));
        }
        assert_eq!(
            intern_calc_in(&mut entries, &calc_for(10), 0.0, 0.0),
            Some(0)
        );
        assert_eq!(intern_calc_in(&mut entries, &calc_for(5), 0.0, 0.0), None);
        assert_eq!(entries.len(), MAX_INTERNED_CALCS);
    }

    #[test]
    fn pixel_transform_origin_moves_the_fixed_point() {
        let matrix = style_for("transform: scale(2); transform-origin: 10px 20px;")
            .transform()
            .expect("matrix");
        assert_eq!(matrix, [2.0, 0.0, 0.0, 2.0, -10.0, -20.0]);
        let mixed = style_for("transform: scale(2); transform-origin: calc(50% + 10px) 0;");
        assert_eq!(mixed.transform_origin_pct(), [0.5, 0.0]);
        assert_close(mixed.transform().expect("matrix")[4], -10.0);
    }

    #[test]
    fn grid_track_calc_keeps_both_parts() {
        let style = style_for("grid-template-columns: calc(10px + 25%);");
        assert_eq!(
            style.grid_template_columns,
            GridTrackList::Tracks(vec![TrackSize::Calc {
                px: 10.0,
                pct: 0.25
            }])
        );
    }

    #[test]
    fn content_pieces_extract_counters_and_strings() {
        let style = style_for("content: \"a\" counter(item, upper-roman) \"b\";");
        assert_eq!(
            style.content_pieces(),
            &[
                ContentPiece::String("a".to_string()),
                ContentPiece::Counter {
                    name: "item".to_string(),
                    style: CounterStyle::Name(CustomIdent(Atom::from("upper-roman"))),
                },
                ContentPiece::String("b".to_string()),
            ]
        );
    }

    #[test]
    fn extracts_column_height_and_wrap() {
        let style = style_for("column-height: 45px; column-wrap: wrap;");
        assert_eq!(style.column_height(), Some(45.0));
        assert_eq!(style.column_wrap(), ColumnWrap::Wrap);

        let invalid = style_for("column-height: -1px;");
        assert_eq!(invalid.column_height(), None);

        let defaults = style_for("");
        assert_eq!(defaults.column_height(), None);
        assert_eq!(defaults.column_wrap(), ColumnWrap::Auto);
    }

    #[test]
    fn box_style_rare_fields_clone_share_arc() {
        let style = style_for("transform: translateX(2px); content: \"x\";");
        let cloned = style.clone();
        assert!(Arc::ptr_eq(
            style.rare.as_ref().expect("rare"),
            cloned.rare.as_ref().expect("rare")
        ));
        assert!(
            std::mem::size_of::<BoxStyle>() <= 672,
            "BoxStyle size {}",
            std::mem::size_of::<BoxStyle>()
        );
    }

    #[test]
    fn extracts_auto_repeat_grid_tracks() {
        let style = style_for("grid-template-columns: 20px repeat(auto-fill, 30px 40px) 50px;");
        assert_eq!(
            style.grid_template_columns,
            GridTrackList::AutoRepeat {
                auto_fit: false,
                before: vec![TrackSize::Px(20.0)],
                repeated: vec![TrackSize::Px(30.0), TrackSize::Px(40.0)],
                after: vec![TrackSize::Px(50.0)],
            }
        );
        let fit = style_for("grid-template-columns: repeat(auto-fit, 10px);");
        assert!(matches!(
            fit.grid_template_columns,
            GridTrackList::AutoRepeat { auto_fit: true, .. }
        ));
    }

    #[test]
    fn safe_and_unsafe_align_keywords_keep_their_value() {
        let style = style_for(
            "align-items: safe center; justify-content: unsafe center; \
             align-self: safe flex-end;",
        );
        assert_eq!(style.align_items, AlignValue::Center);
        assert_eq!(style.justify_content, AlignValue::Center);
        assert_eq!(style.align_self, AlignValue::FlexEnd);
    }

    #[test]
    fn box_alignment_keywords_keep_distinct_variants() {
        let style = style_for(
            "align-self: self-end; justify-self: left; align-content: last baseline; \
             justify-content: flex-start;",
        );
        assert_eq!(style.align_self, AlignValue::SelfEnd);
        assert_eq!(style.justify_self, AlignValue::Left);
        assert_eq!(style.align_content, AlignValue::LastBaseline);
        assert_eq!(style.justify_content, AlignValue::FlexStart);
        assert_eq!(std::mem::size_of::<AlignValue>(), 1);
    }

    #[test]
    fn extracts_anchor_functions_and_names() {
        let style = style_for(
            "position: absolute; anchor-name: --a, --b; anchor-scope: --a; \
             position-anchor: --a; position-area: bottom right; \
             justify-self: anchor-center; left: anchor(--a right, 12px); \
             top: anchor(--b 25%); width: anchor-size(--a width); \
             margin-left: anchor-size(--a height, 7px);",
        );
        let anchor = style.anchor_rare().expect("anchor style");
        assert_eq!(
            anchor
                .names
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>(),
            ["--a", "--b"]
        );
        assert_eq!(
            anchor
                .scope
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>(),
            ["--a"]
        );
        assert_eq!(anchor.default_anchor.as_deref(), Some("--a"));
        assert_eq!(
            anchor.area,
            Some(AnchorArea {
                inline_track: AreaTrack::End,
                block_track: AreaTrack::End,
            })
        );
        assert!(anchor.justify_anchor_center && !anchor.align_anchor_center);
        let left = anchor.insets[3].as_ref().expect("left anchor()");
        assert_eq!(left.name.as_deref(), Some("--a"));
        assert_eq!(left.kind, AnchorFnKind::Side(AnchorSide::Right));
        assert_eq!(left.fallback, Some(LengthPctAuto::Px(12.0)));
        let top = anchor.insets[0].as_ref().expect("top anchor()");
        assert_eq!(top.kind, AnchorFnKind::Side(AnchorSide::Percent(0.25)));
        assert_eq!(top.fallback, None);
        let width = anchor.sizes[0].as_ref().expect("width anchor-size()");
        assert_eq!(width.kind, AnchorFnKind::Size(AnchorSizeKind::Width));
        let margin = anchor.margins[3].as_ref().expect("margin anchor-size()");
        assert_eq!(margin.kind, AnchorFnKind::Size(AnchorSizeKind::Height));
        assert_eq!(margin.fallback, Some(LengthPctAuto::Px(7.0)));
        // A box with no anchor property allocates nothing.
        assert!(style_for("position: absolute; left: 10px")
            .anchor_rare()
            .is_none());
    }

    #[test]
    fn z_index_only_creates_stacking_context_when_applicable() {
        let static_z = style_for("z-index: 5;");
        assert!(!static_z.creates_stacking_context(false));
        assert!(static_z.creates_stacking_context(true));
        let positioned_z = style_for("position: relative; z-index: 5;");
        assert!(positioned_z.creates_stacking_context(false));
        let sticky = style_for("position: sticky;");
        assert!(sticky.creates_stacking_context(false));
    }

    #[test]
    fn inherited_for_anonymous_resets_non_inherited_properties() {
        let parent = style_for(
            "width: 100px; height: 50px; margin: 10px; padding: 5px; border: 2px solid; \
             opacity: 0.5; z-index: 3; position: relative; display: block; \
             font-size: 21px; line-height: 1.5; font-weight: 700; \
             text-align: center; visibility: hidden; pointer-events: none;",
        );
        let anonymous = BoxStyle::inherited_for_anonymous(&parent, DisplayMode::Block);
        assert_eq!(anonymous.display, DisplayMode::Block);
        assert_eq!(anonymous.width, LengthPctAuto::Auto);
        assert_eq!(anonymous.height, LengthPctAuto::Auto);
        assert_eq!(anonymous.margin, [LengthPctAuto::Px(0.0); 4]);
        assert_eq!(anonymous.padding, [LengthPct::Px(0.0); 4]);
        assert_eq!(anonymous.border, [0.0; 4]);
        assert_eq!(anonymous.opacity, 1.0);
        assert_eq!(anonymous.z_index, None);
        assert_eq!(anonymous.position, PositionKind::Static);
        assert!(!anonymous.has_inline_edges());
        assert_close(anonymous.font_size, 21.0);
        assert_eq!(anonymous.line_height, Some(31.5));
        assert_close(anonymous.font_weight, 700.0);
        assert_eq!(anonymous.text_align, TextAlign::Center);
        assert!(anonymous.visibility_hidden);
        assert!(anonymous.pointer_events_none);
    }
}
