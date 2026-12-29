// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Concrete CSS layout style extraction from Stylo computed values.
use std::cell::RefCell;
#[cfg(test)]
use std::cell::Cell;
use std::num::NonZeroU32;
use std::sync::Arc;

use smallvec::SmallVec;
use style::counter_style::{CounterStyle, Symbol, SymbolsType};
use style::properties::style_structs::Position;
use style::properties::{ComputedValues, LonghandId};
use style::values::computed::basic_shape::ClipPath;
use style::values::computed::font::{GenericFontFamily, SingleFontFamily};
use style::values::computed::length::NonNegativeLengthPercentageOrNormal;
use style::values::computed::length_percentage::{CalcLengthPercentage, Unpacked};
use style::values::computed::position::{AnchorSide as StyloAnchorSide, PositionAreaAxis};
use style::values::computed::table::CaptionSide as StyloCaptionSide;
use style::values::computed::ColumnWrap as StyloColumnWrap;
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
    OverflowWrap as StyloOverflowWrap, Perspective, PointerEvents,
    PositionArea as StyloPositionArea, PositionProperty, Rotate, Scale, Size,
    TableLayout as StyloTableLayout, TextAlign as StyloTextAlign, TextAlignLast, TextBoxEdge,
    TextBoxTrim, TextTransform, TextOrientation as StyloTextOrientation, TextWrapMode,
    TextSpacingTrim as StyloTextSpacingTrim, TextWrapStyle as StyloTextWrapStyle,
    TrackList as StyloTrackList, TransformOperation, Translate, Visibility, WhiteSpaceCollapse,
    WillChange, WordBreak as StyloWordBreak, WritingModeProperty, ZIndex,
};
use style::values::generics::box_::BaselineShiftKeyword;
use style::values::generics::grid::{
    RepeatCount, TrackBreadth, TrackListValue, TrackSize as StyloTrackSize,
};
use style::values::generics::length::AnchorSizeKeyword;
use style::values::generics::length::LengthPercentageOrAuto as StyloLengthPercentageOrAuto;
use style::values::generics::position::{AnchorSideKeyword, PreferredRatio, TreeScoped};
use style::values::specified::align::AlignFlags;
use style::values::specified::box_::{DisplayInside, DisplayOutside, WillChangeBits};
use style::values::specified::position::{
    PositionAnchorKeyword, PositionAreaKeyword, PositionAreaTrack,
};
use style::values::specified::text::{TextEdge, TextEdgeKeyword, TextOverflowSide};
use style::values::CustomIdent;
use style::values::DashedIdent;
use style::OwnedSlice;
use wave_text::bidi_segment::{LineBreakStrictnessMode, OverflowWrap, WhiteSpaceMode, WordBreak};
use wave_text::fonts::{FontStyle, GenericFamily};

use super::anchor::{
    AnchorArea, AnchorFn, AnchorFnKind, AnchorRare, AnchorSide, AnchorSizeKind, AreaTrack,
};
use super::box_style::BoxStyle;
use super::calc::{calc_size_from_parts, fit_length_pct, intern_calc, sample_parts};
use super::content::{content_join_text, ContentPiece};
use super::enums::{
    containment_applies_to_display, AlignValue, BorderCollapse, BoxSizing, BreakValue, CaptionSide,
    ClearSide, ColumnFill, ColumnSpan, ColumnWrap, DisplayMode, FlexDirection, FlexWrap, FloatSide,
    IndentedLines, ListStyleType, OverflowMode, OverEdge, PositionKind, RubyAlign, RubyOverhang,
    TableLayoutMode, TextAlign, TextOrientation, TextWrapStyle, TextBox, UnderEdge, VerticalAlign,
};
use super::flags::{
    FLAG_COLUMN_GAP_NORMAL, FLAG_FONT_KERNING, FLAG_FONT_LIGATURES, FLAG_GRID_AUTO_FLOW_COLUMN,
    FLAG_GRID_AUTO_FLOW_DENSE, FLAG_HAS_BACKDROP_FILTER, FLAG_HAS_CLIP_PATH, FLAG_HAS_CONTAIN_CB,
    FLAG_HAS_FILTER, FLAG_HAS_INLINE_EDGES, FLAG_HAS_INLINE_SIZE_CONTAINMENT, FLAG_HAS_ISOLATION,
    FLAG_HAS_MASK, FLAG_HAS_MIX_BLEND_MODE, FLAG_HAS_PERSPECTIVE, FLAG_HAS_SIZE_CONTAINMENT,
    FLAG_HAS_TRANSFORM, FLAG_HYPHENS_NONE, FLAG_INLINE_LIST_ITEM, FLAG_IS_SIZE_CONTAINER,
    FLAG_LIST_STYLE_INSIDE, FLAG_ORIGINAL_INLINE_LEVEL, FLAG_POINTER_EVENTS_NONE,
    FLAG_ROW_GAP_NORMAL, FLAG_RUBY_UNDER, FLAG_SKIPS_CONTENTS, FLAG_TAB_SIZE_IS_LENGTH,
    FLAG_TEXT_SPACING_TRIM_NONE, FLAG_TEXT_TRANSFORM_CAPITALIZE, FLAG_TEXT_TRANSFORM_LOWERCASE,
    FLAG_TEXT_TRANSFORM_UPPERCASE, FLAG_VISIBILITY_HIDDEN,
};
use super::font::{used_font_size, FontFamilies, FontFamilyEntry, FontVariantCapsMode};
use super::grid::{
    GridArea, GridLine, GridLineNameList, GridRareStyle, GridTrackList, NamedGridLine, TrackSize,
};
use super::length::{
    clamp_used_length, layout_length, length_pct_nonzero, margin_nonzero, CalcSizeBasis, LengthPct,
    LengthPctAuto,
};
use super::rare::{shared_cold, ColdRare, RareBoxStyle};
use super::transform::{split_transform, DeferredSlot, TransformOp, TransformOpKind};
use crate::geometry::{Direction, WritingMode};
use crate::sand_style::counter_styles::{CounterStyleRef, IdentName, SymbolsSystem};

