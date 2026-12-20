// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Concrete CSS layout style extraction from Stylo computed values.

use wave_text::bidi_segment::WhiteSpaceMode;
use style::properties::ComputedValues;
use style::values::computed::length::NonNegativeLengthPercentageOrNormal;
use style::values::computed::length_percentage::Unpacked;
use style::values::computed::table::CaptionSide as StyloCaptionSide;
use style::values::computed::{
    AspectRatio, BorderCollapse as StyloBorderCollapse, BorderSideWidth, BorderStyle,
    BoxSizing as StyloBoxSizing, BreakBetween, BreakWithin, Clear, DirectionProperty,
    Display as StyloDisplay, FlexBasis, FlexDirection as StyloFlexDirection,
    FlexWrap as StyloFlexWrap, Float, GridAutoFlow, GridLine as StyloGridLine,
    GridTemplateComponent, ImplicitGridTracks, Inset, Length, LengthPercentage, LineClamp,
    LineHeight, Margin, MaxSize, NonNegativeLengthOrNumber, Overflow as StyloOverflow,
    PositionProperty, Rotate, Scale, Size, TableLayout as StyloTableLayout,
    TextAlign as StyloTextAlign, TextWrapMode, TrackList as StyloTrackList, Translate,
    WhiteSpaceCollapse, WritingModeProperty, ZIndex,
};
use style::values::generics::grid::{
    RepeatCount, TrackBreadth, TrackListValue, TrackSize as StyloTrackSize,
};
use style::values::generics::position::PreferredRatio;
use style::values::specified::align::AlignFlags;
use style::values::specified::box_::{DisplayInside, DisplayOutside};

use crate::geometry::{Direction, WritingMode};

const MAX_REPEAT_TRACKS: usize = 10_000;

