// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Simple style enums and small value types.
use super::length::LengthPct;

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
    pub(crate) fn new(hanging: bool, each_line: bool) -> Self {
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
    /// A `min()`, `max()` or `clamp()` that needs the line height.
    Math(LengthPct),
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

pub(crate) fn containment_applies_to_display(display: DisplayMode) -> bool {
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