const MAX_REPEAT_TRACKS: usize = 10_000;

macro_rules! map_fn {
    ($name:ident($value:ident: $input:ty $(, $extra:ident: $extra_ty:ty)*) -> $output:ty; $($pattern:pat $(if $guard:expr)? => $result:expr),* $(,)?) => {
        fn $name($value: $input $(, $extra: $extra_ty)*) -> $output {
            match $value { $($pattern $(if $guard)? => $result),* }
        }
    };
}

impl LengthPctAuto {
    pub(crate) fn from_lp(lp: &LengthPercentage) -> Self {
        Self::from_length_pct(length_pct(lp))
    }
}

/// Whether an inline box paints a background, an outline or a box shadow of its own.
#[inline]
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

/// Slots of the extracted-style memo. A page has a few hundred distinct styles, so a direct-mapped
/// table this size holds them and a miss only costs one extraction.
const EXTRACT_SLOTS: usize = 512;

/// One extracted style and the computed style its key names. The entry keeps the computed style
/// alive, so no other style can take the addresses of its structs while it is here.
struct ExtractSlot {
    key: StyleKey,
    _held: ComputedValues,
    style: BoxStyle,
}

thread_local! {
    static EXTRACTED: RefCell<Vec<Option<Box<ExtractSlot>>>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    pub(super) static EXTRACTIONS: Cell<u32> = const { Cell::new(0) };
}

/// Drop the extracted styles, so they do not keep style structs alive that the page let go of.
pub(crate) fn clear_extract_cache() {
    EXTRACTED.with(|cache| cache.borrow_mut().clear());
}

/// The address of every Stylo style struct that extraction reads, plus the flags. Two computed
/// styles with the same addresses extract to equal box styles.
pub(super) type StyleKey = [usize; 24];

pub(super) fn style_key(cv: &ComputedValues) -> StyleKey {
    [
        cv.get_background() as *const _ as usize,
        cv.get_border() as *const _ as usize,
        cv.get_box() as *const _ as usize,
        cv.get_column() as *const _ as usize,
        cv.get_counters() as *const _ as usize,
        cv.get_effects() as *const _ as usize,
        cv.get_font() as *const _ as usize,
        cv.get_inherited_box() as *const _ as usize,
        cv.get_inherited_svg() as *const _ as usize,
        cv.get_inherited_table() as *const _ as usize,
        cv.get_inherited_text() as *const _ as usize,
        cv.get_inherited_ui() as *const _ as usize,
        cv.get_list() as *const _ as usize,
        cv.get_margin() as *const _ as usize,
        cv.get_outline() as *const _ as usize,
        cv.get_padding() as *const _ as usize,
        cv.get_page() as *const _ as usize,
        cv.get_position() as *const _ as usize,
        cv.get_svg() as *const _ as usize,
        cv.get_table() as *const _ as usize,
        cv.get_text() as *const _ as usize,
        cv.get_ui() as *const _ as usize,
        cv.get_xul() as *const _ as usize,
        cv.flags.bits() as usize,
    ]
}

fn slot_of(key: &StyleKey) -> usize {
    let hash = key.iter().fold(0u64, |hash, &part| {
        (hash.rotate_left(11) ^ part as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
    });
    (hash >> 32) as usize & (EXTRACT_SLOTS - 1)
}

fn cached_style(key: &StyleKey) -> Option<BoxStyle> {
    EXTRACTED.with(|cache| {
        let cache = cache.borrow();
        let slot = cache.get(slot_of(key))?.as_ref()?;
        (slot.key == *key).then(|| slot.style.clone())
    })
}

fn cache_style(key: StyleKey, cv: &ComputedValues, style: &BoxStyle) {
    EXTRACTED.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.is_empty() {
            cache.resize_with(EXTRACT_SLOTS, || None);
        }
        cache[slot_of(&key)] = Some(Box::new(ExtractSlot {
            key,
            _held: cv.clone(),
            style: style.clone(),
        }));
    });
}

impl BoxStyle {
    /// Run `f` on the box style of `cv` without copying it out of the memo.
    pub(crate) fn with_extracted<R>(cv: &ComputedValues, f: impl FnOnce(&BoxStyle) -> R) -> R {
        let key = style_key(cv);
        EXTRACTED.with(|cache| {
            {
                let cache = cache.borrow();
                let slot = cache.get(slot_of(&key)).and_then(|slot| slot.as_deref());
                if let Some(slot) = slot.filter(|slot| slot.key == key) {
                    return f(&slot.style);
                }
            }
            #[cfg(test)]
            EXTRACTIONS.with(|count| count.set(count.get() + 1));
            let style = extract_box_style_uncached(cv);
            cache_style(key, cv, &style);
            f(&style)
        })
    }
}

/// The box style of a computed style, reusing the last extraction of the same style structs.
pub fn extract_box_style(cv: &ComputedValues) -> BoxStyle {
    let key = style_key(cv);
    if let Some(known) = cached_style(&key) {
        return known;
    }
    #[cfg(test)]
    EXTRACTIONS.with(|count| count.set(count.get() + 1));
    let style = extract_box_style_uncached(cv);
    cache_style(key, cv, &style);
    style
}