macro_rules! simple_enums {
    ($( $(#[$meta:meta])* $name:ident default $default:ident { $($variant:ident),* $(,)? } );* $(;)?) => {
        $(
            $(#[$meta])*
            #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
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
    #[doc = "Outer and inner display mode."] DisplayMode default Inline { None, Contents, Block, Inline, InlineBlock, Flex, InlineFlex, Grid, InlineGrid, Table, InlineTable, TableRowGroup, TableHeaderGroup, TableFooterGroup, TableRow, TableCell, TableColumn, TableColumnGroup, TableCaption, ListItem, FlowRoot };
    #[doc = "CSS `position` value."] PositionKind default Static { Static, Relative, Absolute, Fixed, Sticky };
    #[doc = "Physical float side."] FloatSide default None { None, Left, Right };
    #[doc = "Physical clear side."] ClearSide default None { None, Left, Right, Both };
    #[doc = "Box sizing mode."] BoxSizing default ContentBox { ContentBox, BorderBox };
    #[doc = "Overflow behavior on one axis."] OverflowMode default Visible { Visible, Hidden, Clip, Scroll, Auto };
    #[doc = "CSS `text-align` keyword."] TextAlign default Start { Start, End, Left, Right, Center, Justify };
    #[doc = "Box alignment keyword."] AlignValue default Normal { Auto, Normal, Stretch, Start, End, Center, Baseline, SpaceBetween, SpaceAround, SpaceEvenly };
    #[doc = "Flex main axis direction."] FlexDirection default Row { Row, RowReverse, Column, ColumnReverse };
    #[doc = "Flex line wrapping mode."] FlexWrap default NoWrap { NoWrap, Wrap, WrapReverse };
    #[doc = "Table layout algorithm."] TableLayoutMode default Auto { Auto, Fixed };
    #[doc = "Border collapse model."] BorderCollapse default Separate { Separate, Collapse };
    #[doc = "Table caption side."] CaptionSide default Top { Top, Bottom };
    #[doc = "Fragmentation break behavior."] BreakValue default Auto { Auto, Avoid, Always, Page };
}

/// Length or percentage resolved against an optional percentage basis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LengthPct {
    Px(f32),
    Percent(f32),
    Calc { px: f32, pct: f32 },
}

impl Default for LengthPct {
    fn default() -> Self {
        Self::Px(0.0)
    }
}

impl LengthPct {
    /// Resolve against a percentage basis in pixels.
    pub fn resolve(self, basis: f32) -> f32 {
        match self {
            Self::Px(px) => px,
            Self::Percent(pct) => basis * pct,
            Self::Calc { px, pct } => px + basis * pct,
        }
    }

    /// Resolve against an optional basis, treating percentages as zero when absent.
    pub fn resolve_or_zero(self, basis: Option<f32>) -> f32 {
        match self {
            Self::Px(px) => px,
            Self::Percent(pct) => basis.map_or(0.0, |value| value * pct),
            Self::Calc { px, pct } => basis.map_or(0.0, |value| px + value * pct),
        }
    }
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
    MinContent,
    MaxContent,
    FitContent,
}

impl LengthPctAuto {
    /// Resolve against an optional percentage basis; auto and keywords yield `None`.
    pub fn resolve(self, basis: Option<f32>) -> Option<f32> {
        match self {
            Self::Auto | Self::MinContent | Self::MaxContent | Self::FitContent => None,
            Self::Px(px) => Some(px),
            Self::Percent(pct) => basis.map(|value| value * pct),
            Self::Calc { px, pct } => basis.map(|value| px + value * pct),
        }
    }

    /// Whether this value is the CSS `auto` keyword.
    pub fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }

    fn from_lp(lp: &LengthPercentage) -> Self {
        match length_pct(lp) {
            LengthPct::Px(px) => Self::Px(px),
            LengthPct::Percent(pct) => Self::Percent(pct),
            LengthPct::Calc { px, pct } => Self::Calc { px, pct },
        }
    }
}

/// Grid track sizing function.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TrackSize {
    Px(f32),
    Percent(f32),
    Fr(f32),
    #[default]
    Auto,
    MinContent,
    MaxContent,
    MinMax(Box<TrackSize>, Box<TrackSize>),
    FitContent(LengthPct),
}

/// Grid line placement.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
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
    Subgrid,
}

impl Default for GridTrackList {
    fn default() -> Self {
        Self::Tracks(Vec::new())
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
    pub has_inline_edges: bool,
    pub has_transform: bool,
    pub has_backdrop_filter: bool,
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
    pub text_align: TextAlign,
    pub white_space: WhiteSpaceMode,
    pub text_indent: LengthPct,
    pub tab_size: f32,
    pub tab_size_is_length: bool,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub line_clamp: Option<u32>,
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
            has_inline_edges: false,
            has_transform: false,
            has_backdrop_filter: false,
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
            text_align: TextAlign::Start,
            white_space: WhiteSpaceMode::Normal,
            text_indent: LengthPct::Px(0.0),
            tab_size: 8.0,
            tab_size_is_length: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            line_clamp: None,
            break_before: BreakValue::Auto,
            break_after: BreakValue::Auto,
            break_inside: BreakValue::Auto,
        }
    }
}

