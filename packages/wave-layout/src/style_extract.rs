// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Concrete CSS layout style extraction from Stylo computed values.

mod anchor;
mod box_style;
mod calc;
mod content;
mod enums;
mod flags;
mod font;
mod grid;
mod hash;
mod length;
mod rare;
mod stylo;
mod transform;

pub use wave_text::bidi_segment::{LineBreakStrictnessMode, OverflowWrap, WordBreak};

pub use anchor::{
    AnchorArea, AnchorFn, AnchorFnKind, AnchorRare, AnchorSide, AnchorSizeKind, AreaTrack,
};
pub use box_style::BoxStyle;
pub(crate) use calc::{calc_size_from_parts, calc_tree_length_pct, fitted_length_pct, CalcStore};
pub use content::ContentPiece;
pub(crate) use content::content_join_text;
pub use enums::{
    AlignValue, BorderCollapse, BoxSizing, BreakValue, CaptionSide, ClearSide, ColumnFill,
    ColumnSpan, ColumnWrap, DisplayMode, FlexDirection, FlexWrap, FloatSide, IndentedLines,
    ListStyleType, OverflowMode, OverEdge, PositionKind, RubyAlign, RubyOverhang, TableLayoutMode,
    TextAlign, TextOrientation, TextWrapStyle, TextBox, UnderEdge, VerticalAlign,
};
pub(crate) use enums::containment_applies_to_display;
pub use flags::{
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
pub use font::{used_font_size, FontFamilies, FontFamilyEntry, FontVariantCapsMode};
pub use grid::{
    GridArea, GridLine, GridLineNameList, GridRareStyle, GridTrackList, NamedGridLine, TrackSize,
};
pub use hash::HashF32;
pub(crate) use length::{
    clamp_used_length, layout_length, length_pct_nonzero, margin_nonzero, percent_of,
};
pub use length::{CalcSizeBasis, LengthPct, LengthPctAuto};
pub use rare::{ColdRare, RareBoxStyle, StyleInterner};
pub use stylo::{extract_box_style, is_display_none, paints_own_box};
pub(crate) use stylo::{
    clear_extract_cache, counter_style_ref, is_filtered_inline, is_relative_inline,
    text_white_space,
};
pub(crate) use transform::{apply_transform, mul_mat4, translate_mat4};
pub use transform::{
    compose_transform_mat4, DeferredSlot, DeferredTransform, Mat4, TransformOp, TransformOpKind,
};

#[cfg(test)]
use calc::{intern_calc, intern_calc_size, MAX_INTERNED_CALCS};
#[cfg(test)]
use length::CalcSizeData;
#[cfg(test)]
use stylo::{style_key, StyleKey};
#[cfg(test)]
use stylo::EXTRACTIONS;

#[cfg(test)]
mod tests;