/// Extract concrete layout style values from a Stylo computed style.
#[inline(never)]
fn extract_box_style_uncached(cv: &ComputedValues) -> BoxStyle {
    let box_style = cv.get_box();
    let display = display_mode(box_style.display);
    let pos = cv.get_position();
    let column = cv.get_column();
    let column_count = column_count_of(&column.column_count);
    let column_width = column_length_of(&column.column_width);
    let column_height = column_length_of(&column.column_height);
    let column_fill = column_fill_of(&column.column_fill);
    let column_wrap = column_wrap_of(&column.column_wrap);
    let column_span = column_span_of(&column.column_span);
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
    let width = size_value(&pos.width);
    let height = size_value(&pos.height);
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
    let will_change_cb = will_change_fixed_cb(&box_style.will_change);
    let will_change_stacking = will_change_stacking(&box_style.will_change);
    let contain = box_style.contain;
    let content_visibility = *box_style.get_content_visibility();
    let skips_contents = content_visibility == ContentVisibility::Hidden;
    let content_visibility_contained =
        skips_contents || content_visibility == ContentVisibility::Auto;
    let container_type = box_style.get_container_type();
    let clips_paint_contain = contain.contains(Contain::PAINT) || content_visibility_contained;
    let contain_cb = contain.contains(Contain::LAYOUT)
        || clips_paint_contain
        || box_style
            .will_change
            .bits
            .intersects(WillChangeBits::CONTAIN);
    if contain_cb {
        flags |= FLAG_HAS_CONTAIN_CB;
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
    let aspect_ratio_auto = pos.aspect_ratio.auto && aspect_ratio_value.is_some();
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
    let safe_align_items = align_items_flags.contains(AlignFlags::SAFE);
    let safe_align_self = align_self_flags.contains(AlignFlags::SAFE);
    let safe_align_content = align_content_flags.contains(AlignFlags::SAFE);
    let safe_justify_content = justify_content_flags.contains(AlignFlags::SAFE);
    let safe_justify_items = justify_items_flags.contains(AlignFlags::SAFE);
    let safe_justify_self = justify_self_flags.contains(AlignFlags::SAFE);
    if !pos.grid_auto_flow.contains(GridAutoFlow::ROW) {
        flags |= FLAG_GRID_AUTO_FLOW_COLUMN;
    }
    if pos.grid_auto_flow.contains(GridAutoFlow::DENSE) {
        flags |= FLAG_GRID_AUTO_FLOW_DENSE;
    }
    if !matches!(font.font_kerning, FontKerning::None) {
        flags |= FLAG_FONT_KERNING;
    }
    if font_ligatures(font.font_variant_ligatures) {
        flags |= FLAG_FONT_LIGATURES;
    }
    if matches!(text.hyphens, Hyphens::None) {
        flags |= FLAG_HYPHENS_NONE;
    }
    if tab_size_is_length {
        flags |= FLAG_TAB_SIZE_IS_LENGTH;
    }
    if matches!(list.list_style_position, ListStylePosition::Inside) {
        flags |= FLAG_LIST_STYLE_INSIDE;
    }
    if matches!(
        text.ruby_position,
        style::values::computed::RubyPosition::Under
            | style::values::computed::RubyPosition::AlternateUnder
    ) {
        flags |= FLAG_RUBY_UNDER;
    }
    if !matches!(inherited_box.visibility, Visibility::Visible) {
        flags |= FLAG_VISIBILITY_HIDDEN;
    }
    if matches!(inherited_ui.pointer_events, PointerEvents::None) {
        flags |= FLAG_POINTER_EVENTS_NONE;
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
    let grid_rare = if grid_rare_is_plain(pos) {
        None
    } else {
        extract_grid_rare(cv)
    };
    let transform_origin = &box_style.transform_origin;
    let (origin_px_x, origin_pct_x) = origin_parts(&transform_origin.horizontal);
    let (origin_px_y, origin_pct_y) = origin_parts(&transform_origin.vertical);
    let transform_origin_px = [origin_px_x, origin_px_y];
    let transform_origin_pct = [origin_pct_x, origin_pct_y];
    let (transform, deferred_transform) = if transform_list_has {
        stylo_transform_ops(
            &box_style.transform,
            &box_style.translate,
            &box_style.rotate,
            &box_style.scale,
        )
        .and_then(|ops| split_transform(ops, transform_origin_pct, transform_origin_px))
        .unwrap_or((None, None))
    } else {
        (None, None)
    };
    let content = cv.get_content();
    let content_none = matches!(content, Content::None);
    let (content_image, content_text, content_pieces) = if matches!(content, Content::Items(_)) {
        let pieces = content_pieces(content);
        (
            content_has_image(content),
            content_join_text(&pieces),
            pieces,
        )
    } else {
        (false, None, Box::new([]) as Box<[ContentPiece]>)
    };
    let (contain_intrinsic_width, contain_intrinsic_width_auto) =
        contain_intrinsic_length(pos.get_contain_intrinsic_width());
    let (contain_intrinsic_height, contain_intrinsic_height_auto) =
        contain_intrinsic_length(pos.get_contain_intrinsic_height());
    let anchor_rare_value = anchor_rare(cv, &pos, align_self_flags, justify_self_flags);
    let align_content_unsafe = align_content_flags.contains(AlignFlags::UNSAFE);
    let align_self_unsafe = align_self_flags.contains(AlignFlags::UNSAFE);
    let justify_self_unsafe = justify_self_flags.contains(AlignFlags::UNSAFE);
    let block_align = block_align_of(cv.get_text_align());
    let hides_baselines = contain.contains(Contain::LAYOUT) || content_visibility_contained;
    let inset_values = [
        inset_value(&pos.top),
        inset_value(&pos.right),
        inset_value(&pos.bottom),
        inset_value(&pos.left),
    ];
    let min_width_value = size_value(&pos.min_width);
    let min_height_value = size_value(&pos.min_height);
    let max_width_value = max_size_value(&pos.max_width);
    let max_height_value = max_size_value(&pos.max_height);
    let opacity_value = effects.opacity;
    let order_value = *cv.get_order();
    let flex_wrap_value = flex_wrap(pos.flex_wrap);
    let flex_grow_value = pos.flex_grow.0;
    let flex_shrink_value = pos.flex_shrink.0;
    let flex_basis_value = flex_basis(&pos.flex_basis);
    let align_items_value = align_value(align_items_flags);
    let align_self_value = align_value(align_self_flags);
    let align_content_value = align_value(align_content_flags);
    let justify_content_value = align_value(justify_content_flags);
    let justify_items_value = align_value(justify_items_flags);
    let justify_self_value = align_value(justify_self_flags);
    let row_gap_value = gap_length(&pos.row_gap);
    let column_gap_value = gap_length(&pos.column_gap);
    let table_layout_value = table_layout(*cv.get_table_layout());
    let border_collapse_value = border_collapse(inherited_table.border_collapse);
    let border_spacing_value = (
        layout_length(inherited_table.border_spacing.0.width.px()),
        layout_length(inherited_table.border_spacing.0.height.px()),
    );
    let caption_side_value = caption_side(inherited_table.caption_side);
    let font_stretch_value = font.font_width.to_percentage().0 * 100.0;
    let text_align_last_value = text_align_last(text.text_align_last);
    let text_indent_value = length_pct(&text.text_indent.length);
    let indented_lines_value =
        IndentedLines::new(text.text_indent.hanging, text.text_indent.each_line);
    let orphans_value = inherited_box.orphans.clamp(1, 255) as u8;
    let widows_value = inherited_box.widows.clamp(1, 255) as u8;
    let letter_spacing_value =
        clamp_used_length(text.letter_spacing.0.resolve(Length::new(font_size)).px());
    let word_spacing_value =
        clamp_used_length(text.word_spacing.resolve(Length::new(font_size)).px());
    let list_style_type_value = list_style_type(&list.list_style_type.0);
    let ruby_overhang_value = ruby_overhang_of(&text.ruby_overhang);
    let ruby_align_value = ruby_align_of(&text.ruby_align);
    // Other boxes than a vertical `-webkit-box` show all their lines.
    let line_clamp_value = line_clamp(&clamp).filter(|_| {
        cv.flags
            .contains(style::computed_value_flags::ComputedValueFlags::IS_WEBKIT_LINE_CLAMP_CONTEXT)
    });
    let text_box_style = text_box_value(cv.get_text().text_box_trim, text.text_box_edge);
    let break_before_value = break_between(box_style.break_before);
    let break_after_value = break_between(box_style.break_after);
    let break_inside_value = break_within(box_style.break_inside);
    let rare = {
        let cold = shared_cold(ColdRare {
            content_text,
            content_pieces,
            content_none,
            content_image,
            align_self_unsafe,
            justify_self_unsafe,
            safe_align_items,
            safe_align_self,
            safe_align_content,
            safe_justify_content,
            safe_justify_items,
            safe_justify_self,
            will_change_cb,
            will_change_stacking,
            column_fill,
            column_wrap,
            column_span,
            text_overflow_ellipsis,
            clone_decoration,
            contain_intrinsic_width,
            contain_intrinsic_height,
            contain_intrinsic_width_auto,
            contain_intrinsic_height_auto,
            keeps_auto_min: [false; 2],
            hides_baselines,
        });
        let rare = RareBoxStyle {
            cold,
            transform,
            transform_origin_pct,
            align_content_unsafe,
            clips_paint_contain,
            aspect_ratio_auto,
            grid: grid_rare,
            column_count,
            column_width,
            column_height,
            block_align,
            anchor: anchor_rare_value,
            padding: padding_values,
            inset: inset_values,
            min_width: min_width_value,
            min_height: min_height_value,
            max_width: max_width_value,
            max_height: max_height_value,
            aspect_ratio: aspect_ratio_value,
            z_index,
            opacity: opacity_value,
            order: order_value,
            flex_direction: flex_dir,
            flex_wrap: flex_wrap_value,
            flex_grow: flex_grow_value,
            flex_shrink: flex_shrink_value,
            flex_basis: flex_basis_value,
            align_items: align_items_value,
            align_self: align_self_value,
            align_content: align_content_value,
            justify_content: justify_content_value,
            justify_items: justify_items_value,
            justify_self: justify_self_value,
            row_gap: row_gap_value,
            column_gap: column_gap_value,
            table_layout: table_layout_value,
            border_collapse: border_collapse_value,
            border_spacing: border_spacing_value,
            caption_side: caption_side_value,
            font_stretch: font_stretch_value,
            text_align_last: text_align_last_value,
            text_indent: text_indent_value,
            indented_lines: indented_lines_value,
            orphans: orphans_value,
            widows: widows_value,
            tab_size,
            letter_spacing: letter_spacing_value,
            word_spacing: word_spacing_value,
            list_style_type: list_style_type_value,
            ruby_align: ruby_align_value,
            ruby_overhang: ruby_overhang_value,
            line_clamp: line_clamp_value,
            text_box: text_box_style,
            break_before: break_before_value,
            break_after: break_after_value,
            break_inside: break_inside_value,
            deferred_transform: DeferredSlot(deferred_transform),
        };
        if rare.deferred_transform.0.is_some() {
            Some(Arc::new(rare))
        } else {
            rare.into_shared()
        }
    };

    BoxStyle {
        display,
        position: position_kind(box_style.position),
        float: float_side(box_style.float, ltr),
        clear: clear_side(box_style.clear, ltr),
        box_sizing: box_sizing(*cv.get_box_sizing()),
        writing_mode: writing_mode(*inherited_box.get_writing_mode()),
        text_orientation: text_orientation(*inherited_box.get_text_orientation()),
        direction,
        width,
        height,
        margin: margin_values,
        border: border_values,
        overflow_x: overflow_x_value,
        overflow_y: overflow_mode(*cv.get_overflow_y()),
        flags,
        font_size: used_font_size(adjusted_font_size),
        line_height: line_height(font.line_height, font_size),
        font_families: FontFamilies::with_stylo(
            font_families,
            font_caps,
            font_settings,
            Some(font.font_family.families.clone()),
        ),
        generic_family,
        font_weight: font.font_weight.value(),
        font_style: font_style(font.font_style),
        text_align: text_align(*cv.get_text_align()),
        white_space: white_space_value,
        text_wrap: text_wrap_style(text.text_wrap_style),
        word_break: word_break(text.word_break),
        overflow_wrap: if matches!(text.word_break, StyloWordBreak::BreakWord) {
            OverflowWrap::Anywhere
        } else {
            overflow_wrap(text.overflow_wrap)
        },
        line_break: line_break(text.line_break),
        vertical_align: vertical_align(box_style.alignment_baseline, &box_style.baseline_shift),
        rare,
    }
}

#[inline(never)]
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
            value => VerticalAlign::Math(value),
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

#[inline(never)]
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
#[cold]
#[inline(never)]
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

#[cold]
#[inline(never)]
fn content_pieces(value: &Content) -> Box<[ContentPiece]> {
    let Content::Items(items) = value else {
        return Box::new([]);
    };
    let end = items.alt_start.min(items.items.len());
    let mut pieces = Vec::new();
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
                ContentPiece::Image(url.as_str().to_string())
            }
            ContentItem::Counter(name, style) => ContentPiece::Counter {
                name: name.0.to_string(),
                style: counter_style_ref(style),
            },
            ContentItem::Counters(name, separator, style) => ContentPiece::Counters {
                name: name.0.to_string(),
                separator: separator.to_string(),
                style: counter_style_ref(style),
            },
            ContentItem::OpenQuote => ContentPiece::OpenQuote,
            ContentItem::CloseQuote => ContentPiece::CloseQuote,
            ContentItem::NoOpenQuote => ContentPiece::NoOpenQuote,
            ContentItem::NoCloseQuote => ContentPiece::NoCloseQuote,
        };
        pieces.push(piece);
    }
    pieces.into_boxed_slice()
}