/// Extract concrete layout style values from a Stylo computed style.
pub fn extract_box_style(cv: &ComputedValues) -> BoxStyle {
    let box_style = cv.get_box();
    let pos = cv.get_position();
    let margin = cv.get_margin();
    let padding = cv.get_padding();
    let border = cv.get_border();
    let effects = cv.get_effects();
    let font = cv.get_font();
    let text = cv.get_inherited_text();
    let inherited_box = cv.get_inherited_box();
    let inherited_table = cv.get_inherited_table();

    let font_size = font.font_size.used_size.0.px();
    let direction = direction(*inherited_box.get_direction());
    let ltr = direction == Direction::Ltr;
    let z_index = match *cv.get_z_index() {
        ZIndex::Integer(value) => Some(value),
        ZIndex::Auto => None,
    };
    let (tab_size, tab_size_is_length) = match text.tab_size {
        NonNegativeLengthOrNumber::Number(number) => (number.0, false),
        NonNegativeLengthOrNumber::Length(length) => (length.px(), true),
    };
    let clamp = box_style.slow_clone_line_clamp();
    let has_transform = !box_style.transform.0.is_empty()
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

    BoxStyle {
        display: display_mode(box_style.display),
        position: position_kind(box_style.position),
        float: float_side(box_style.float, ltr),
        clear: clear_side(box_style.clear, ltr),
        box_sizing: box_sizing(*cv.get_box_sizing()),
        writing_mode: writing_mode(*inherited_box.get_writing_mode()),
        direction,
        width: size_value(&pos.width),
        height: size_value(&pos.height),
        min_width: size_value(&pos.min_width),
        min_height: size_value(&pos.min_height),
        max_width: max_size_value(&pos.max_width),
        max_height: max_size_value(&pos.max_height),
        aspect_ratio: aspect_ratio(pos.aspect_ratio),
        margin: margin_values,
        padding: padding_values,
        border: border_values,
        inset: [
            inset_value(&pos.top),
            inset_value(&pos.right),
            inset_value(&pos.bottom),
            inset_value(&pos.left),
        ],
        overflow_x: overflow_mode(*cv.get_overflow_x()),
        overflow_y: overflow_mode(*cv.get_overflow_y()),
        z_index,
        opacity: effects.opacity,
        has_inline_edges,
        has_transform,
        has_backdrop_filter: !effects.backdrop_filter.0.is_empty(),
        order: *cv.get_order(),
        flex_direction: flex_direction(pos.flex_direction),
        flex_wrap: flex_wrap(pos.flex_wrap),
        flex_grow: pos.flex_grow.0,
        flex_shrink: pos.flex_shrink.0,
        flex_basis: flex_basis(&pos.flex_basis),
        align_items: align_value(pos.align_items.0),
        align_self: align_value(pos.align_self.0),
        align_content: align_value(pos.align_content.primary()),
        justify_content: align_value(pos.justify_content.primary()),
        justify_items: align_value((pos.justify_items.computed.0).0),
        justify_self: align_value(pos.justify_self.0),
        row_gap: gap_length(&pos.row_gap),
        column_gap: gap_length(&pos.column_gap),
        grid_template_columns: grid_track_list(&pos.grid_template_columns),
        grid_template_rows: grid_track_list(&pos.grid_template_rows),
        grid_auto_columns: first_implicit_track(&pos.grid_auto_columns),
        grid_auto_rows: first_implicit_track(&pos.grid_auto_rows),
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
            inherited_table.border_spacing.0.width.px(),
            inherited_table.border_spacing.0.height.px(),
        ),
        caption_side: caption_side(inherited_table.caption_side),
        font_size,
        line_height: line_height(font.line_height, font_size),
        text_align: text_align(*cv.get_text_align()),
        white_space: white_space_mode(text.white_space_collapse, text.text_wrap_mode),
        text_indent: length_pct(&text.text_indent.length),
        tab_size,
        tab_size_is_length,
        letter_spacing: text.letter_spacing.0.resolve(Length::new(font_size)).px(),
        word_spacing: text.word_spacing.resolve(Length::new(font_size)).px(),
        line_clamp: line_clamp(&clamp),
        break_before: break_between(box_style.break_before),
        break_after: break_between(box_style.break_after),
        break_inside: break_within(box_style.break_inside),
    }
}

fn length_pct_nonzero(value: LengthPct) -> bool {
    match value {
        LengthPct::Px(px) => px != 0.0,
        LengthPct::Percent(pct) => pct != 0.0,
        LengthPct::Calc { px, pct } => px != 0.0 || pct != 0.0,
    }
}