/// The Wave form of a Stylo counter style in `content` or `list-style-type`.
pub(crate) fn counter_style_ref(style: &CounterStyle) -> CounterStyleRef {
    match style {
        CounterStyle::Name(name) => CounterStyleRef::Name(name.0.to_string()),
        CounterStyle::Symbols { ty, symbols } => CounterStyleRef::Symbols {
            system: symbols_system(*ty),
            symbols: symbols.0.iter().map(counter_symbol_text).collect(),
        },
        CounterStyle::None => CounterStyleRef::Name("none".to_owned()),
        CounterStyle::String(text) => CounterStyleRef::Name(text.0.to_string()),
    }
}

fn symbols_system(ty: SymbolsType) -> SymbolsSystem {
    match ty {
        SymbolsType::Cyclic => SymbolsSystem::Cyclic,
        SymbolsType::Numeric => SymbolsSystem::Numeric,
        SymbolsType::Alphabetic => SymbolsSystem::Alphabetic,
        SymbolsType::Symbolic => SymbolsSystem::Symbolic,
        SymbolsType::Fixed => SymbolsSystem::Fixed,
    }
}

fn counter_symbol_text(symbol: &Symbol) -> String {
    match symbol {
        Symbol::String(text) => text.to_string(),
        Symbol::Ident(ident) => ident.0.to_string(),
    }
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
        Unpacked::Calc(calc) => {
            sample_parts(&|basis| clamp_used_length(calc.resolve(Length::new(basis)).px()))
        }
    }
}

fn stylo_op(op: &TransformOperation) -> Option<TransformOp> {
    let (kind, is_3d) = match op {
        TransformOperation::Matrix(m) => (
            TransformOpKind::Matrix([m.a, m.b, m.c, m.d, m.e, m.f]),
            false,
        ),
        TransformOperation::Matrix3D(m) => (
            TransformOpKind::Matrix3D([
                m.m11, m.m12, m.m13, m.m14, m.m21, m.m22, m.m23, m.m24, m.m31, m.m32, m.m33, m.m34,
                m.m41, m.m42, m.m43, m.m44,
            ]),
            true,
        ),
        TransformOperation::Skew(ax, ay) => {
            (TransformOpKind::Skew(ax.radians(), ay.radians()), false)
        }
        TransformOperation::SkewX(ax) => (TransformOpKind::Skew(ax.radians(), 0.0), false),
        TransformOperation::SkewY(ay) => (TransformOpKind::Skew(0.0, ay.radians()), false),
        TransformOperation::Translate(x, y) => (
            TransformOpKind::Translate(length_pct(x), length_pct(y), 0.0),
            false,
        ),
        TransformOperation::TranslateX(x) => (
            TransformOpKind::Translate(length_pct(x), LengthPct::Px(0.0), 0.0),
            false,
        ),
        TransformOperation::TranslateY(y) => (
            TransformOpKind::Translate(LengthPct::Px(0.0), length_pct(y), 0.0),
            false,
        ),
        TransformOperation::TranslateZ(z) => (
            TransformOpKind::Translate(LengthPct::Px(0.0), LengthPct::Px(0.0), z.px()),
            true,
        ),
        TransformOperation::Translate3D(x, y, z) => (
            TransformOpKind::Translate(length_pct(x), length_pct(y), z.px()),
            true,
        ),
        TransformOperation::Scale(x, y) => (TransformOpKind::Scale(*x, *y, 1.0), false),
        TransformOperation::ScaleX(x) => (TransformOpKind::Scale(*x, 1.0, 1.0), false),
        TransformOperation::ScaleY(y) => (TransformOpKind::Scale(1.0, *y, 1.0), false),
        TransformOperation::ScaleZ(z) => (TransformOpKind::Scale(1.0, 1.0, *z), true),
        TransformOperation::Scale3D(x, y, z) => (TransformOpKind::Scale(*x, *y, *z), true),
        TransformOperation::Rotate(angle) => (
            TransformOpKind::Rotate(0.0, 0.0, 1.0, angle.radians()),
            false,
        ),
        TransformOperation::RotateZ(angle) => (
            TransformOpKind::Rotate(0.0, 0.0, 1.0, angle.radians()),
            true,
        ),
        TransformOperation::RotateX(angle) => (
            TransformOpKind::Rotate(1.0, 0.0, 0.0, angle.radians()),
            true,
        ),
        TransformOperation::RotateY(angle) => (
            TransformOpKind::Rotate(0.0, 1.0, 0.0, angle.radians()),
            true,
        ),
        TransformOperation::Rotate3D(x, y, z, angle) => {
            (TransformOpKind::Rotate(*x, *y, *z, angle.radians()), true)
        }
        TransformOperation::Perspective(p) => (
            TransformOpKind::Perspective(p.infinity_or(|length| length.px())),
            true,
        ),
        _ => return None,
    };
    Some(TransformOp { kind, is_3d })
}