fn margin_nonzero(value: LengthPctAuto) -> bool {
    match value {
        LengthPctAuto::Px(px) => px != 0.0,
        LengthPctAuto::Percent(pct) => pct != 0.0,
        LengthPctAuto::Calc { px, pct } => px != 0.0 || pct != 0.0,
        _ => false,
    }
}

fn length_pct(lp: &LengthPercentage) -> LengthPct {
    match lp.unpack() {
        Unpacked::Length(length) => LengthPct::Px(length.px()),
        Unpacked::Percentage(percentage) => LengthPct::Percent(percentage.0),
        Unpacked::Calc(calc) => {
            let (px, pct) = calc_parts(calc);
            LengthPct::Calc { px, pct }
        }
    }
}

#[cold]
fn calc_parts(
    calc: &style::values::computed::length_percentage::CalcLengthPercentage,
) -> (f32, f32) {
    let sample = |basis: f32| calc.resolve(Length::new(basis)).px();
    let start = sample(0.0);
    let unit = sample(1.0);
    if start != 0.0 && unit != 0.0 {
        return (start, unit - start);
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

map_fn!(display_mode(display: StyloDisplay) -> DisplayMode; _ if display.is_list_item() => DisplayMode::ListItem, StyloDisplay::None => DisplayMode::None, StyloDisplay::Contents => DisplayMode::Contents, StyloDisplay::Block => DisplayMode::Block, StyloDisplay::Inline => DisplayMode::Inline, StyloDisplay::InlineBlock => DisplayMode::InlineBlock, StyloDisplay::Flex => DisplayMode::Flex, StyloDisplay::InlineFlex => DisplayMode::InlineFlex, StyloDisplay::Grid => DisplayMode::Grid, StyloDisplay::InlineGrid => DisplayMode::InlineGrid, StyloDisplay::Table => DisplayMode::Table, StyloDisplay::InlineTable => DisplayMode::InlineTable, StyloDisplay::TableRowGroup => DisplayMode::TableRowGroup, StyloDisplay::TableHeaderGroup => DisplayMode::TableHeaderGroup, StyloDisplay::TableFooterGroup => DisplayMode::TableFooterGroup, StyloDisplay::TableRow => DisplayMode::TableRow, StyloDisplay::TableCell => DisplayMode::TableCell, StyloDisplay::TableColumn => DisplayMode::TableColumn, StyloDisplay::TableColumnGroup => DisplayMode::TableColumnGroup, StyloDisplay::TableCaption => DisplayMode::TableCaption, StyloDisplay::FlowRoot => DisplayMode::FlowRoot, _ => display_fallback(display));

#[cold]
fn display_fallback(display: StyloDisplay) -> DisplayMode {
    match display.outside() {
        DisplayOutside::None => DisplayMode::None,
        DisplayOutside::Inline => match display.inside() {
            DisplayInside::FlowRoot => DisplayMode::InlineBlock,
            DisplayInside::Flex => DisplayMode::InlineFlex,
            DisplayInside::Grid => DisplayMode::InlineGrid,
            DisplayInside::Table => DisplayMode::InlineTable,
            _ => DisplayMode::Inline,
        },
        _ => match display.inside() {
            DisplayInside::Contents => DisplayMode::Contents,
            DisplayInside::FlowRoot => DisplayMode::FlowRoot,
            DisplayInside::Flex => DisplayMode::Flex,
            DisplayInside::Grid => DisplayMode::Grid,
            DisplayInside::Table => DisplayMode::Table,
            _ => DisplayMode::Block,
        },
    }
}

map_fn!(position_kind(value: PositionProperty) -> PositionKind; PositionProperty::Static => PositionKind::Static, PositionProperty::Relative => PositionKind::Relative, PositionProperty::Absolute => PositionKind::Absolute, PositionProperty::Fixed => PositionKind::Fixed, PositionProperty::Sticky => PositionKind::Sticky);
map_fn!(float_side(value: Float, ltr: bool) -> FloatSide; Float::None => FloatSide::None, Float::Left => FloatSide::Left, Float::Right => FloatSide::Right, Float::InlineStart if ltr => FloatSide::Left, Float::InlineStart => FloatSide::Right, Float::InlineEnd if ltr => FloatSide::Right, Float::InlineEnd => FloatSide::Left);
map_fn!(clear_side(value: Clear, ltr: bool) -> ClearSide; Clear::None => ClearSide::None, Clear::Left => ClearSide::Left, Clear::Right => ClearSide::Right, Clear::Both => ClearSide::Both, Clear::InlineStart if ltr => ClearSide::Left, Clear::InlineStart => ClearSide::Right, Clear::InlineEnd if ltr => ClearSide::Right, Clear::InlineEnd => ClearSide::Left);
map_fn!(box_sizing(value: StyloBoxSizing) -> BoxSizing; StyloBoxSizing::ContentBox => BoxSizing::ContentBox, StyloBoxSizing::BorderBox => BoxSizing::BorderBox);
map_fn!(writing_mode(value: WritingModeProperty) -> WritingMode; WritingModeProperty::HorizontalTb => WritingMode::HorizontalTb, WritingModeProperty::VerticalRl => WritingMode::VerticalRl, WritingModeProperty::VerticalLr => WritingMode::VerticalLr, WritingModeProperty::SidewaysRl => WritingMode::SidewaysRl, WritingModeProperty::SidewaysLr => WritingMode::SidewaysLr);
map_fn!(direction(value: DirectionProperty) -> Direction; DirectionProperty::Ltr => Direction::Ltr, DirectionProperty::Rtl => Direction::Rtl);

map_fn!(size_value(value: &Size) -> LengthPctAuto; Size::LengthPercentage(lp) => LengthPctAuto::from_lp(&lp.0), Size::Auto | Size::Stretch | Size::WebkitFillAvailable => LengthPctAuto::Auto, Size::MinContent => LengthPctAuto::MinContent, Size::MaxContent => LengthPctAuto::MaxContent, Size::FitContent | Size::FitContentFunction(_) => LengthPctAuto::FitContent, Size::AnchorSizeFunction(_) | Size::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);
map_fn!(max_size_value(value: &MaxSize) -> LengthPctAuto; MaxSize::LengthPercentage(lp) => LengthPctAuto::from_lp(&lp.0), MaxSize::MinContent => LengthPctAuto::MinContent, MaxSize::MaxContent => LengthPctAuto::MaxContent, MaxSize::FitContent | MaxSize::FitContentFunction(_) => LengthPctAuto::FitContent, MaxSize::None | MaxSize::Stretch | MaxSize::WebkitFillAvailable | MaxSize::AnchorSizeFunction(_) | MaxSize::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);
map_fn!(margin_value(value: &Margin) -> LengthPctAuto; Margin::LengthPercentage(lp) => LengthPctAuto::from_lp(lp), Margin::Auto | Margin::AnchorSizeFunction(_) | Margin::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);
map_fn!(inset_value(value: &Inset) -> LengthPctAuto; Inset::LengthPercentage(lp) => LengthPctAuto::from_lp(lp), Inset::Auto | Inset::AnchorFunction(_) | Inset::AnchorSizeFunction(_) | Inset::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);
fn aspect_ratio(value: AspectRatio) -> Option<f32> {
    match value.ratio {
        PreferredRatio::Ratio(ratio) if !ratio.is_degenerate() => Some(ratio.0 .0 / ratio.1 .0),
        _ => None,
    }
}
map_fn!(overflow_mode(value: StyloOverflow) -> OverflowMode; StyloOverflow::Visible => OverflowMode::Visible, StyloOverflow::Hidden => OverflowMode::Hidden, StyloOverflow::Clip => OverflowMode::Clip, StyloOverflow::Scroll => OverflowMode::Scroll, StyloOverflow::Auto => OverflowMode::Auto);
map_fn!(flex_direction(value: StyloFlexDirection) -> FlexDirection; StyloFlexDirection::Row => FlexDirection::Row, StyloFlexDirection::RowReverse => FlexDirection::RowReverse, StyloFlexDirection::Column => FlexDirection::Column, StyloFlexDirection::ColumnReverse => FlexDirection::ColumnReverse);
map_fn!(flex_basis(value: &FlexBasis) -> LengthPctAuto; FlexBasis::Content => LengthPctAuto::Auto, FlexBasis::Size(size) => size_value(size));
map_fn!(align_value(flags: AlignFlags) -> AlignValue; AlignFlags::AUTO => AlignValue::Auto, AlignFlags::NORMAL => AlignValue::Normal, AlignFlags::STRETCH => AlignValue::Stretch, AlignFlags::START | AlignFlags::FLEX_START | AlignFlags::SELF_START | AlignFlags::LEFT => AlignValue::Start, AlignFlags::END | AlignFlags::FLEX_END | AlignFlags::SELF_END | AlignFlags::RIGHT => AlignValue::End, AlignFlags::CENTER | AlignFlags::ANCHOR_CENTER => AlignValue::Center, AlignFlags::BASELINE | AlignFlags::LAST_BASELINE => AlignValue::Baseline, AlignFlags::SPACE_BETWEEN => AlignValue::SpaceBetween, AlignFlags::SPACE_AROUND => AlignValue::SpaceAround, AlignFlags::SPACE_EVENLY => AlignValue::SpaceEvenly, _ => AlignValue::Normal);
map_fn!(gap_length(value: &NonNegativeLengthPercentageOrNormal) -> LengthPct; NonNegativeLengthPercentageOrNormal::Normal => LengthPct::Px(0.0), NonNegativeLengthPercentageOrNormal::LengthPercentage(lp) => length_pct(&lp.0));
map_fn!(grid_track_list(value: &GridTemplateComponent) -> GridTrackList; GridTemplateComponent::None => GridTrackList::Tracks(Vec::new()), GridTemplateComponent::Subgrid(_) => GridTrackList::Subgrid, GridTemplateComponent::TrackList(list) => GridTrackList::Tracks(flatten_track_list(list)));
map_fn!(table_layout(value: StyloTableLayout) -> TableLayoutMode; StyloTableLayout::Auto => TableLayoutMode::Auto, StyloTableLayout::Fixed => TableLayoutMode::Fixed);
map_fn!(border_collapse(value: StyloBorderCollapse) -> BorderCollapse; StyloBorderCollapse::Separate => BorderCollapse::Separate, StyloBorderCollapse::Collapse => BorderCollapse::Collapse);
map_fn!(caption_side(value: StyloCaptionSide) -> CaptionSide; StyloCaptionSide::Top => CaptionSide::Top, StyloCaptionSide::Bottom => CaptionSide::Bottom);
map_fn!(line_height(value: LineHeight, font_size: f32) -> Option<f32>; LineHeight::Normal => None, LineHeight::Number(number) => Some(font_size * number.0), LineHeight::Length(length) => Some(length.px()));
map_fn!(text_align(value: StyloTextAlign) -> TextAlign; StyloTextAlign::Start => TextAlign::Start, StyloTextAlign::End => TextAlign::End, StyloTextAlign::Left | StyloTextAlign::MozLeft => TextAlign::Left, StyloTextAlign::Right | StyloTextAlign::MozRight => TextAlign::Right, StyloTextAlign::Center | StyloTextAlign::MozCenter => TextAlign::Center, StyloTextAlign::Justify => TextAlign::Justify);
map_fn!(break_between(value: BreakBetween) -> BreakValue; BreakBetween::Auto => BreakValue::Auto, BreakBetween::Avoid | BreakBetween::AvoidPage | BreakBetween::AvoidColumn | BreakBetween::AvoidRegion => BreakValue::Avoid, BreakBetween::Page => BreakValue::Page, BreakBetween::Always | BreakBetween::Left | BreakBetween::Right | BreakBetween::Recto | BreakBetween::Verso | BreakBetween::Column | BreakBetween::Region => BreakValue::Always);
map_fn!(break_within(value: BreakWithin) -> BreakValue; BreakWithin::Auto => BreakValue::Auto, BreakWithin::Avoid | BreakWithin::AvoidPage | BreakWithin::AvoidColumn | BreakWithin::AvoidRegion => BreakValue::Avoid);

map_fn!(border_width(width: &BorderSideWidth, style: BorderStyle) -> f32; _ if style.none_or_hidden() => 0.0, _ => width.0.to_f32_px());
map_fn!(flex_wrap(value: StyloFlexWrap) -> FlexWrap; _ if value.contains(StyloFlexWrap::WRAP_REVERSE) => FlexWrap::WrapReverse, _ if value.contains(StyloFlexWrap::WRAP) => FlexWrap::Wrap, _ => FlexWrap::NoWrap);

#[cold]
fn flatten_track_list(list: &StyloTrackList) -> Vec<TrackSize> {
    const MAX_EXPANDED_TRACKS: usize = 1024;
    let mut tracks = Vec::new();
    for value in list.values.iter() {
        if tracks.len() >= MAX_EXPANDED_TRACKS {
            break;
        }
        match value {
            TrackListValue::TrackSize(size) => tracks.push(track_size(size)),
            TrackListValue::TrackRepeat(repeat) => {
                let count = match repeat.count {
                    RepeatCount::Number(count) => count.clamp(0, MAX_REPEAT_TRACKS as i32) as usize,
                    RepeatCount::AutoFill | RepeatCount::AutoFit => 1,
                };
                for _ in 0..count {
                    if tracks.len() >= MAX_EXPANDED_TRACKS {
                        break;
                    }
                    let room = MAX_EXPANDED_TRACKS - tracks.len();
                    tracks.extend(repeat.track_sizes.iter().take(room).map(track_size));
                }
            }
        }
    }
    tracks
}

map_fn!(first_implicit_track(value: &ImplicitGridTracks) -> TrackSize; _ => value.0.iter().next().map(track_size).unwrap_or(TrackSize::Auto));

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
            // TrackSize has no calc variant; keep its absolute part.
            LengthPct::Calc { px, .. } => TrackSize::Px(px),
        },
        TrackBreadth::Flex(flex) => TrackSize::Fr(flex.0),
        TrackBreadth::Auto => TrackSize::Auto,
        TrackBreadth::MinContent => TrackSize::MinContent,
        TrackBreadth::MaxContent => TrackSize::MaxContent,
    }
}

map_fn!(grid_line(value: &StyloGridLine) -> GridLine; _ if value.is_auto() => GridLine::Auto, _ if value.is_span => GridLine::Span(value.line_num.clamp(0, u16::MAX as i32) as u16), _ if value.line_num != 0 => GridLine::Line(value.line_num.clamp(i16::MIN as i32, i16::MAX as i32) as i16), _ => GridLine::Auto);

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

map_fn!(line_clamp(value: &LineClamp) -> Option<u32>; _ => value.max_lines.lines_value().map(|lines| lines.0.max(1) as u32));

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
        assert!(style.has_transform && style.has_backdrop_filter);
        assert_eq!(
            (style.flex_direction, style.flex_wrap),
            (FlexDirection::ColumnReverse, FlexWrap::Wrap)
        );
        assert_close(style.flex_grow, 2.0);
        assert_eq!(style.flex_basis, LengthPctAuto::Percent(0.3));
        assert_eq!(style.align_items, AlignValue::Center);
        assert_eq!(style.align_self, AlignValue::End);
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
    }
}