fn stylo_transform_ops(
    transform: &style::values::computed::Transform,
    translate: &Translate,
    rotate: &Rotate,
    scale: &Scale,
) -> Option<Box<[TransformOp]>> {
    let mut ops: SmallVec<[TransformOp; 8]> = SmallVec::new();
    match translate {
        Translate::None => {}
        Translate::Translate(x, y, z) => {
            let z = z.px();
            ops.push(TransformOp {
                kind: TransformOpKind::Translate(length_pct(x), length_pct(y), z),
                is_3d: z != 0.0,
            });
        }
    }
    match rotate {
        Rotate::None => {}
        Rotate::Rotate(angle) => ops.push(TransformOp {
            kind: TransformOpKind::Rotate(0.0, 0.0, 1.0, angle.radians()),
            is_3d: false,
        }),
        Rotate::Rotate3D(x, y, z, angle) => ops.push(TransformOp {
            kind: TransformOpKind::Rotate(*x, *y, *z, angle.radians()),
            is_3d: true,
        }),
    }
    match scale {
        Scale::None => {}
        Scale::Scale(x, y, z) => ops.push(TransformOp {
            kind: TransformOpKind::Scale(*x, *y, *z),
            is_3d: *z != 1.0,
        }),
    }
    for op in transform.0.iter() {
        ops.push(stylo_op(op)?);
    }
    Some(ops.into_vec().into_boxed_slice())
}

pub(crate) fn length_pct(lp: &LengthPercentage) -> LengthPct {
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

#[cold]
fn calc_length_pct(calc: &CalcLengthPercentage) -> LengthPct {
    let sample = |basis: f32| calc.resolve(Length::new(basis)).px();
    let parts = sample_parts(&|basis| clamp_used_length(sample(basis)));
    fit_length_pct(&sample, parts, || intern_calc(calc, parts.0, parts.1))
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
    calc_size_from_parts(basis, value.sum.size_coeff, value.sum.px, value.sum.pct)
}

map_fn!(size_value(value: &Size) -> LengthPctAuto; Size::LengthPercentage(lp) => LengthPctAuto::from_lp(&lp.0), Size::Auto => LengthPctAuto::Auto, Size::Stretch | Size::WebkitFillAvailable => LengthPctAuto::Stretch, Size::MinContent => LengthPctAuto::MinContent, Size::MaxContent => LengthPctAuto::MaxContent, Size::FitContent => LengthPctAuto::FitContent, Size::CalcSizeFunction(f) => calc_size_value(f), Size::AnchorSizeFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Auto, size_value), Size::FitContentFunction(_) | Size::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);
map_fn!(max_size_value(value: &MaxSize) -> LengthPctAuto; MaxSize::LengthPercentage(lp) => LengthPctAuto::from_lp(&lp.0), MaxSize::MinContent => LengthPctAuto::MinContent, MaxSize::MaxContent => LengthPctAuto::MaxContent, MaxSize::FitContent => LengthPctAuto::FitContent, MaxSize::CalcSizeFunction(f) => calc_size_value(f), MaxSize::AnchorSizeFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Auto, max_size_value), MaxSize::None | MaxSize::FitContentFunction(_) | MaxSize::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto, MaxSize::Stretch | MaxSize::WebkitFillAvailable => LengthPctAuto::Stretch);
map_fn!(margin_value(value: &Margin) -> LengthPctAuto; Margin::LengthPercentage(lp) => LengthPctAuto::from_lp(lp), Margin::AnchorSizeFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Px(0.0), margin_value), Margin::Auto | Margin::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);
map_fn!(inset_value(value: &Inset) -> LengthPctAuto; Inset::LengthPercentage(lp) => LengthPctAuto::from_lp(lp), Inset::AnchorFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Auto, inset_value), Inset::AnchorSizeFunction(f) => f.fallback.as_ref().map_or(LengthPctAuto::Auto, inset_value), Inset::Auto | Inset::AnchorContainingCalcFunction(_) => LengthPctAuto::Auto);

fn anchor_fn_name(value: &TreeScoped<DashedIdent>) -> Option<IdentName> {
    (!value.value.0.is_empty()).then(|| value.value.0.to_string())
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

#[cold]
#[inline(never)]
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

#[cold]
#[inline(never)]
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

#[cold]
#[inline(never)]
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
#[cold]
#[inline(never)]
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

#[cold]
#[inline(never)]
fn anchor_rare(
    cv: &ComputedValues,
    pos: &Position,
    align_self: AlignFlags,
    justify_self: AlignFlags,
) -> Option<Box<AnchorRare>> {
    let margin = cv.get_margin();
    let (scope, scope_all) = if cv.get_anchor_scope().is_none() {
        (Vec::<IdentName>::new().into_boxed_slice(), false)
    } else {
        anchor_scope_names(cv)
    };
    let plain_fns = [&pos.top, &pos.right, &pos.bottom, &pos.left]
        .iter()
        .all(|value| {
            !matches!(
                *value,
                Inset::AnchorFunction(_) | Inset::AnchorSizeFunction(_)
            )
        })
        && [
            &margin.margin_top,
            &margin.margin_right,
            &margin.margin_bottom,
            &margin.margin_left,
        ]
        .iter()
        .all(|value| !matches!(*value, Margin::AnchorSizeFunction(_)))
        && [&pos.width, &pos.height]
            .iter()
            .all(|value| !matches!(*value, Size::AnchorSizeFunction(_)));
    let plain = plain_fns
        && scope.is_empty()
        && !scope_all
        && cv.get_anchor_name().value.0.is_empty()
        && !matches!(
            &cv.get_position_anchor().value,
            PositionAnchorKeyword::Ident(_)
        )
        && cv.get_position_area().is_none()
        && !align_self.contains(AlignFlags::ANCHOR_CENTER)
        && !justify_self.contains(AlignFlags::ANCHOR_CENTER);
    if plain {
        return None;
    }
    let name = cv.get_anchor_name();
    let names: Box<[IdentName]> = name
        .value
        .0
        .iter()
        .map(|ident| ident.0.to_string())
        .collect();
    let default_anchor = match &cv.get_position_anchor().value {
        PositionAnchorKeyword::Ident(ident) => Some(ident.0.to_string()),
        PositionAnchorKeyword::Normal
        | PositionAnchorKeyword::None
        | PositionAnchorKeyword::Auto => None,
    };
    Some(Box::new(AnchorRare {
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
    }))
}

#[cold]
#[inline(never)]
fn anchor_scope_names(cv: &ComputedValues) -> (Box<[IdentName]>, bool) {
    let mut text = String::new();
    if cv
        .computed_or_resolved_value(LonghandId::AnchorScope, None, &mut text)
        .is_err()
    {
        return (Box::new([]), false);
    }
    let mut names: Vec<IdentName> = Vec::new();
    let mut scope_all = false;
    for part in split_css_list(&text) {
        let name = part.trim();
        if name.is_empty() || name == "none" {
            continue;
        }
        if name == "all" {
            scope_all = true;
        } else {
            names.push(unescape_css_ident(name));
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

fn contain_intrinsic_length(value: &ContainIntrinsicSize) -> (Option<f32>, bool) {
    match value {
        ContainIntrinsicSize::Length(length) => (Some(layout_length(length.px())), false),
        ContainIntrinsicSize::AutoLength(length) => (Some(layout_length(length.px())), true),
        ContainIntrinsicSize::None => (None, false),
        ContainIntrinsicSize::AutoNone => (None, true),
    }
}
map_fn!(overflow_mode(value: StyloOverflow) -> OverflowMode; StyloOverflow::Visible => OverflowMode::Visible, StyloOverflow::Hidden => OverflowMode::Hidden, StyloOverflow::Clip => OverflowMode::Clip, StyloOverflow::Scroll => OverflowMode::Scroll, StyloOverflow::Auto => OverflowMode::Auto);
map_fn!(column_count_of(value: &ColumnCount) -> u16; ColumnCount::Integer(value) => value.0.clamp(1, 1024) as u16, ColumnCount::Auto => 0);
map_fn!(column_length_of(value: &StyloLengthPercentageOrAuto<style::values::generics::NonNegative<style::values::computed::CSSPixelLength>>) -> Option<f32>; StyloLengthPercentageOrAuto::LengthPercentage(value) => Some(value.px().max(0.0)), StyloLengthPercentageOrAuto::Auto => None);
map_fn!(column_fill_of(value: &StyloColumnFill) -> ColumnFill; StyloColumnFill::Auto => ColumnFill::Auto, StyloColumnFill::Balance | StyloColumnFill::BalanceAll => ColumnFill::Balance);
map_fn!(column_wrap_of(value: &StyloColumnWrap) -> ColumnWrap; StyloColumnWrap::Auto => ColumnWrap::Auto, StyloColumnWrap::Nowrap => ColumnWrap::Nowrap, StyloColumnWrap::Wrap => ColumnWrap::Wrap);
map_fn!(column_span_of(value: &StyloColumnSpan) -> ColumnSpan; StyloColumnSpan::All => ColumnSpan::All, StyloColumnSpan::None => ColumnSpan::None);
map_fn!(block_align_of(value: &StyloTextAlign) -> Option<AlignValue>; StyloTextAlign::MozLeft => Some(AlignValue::Left), StyloTextAlign::MozCenter => Some(AlignValue::Center), StyloTextAlign::MozRight => Some(AlignValue::Right), _ => None);
map_fn!(ruby_overhang_of(value: &style::values::computed::RubyOverhang) -> RubyOverhang; style::values::computed::RubyOverhang::Auto => RubyOverhang::Auto, style::values::computed::RubyOverhang::Spaces => RubyOverhang::Spaces, style::values::computed::RubyOverhang::None => RubyOverhang::None);
map_fn!(ruby_align_of(value: &style::values::computed::RubyAlign) -> RubyAlign; style::values::computed::RubyAlign::Start => RubyAlign::Start, style::values::computed::RubyAlign::Center => RubyAlign::Center, style::values::computed::RubyAlign::SpaceBetween => RubyAlign::SpaceBetween, style::values::computed::RubyAlign::SpaceAround => RubyAlign::SpaceAround);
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
map_fn!(grid_track_list(value: &GridTemplateComponent) -> GridTrackList; GridTemplateComponent::None => GridTrackList::default(), GridTemplateComponent::Subgrid(_) => GridTrackList::Subgrid, GridTemplateComponent::TrackList(list) => flatten_track_list(list));
fn track_list(value: &GridTemplateComponent, subgrid_allowed: bool) -> GridTrackList {
    match grid_track_list(value) {
        GridTrackList::Subgrid if !subgrid_allowed => GridTrackList::default(),
        other => other,
    }
}
map_fn!(table_layout(value: StyloTableLayout) -> TableLayoutMode; StyloTableLayout::Auto => TableLayoutMode::Auto, StyloTableLayout::Fixed => TableLayoutMode::Fixed);
map_fn!(border_collapse(value: StyloBorderCollapse) -> BorderCollapse; StyloBorderCollapse::Separate => BorderCollapse::Separate, StyloBorderCollapse::Collapse => BorderCollapse::Collapse);
map_fn!(caption_side(value: StyloCaptionSide) -> CaptionSide; StyloCaptionSide::Top => CaptionSide::Top, StyloCaptionSide::Bottom => CaptionSide::Bottom);

/// The font size after `font-size-adjust` scales it by the first available font's metric ratio.
#[inline(never)]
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

map_fn!(line_height(value: LineHeight, font_size: f32) -> Option<f32>; LineHeight::Normal => None, LineHeight::Number(number) => Some(layout_length((font_size * 64.0).round() / 64.0 * number.0)), LineHeight::Length(length) => Some((clamp_used_length(length.px()) * 64.0).round() / 64.0));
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
        match value {
            TrackListValue::TrackSize(size) => push_track(&mut before, &mut auto, track_size(size)),
            TrackListValue::TrackRepeat(repeat) => match repeat.count {
                RepeatCount::Number(count) => {
                    expand_repeat_count(&repeat.track_sizes, count, &mut before, &mut auto);
                }
                RepeatCount::AutoFill | RepeatCount::AutoFit => {
                    let fit = matches!(repeat.count, RepeatCount::AutoFit);
                    expand_auto_repeat(&repeat.track_sizes, fit, &mut auto);
                }
            },
        }
    }
    if let Some((auto_fit, repeated, after)) = auto {
        return GridTrackList::AutoRepeat {
            auto_fit,
            before: before.into(),
            repeated: repeated.into(),
            after: after.into(),
        };
    }
    GridTrackList::Tracks(before.into())
}

fn expand_repeat_count(
    track_sizes: &[StyloTrackSize<LengthPercentage>],
    count: i32,
    before: &mut Vec<TrackSize>,
    auto: &mut Option<(bool, Vec<TrackSize>, Vec<TrackSize>)>,
) {
    let count = count.clamp(0, MAX_REPEAT_TRACKS as i32) as usize;
    for _ in 0..count {
        for size in track_sizes {
            push_track(before, auto, track_size(size));
        }
    }
}

fn expand_auto_repeat(
    track_sizes: &[StyloTrackSize<LengthPercentage>],
    fit: bool,
    auto: &mut Option<(bool, Vec<TrackSize>, Vec<TrackSize>)>,
) {
    if auto.is_none() {
        let repeated = track_sizes.iter().map(track_size).collect();
        *auto = Some((fit, repeated, Vec::new()));
        return;
    }
    let Some((_, _, after)) = auto.as_mut() else {
        return;
    };
    for size in track_sizes {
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
    for _ in 0..count {
        for names in groups.iter() {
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

fn grid_rare_is_plain(pos: &Position) -> bool {
    matches!(pos.grid_template_columns, GridTemplateComponent::None)
        && matches!(pos.grid_template_rows, GridTemplateComponent::None)
        && matches!(pos.grid_template_areas, GridTemplateAreas::None)
        && pos.grid_auto_columns.0.len() <= 1
        && pos.grid_auto_rows.0.len() <= 1
        && [&pos.grid_auto_columns.0, &pos.grid_auto_rows.0]
            .iter()
            .all(|tracks| {
                tracks.first().map_or(true, |track| {
                    matches!(track, StyloTrackSize::Breadth(TrackBreadth::Auto))
                        || track_size(track) == TrackSize::Auto
                })
            })
        && [
            &pos.grid_column_start,
            &pos.grid_column_end,
            &pos.grid_row_start,
            &pos.grid_row_end,
        ]
        .iter()
        .all(|line| line.is_auto())
}

#[cold]
#[inline(never)]
fn extract_grid_rare(cv: &ComputedValues) -> Option<Box<GridRareStyle>> {
    let box_style = cv.get_box();
    let pos = cv.get_position();
    let subgrid_allowed = !matches!(
        position_kind(box_style.position),
        PositionKind::Absolute | PositionKind::Fixed
    ) && !box_style
        .contain
        .intersects(Contain::LAYOUT | Contain::PAINT)
        && !box_style.get_container_type().is_size_container_type();
    let line_names = |template: &GridTemplateComponent| match template {
        GridTemplateComponent::TrackList(list) => flatten_line_names(list),
        GridTemplateComponent::Subgrid(list) => flatten_subgrid_line_names(list),
        _ => GridLineNameList::default(),
    };
    let mut auto_columns = implicit_tracks(&pos.grid_auto_columns);
    let mut auto_rows = implicit_tracks(&pos.grid_auto_rows);
    let auto_column = auto_columns.first().cloned().unwrap_or(TrackSize::Auto);
    let auto_row = auto_rows.first().cloned().unwrap_or(TrackSize::Auto);
    // One implicit track is `auto_column` or `auto_row`; the lists are for repeating patterns.
    for tracks in [&mut auto_columns, &mut auto_rows] {
        if tracks.len() <= 1 {
            tracks.clear();
        }
    }
    let mut grid = GridRareStyle {
        template_columns: track_list(&pos.grid_template_columns, subgrid_allowed),
        template_rows: track_list(&pos.grid_template_rows, subgrid_allowed),
        auto_column,
        auto_row,
        column_line: (
            grid_line(&pos.grid_column_start),
            grid_line(&pos.grid_column_end),
        ),
        row_line: (grid_line(&pos.grid_row_start), grid_line(&pos.grid_row_end)),
        col_names: line_names(&pos.grid_template_columns),
        row_names: line_names(&pos.grid_template_rows),
        auto_columns,
        auto_rows,
        col_start: named_line(&pos.grid_column_start),
        col_end: named_line(&pos.grid_column_end),
        row_start: named_line(&pos.grid_row_start),
        row_end: named_line(&pos.grid_row_end),
        ..GridRareStyle::default()
    };
    if let GridTemplateAreas::Areas(template) = &pos.grid_template_areas {
        let extent = |tracks: usize| u16::try_from(tracks).unwrap_or(u16::MAX);
        grid.area_extent = (
            u16::try_from(template.0.width).unwrap_or(u16::MAX),
            extent(template.0.strings.len()),
        );
        let areas = template.0.areas.iter().map(|area| GridArea {
            name: area.name.to_string(),
            col_start: area.columns.start,
            col_end: area.columns.end,
            row_start: area.rows.start,
            row_end: area.rows.end,
        });
        grid.areas = areas.collect();
    }
    let unnamed_default = GridRareStyle {
        col_names: grid.col_names.clone(),
        row_names: grid.row_names.clone(),
        ..GridRareStyle::default()
    };
    let has_names = line_names_present(&grid.col_names) || line_names_present(&grid.row_names);
    if !has_names && grid == unnamed_default {
        return None;
    }
    Some(Box::new(grid))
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
