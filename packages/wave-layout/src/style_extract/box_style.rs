// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The layout box style IR and its accessors.
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use wave_text::bidi_segment::{LineBreakStrictnessMode, OverflowWrap, WhiteSpaceMode, WordBreak};
use wave_text::fonts::{FontStyle, GenericFamily};

use super::anchor::AnchorRare;
use super::content::ContentPiece;
use super::enums::{
    containment_applies_to_display, BoxSizing, ClearSide, ColumnFill, ColumnSpan, ColumnWrap,
    DisplayMode, FloatSide, OverflowMode, PositionKind, TextAlign, TextOrientation, TextWrapStyle,
    VerticalAlign,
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
    FLAG_TEXT_TRANSFORM_UPPERCASE, FLAG_VISIBILITY_HIDDEN, INHERITED_FLAGS,
};
use super::font::{FontFamilies, FontVariantCapsMode};
use super::grid::{
    auto_track_size, empty_grid_track_list, GridLine, GridRareStyle, GridTrackList, TrackSize,
};
use super::hash::StyleHash;
use super::length::{margin_nonzero, LengthPctAuto};
use super::rare::RareBoxStyle;
use super::transform::{
    compose_transform_mat4, conjugate_mat4_origin, conjugate_origin_px, mul_matrix, project_mat4,
    TransformState,
};
use crate::context::KeyHasher;
use crate::geometry::{Direction, WritingMode};

macro_rules! box_style_fields {
    ($( $(#[$meta:meta])* $name:ident: $ty:ty = $default:expr ),* $(,)?) => {
        /// Concrete layout style values for one box.
        #[derive(Clone, Debug)]
        pub struct BoxStyle {
            $( $(#[$meta])* pub $name: $ty, )*
            pub rare: Option<Arc<RareBoxStyle>>,
        }
        impl Default for BoxStyle {
            fn default() -> Self {
                Self { $($name: $default,)* rare: None }
            }
        }
        impl PartialEq for BoxStyle {
            fn eq(&self, other: &Self) -> bool {
                $( self.$name == other.$name && )*
                match (&self.rare, &other.rare) {
                    (None, None) => true,
                    (Some(left), Some(right)) => {
                        Arc::ptr_eq(left, right) || left.as_ref() == right.as_ref()
                    }
                    _ => false,
                }
            }
        }
        impl Hash for BoxStyle {
            fn hash<H: Hasher>(&self, state: &mut H) {
                $( self.$name.style_hash(state); )*
                self.rare.style_hash(state);
            }
        }
    };
}

box_style_fields! {
    display: DisplayMode = DisplayMode::Inline,
    position: PositionKind = PositionKind::Static,
    float: FloatSide = FloatSide::None,
    clear: ClearSide = ClearSide::None,
    box_sizing: BoxSizing = BoxSizing::ContentBox,
    writing_mode: WritingMode = WritingMode::HorizontalTb,
    text_orientation: TextOrientation = TextOrientation::Mixed,
    direction: Direction = Direction::Ltr,
    width: LengthPctAuto = LengthPctAuto::Auto,
    height: LengthPctAuto = LengthPctAuto::Auto,
    margin: [LengthPctAuto; 4] = [LengthPctAuto::Px(0.0); 4],
    border: [f32; 4] = [0.0; 4],
    overflow_x: OverflowMode = OverflowMode::Visible,
    overflow_y: OverflowMode = OverflowMode::Visible,
    flags: u32 = FLAG_COLUMN_GAP_NORMAL
        | FLAG_ROW_GAP_NORMAL
        | FLAG_FONT_KERNING
        | FLAG_FONT_LIGATURES,
    font_size: f32 = 16.0,
    line_height: Option<f32> = None,
    font_families: FontFamilies = FontFamilies::default(),
    generic_family: GenericFamily = GenericFamily::Serif,
    font_weight: f32 = 400.0,
    font_style: FontStyle = FontStyle::Normal,
    text_align: TextAlign = TextAlign::Start,
    white_space: WhiteSpaceMode = WhiteSpaceMode::Normal,
    /// How lines are distributed in the block, as `text-wrap-style` asks.
    text_wrap: TextWrapStyle = TextWrapStyle::Auto,
    word_break: WordBreak = WordBreak::Normal,
    overflow_wrap: OverflowWrap = OverflowWrap::Normal,
    line_break: LineBreakStrictnessMode = LineBreakStrictnessMode::Auto,
    vertical_align: VerticalAlign = VerticalAlign::Baseline,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<BoxStyle>() == 156);

macro_rules! flag_methods {
    ($( $(#[$meta:meta])* $name:ident $(: $set:ident)? = $flag:ident ),* $(,)?) => {
        $(
            $(#[$meta])*
            #[inline]
            pub fn $name(&self) -> bool { self.flag($flag) }
            $(
                #[inline]
                pub fn $set(&mut self, value: bool) {
                    self.flags = if value { self.flags | $flag } else { self.flags & !$flag };
                }
            )?
        )*
    };
}

macro_rules! rare_flags {
    ($( $(#[$meta:meta])* $name:ident = $field:ident ),* $(,)?) => {
        $(
            $(#[$meta])*
            #[inline]
            pub fn $name(&self) -> bool { self.rare.as_ref().is_some_and(|rare| rare.$field) }
        )*
    };
}

impl BoxStyle {
    flag_methods! {
        visibility_hidden: set_visibility_hidden = FLAG_VISIBILITY_HIDDEN,
        pointer_events_none: set_pointer_events_none = FLAG_POINTER_EVENTS_NONE,
        font_kerning: set_font_kerning = FLAG_FONT_KERNING,
        font_ligatures: set_font_ligatures = FLAG_FONT_LIGATURES,
        hyphens_none: set_hyphens_none = FLAG_HYPHENS_NONE,
        tab_size_is_length: set_tab_size_is_length = FLAG_TAB_SIZE_IS_LENGTH,
        list_style_inside: set_list_style_inside = FLAG_LIST_STYLE_INSIDE,
        ruby_under: set_ruby_under = FLAG_RUBY_UNDER,
        grid_auto_flow_column: set_grid_auto_flow_column = FLAG_GRID_AUTO_FLOW_COLUMN,
        grid_auto_flow_dense: set_grid_auto_flow_dense = FLAG_GRID_AUTO_FLOW_DENSE,
        /// Whether the element has any transform, translate, rotate, or scale.
        has_transform = FLAG_HAS_TRANSFORM,
        /// Whether the element has a backdrop-filter.
        has_backdrop_filter = FLAG_HAS_BACKDROP_FILTER,
        /// Whether the element has a filter.
        has_filter = FLAG_HAS_FILTER,
        /// Whether the element has isolation: isolate.
        has_isolation = FLAG_HAS_ISOLATION,
        /// Whether the element has a non-normal mix-blend-mode.
        has_mix_blend_mode = FLAG_HAS_MIX_BLEND_MODE,
        /// Whether the element has a clip-path.
        has_clip_path = FLAG_HAS_CLIP_PATH,
        /// Whether the element has a mask image.
        has_mask = FLAG_HAS_MASK,
        /// Whether the element has a perspective.
        has_perspective = FLAG_HAS_PERSPECTIVE,
        /// Whether layout/paint containment creates a stacking context and CB.
        has_contain_cb = FLAG_HAS_CONTAIN_CB,
        /// Whether this box is a size container for container queries.
        is_size_container = FLAG_IS_SIZE_CONTAINER,
        /// Whether size containment makes auto block size ignore the box's contents.
        has_size_containment = FLAG_HAS_SIZE_CONTAINMENT,
        /// Whether inline-size containment makes the intrinsic inline size ignore the contents.
        has_inline_size_containment = FLAG_HAS_INLINE_SIZE_CONTAINMENT,
        /// Whether the box skips painting and hit testing its contents.
        skips_contents = FLAG_SKIPS_CONTENTS,
        /// Whether this box is an inline-level list item.
        is_inline_list_item = FLAG_INLINE_LIST_ITEM,
        /// Whether the element's original display was inline-level before blockification.
        original_inline_level = FLAG_ORIGINAL_INLINE_LEVEL,
        /// Whether `text-transform` requests uppercase mapping.
        text_transform_uppercase = FLAG_TEXT_TRANSFORM_UPPERCASE,
        /// Whether `text-transform` requests lowercase mapping.
        text_transform_lowercase = FLAG_TEXT_TRANSFORM_LOWERCASE,
        /// Whether `text-transform` requests titlecase per word.
        text_transform_capitalize = FLAG_TEXT_TRANSFORM_CAPITALIZE,
        /// Whether `column-gap` is the `normal` keyword.
        column_gap_normal = FLAG_COLUMN_GAP_NORMAL,
        /// Whether `row-gap` is the `normal` keyword.
        row_gap_normal = FLAG_ROW_GAP_NORMAL,
    }

    #[inline]
    pub fn grid_template_columns(&self) -> &GridTrackList {
        match self.grid_rare() {
            Some(grid) => &grid.template_columns,
            None => empty_grid_track_list(),
        }
    }

    #[inline]
    pub fn grid_template_rows(&self) -> &GridTrackList {
        match self.grid_rare() {
            Some(grid) => &grid.template_rows,
            None => empty_grid_track_list(),
        }
    }

    #[inline]
    pub fn grid_auto_columns(&self) -> &TrackSize {
        match self.grid_rare() {
            Some(grid) => &grid.auto_column,
            None => auto_track_size(),
        }
    }

    #[inline]
    pub fn grid_auto_rows(&self) -> &TrackSize {
        match self.grid_rare() {
            Some(grid) => &grid.auto_row,
            None => auto_track_size(),
        }
    }

    #[inline]
    pub fn grid_column(&self) -> (GridLine, GridLine) {
        self.grid_rare()
            .map_or((GridLine::Auto, GridLine::Auto), |grid| grid.column_line)
    }

    #[inline]
    pub fn grid_row(&self) -> (GridLine, GridLine) {
        self.grid_rare()
            .map_or((GridLine::Auto, GridLine::Auto), |grid| grid.row_line)
    }

    #[inline]
    pub fn rare_mut(&mut self) -> &mut RareBoxStyle {
        let rare = self
            .rare
            .get_or_insert_with(|| Arc::new(RareBoxStyle::default()));
        Arc::make_mut(rare)
    }

    pub fn set_rare(&mut self, fill: impl FnOnce(&mut RareBoxStyle)) {
        let mut rare = self.rare.as_deref().cloned().unwrap_or_default();
        fill(&mut rare);
        rare.normalize_cold();
        if self.rare.as_deref() == Some(&rare) {
            return;
        }
        self.rare = rare.into_shared();
    }

    pub fn with_rare_field(mut self, fill: impl FnOnce(&mut RareBoxStyle)) -> Self {
        self.set_rare(fill);
        self
    }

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
        let (slant, degrees) = match self.font_style {
            FontStyle::Normal => (0u64, 0.0f32),
            FontStyle::Italic => (1, 0.0),
            FontStyle::Oblique(degrees) => (2, degrees),
        };
        let mut key =
            0xcbf2_9ce4_8422_2325u64 ^ (slant | u64::from(self.generic_family as u8) << 8);
        for word in [
            u64::from(degrees.to_bits()),
            u64::from(self.font_weight.to_bits()),
            u64::from(self.font_stretch().to_bits()),
            self.font_families.families_hash(),
        ] {
            key = (key ^ word).wrapping_mul(0x0000_0100_0000_01b3);
        }
        key
    }

    rare_flags! {
        /// Whether will-change hints at a fixed-position containing block.
        has_will_change_cb = will_change_cb,
        /// Whether will-change hints at a fixed-position containing block.
        has_will_change_fixed_cb = will_change_cb,
        /// Whether will-change hints at a stacking context.
        has_will_change_stacking = will_change_stacking,
        /// Whether paint containment clips this box's overflow.
        clips_paint_contain = clips_paint_contain,
        /// Whether `aspect-ratio` included the `auto` keyword with a ratio.
        aspect_ratio_auto = aspect_ratio_auto,
        /// Whether every line fragment of the inline box gets its own inline edges.
        clones_decoration = clone_decoration,
        /// Whether `content` was explicitly set to `none`.
        content_none = content_none,
        /// Whether `content` is one generated image, which replaces the element's children.
        content_image = content_image,
        /// Whether a clipped single-line block truncates with an ellipsis.
        text_overflow_ellipsis = text_overflow_ellipsis,
        /// Whether `align-items` specified the `safe` overflow keyword.
        align_items_safe = safe_align_items,
        /// Whether `align-self` specified the `safe` overflow keyword.
        align_self_safe = safe_align_self,
        /// Whether `align-content` specified the `safe` overflow keyword.
        align_content_safe = safe_align_content,
        /// Whether `align-content` specified the `unsafe` overflow keyword.
        align_content_unsafe = align_content_unsafe,
        /// Whether `align-self` specified the `unsafe` overflow keyword.
        align_self_unsafe = align_self_unsafe,
        /// Whether `justify-self` specified the `unsafe` overflow keyword.
        justify_self_unsafe = justify_self_unsafe,
        /// Whether `justify-content` specified the `safe` overflow keyword.
        justify_content_safe = safe_justify_content,
        /// Whether `justify-items` specified the `safe` overflow keyword.
        justify_items_safe = safe_justify_items,
        /// Whether `justify-self` specified the `safe` overflow keyword.
        justify_self_safe = safe_justify_self,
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

    /// Requested `column-count`, or zero for `auto`.
    #[inline]
    pub fn column_count(&self) -> u16 {
        self.rare.as_ref().map_or(0, |rare| rare.column_count)
    }

    pub(crate) fn set_keeps_auto_min(&mut self, axes: [bool; 2]) {
        let mut rare = self.rare.as_deref().cloned().unwrap_or_default();
        rare.transform_origin_pct = self.transform_origin_pct();
        rare.keeps_auto_min = axes;
        rare.normalize_cold();
        self.rare = Some(Arc::new(rare));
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

    fn deferred_state<T>(&self, read: impl FnOnce(&TransformState) -> T) -> Option<T> {
        let rare = self.rare.as_ref()?;
        rare.deferred_transform.0.as_deref().map(read)
    }

    /// CSS transform matrix, if the element has one.
    #[inline]
    pub fn transform(&self) -> Option<[f32; 6]> {
        let rare = self.rare.as_ref()?;
        if let Some(resolved) = self.deferred_state(|state| state.resolved.get()) {
            return resolved;
        }
        rare.transform
    }

    /// Full transform matrix, when it has a perspective row.
    #[inline]
    pub fn transform_perspective(&self) -> Option<[f32; 16]> {
        self.deferred_state(|state| state.resolved_perspective.get())?
    }

    /// Transform origin as fractions of the border box.
    #[inline]
    pub fn transform_origin_pct(&self) -> [f32; 2] {
        if let Some(origin) = self.deferred_state(|state| state.origin_pct.get()) {
            return origin;
        }
        self.rare
            .as_ref()
            .map_or([0.5, 0.5], |rare| rare.transform_origin_pct)
    }

    /// Resolve a deferred transform against the used border-box size.
    pub fn resolve_deferred_transform(&self, width: f32, height: f32) {
        let Some(rare) = &self.rare else {
            return;
        };
        let Some(state) = rare.deferred_transform.0.as_deref() else {
            return;
        };
        {
            let deferred = &state.deferred;
            let Some((matrix, is_3d)) =
                compose_transform_mat4(&deferred.ops, (Some(width), Some(height)))
            else {
                state.resolved.set(None);
                state.resolved_perspective.set(None);
                return;
            };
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
                    if is_3d {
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
        }
    }

    /// Concatenated string content of a `content` property.
    #[inline]
    pub fn content_text(&self) -> Option<&str> {
        let rare = self.rare.as_ref()?;
        match rare.content_pieces.as_ref() {
            [ContentPiece::String(text)] => Some(text.as_str()),
            _ => rare.content_text.as_deref(),
        }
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
        let opacity = new.opacity();
        if style.opacity() != opacity {
            style.set_rare(|rare| rare.opacity = opacity);
        }
        style.flags = (self.flags & !FLAG_HAS_INLINE_EDGES) | (new.flags & FLAG_HAS_INLINE_EDGES);
        style
    }

    /// Canonical stacking-context predicate shared by every formatting context.
    #[inline]
    pub fn creates_stacking_context(&self, is_flex_or_grid_item: bool) -> bool {
        let z_index_creates = self.z_index().is_some()
            && (self.position != PositionKind::Static || is_flex_or_grid_item);
        z_index_creates
            || matches!(self.position, PositionKind::Fixed | PositionKind::Sticky)
            || self.opacity() < 1.0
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

    /// Fast deterministic 64-bit hash of every field that affects layout. Every field that
    /// lives in rare is hashed there, so the common style with no rare fields stays small.
    pub fn hash64(&self) -> u64 {
        let mut h = KeyHasher::new();
        h.write_u64(u64::from_le_bytes([
            self.display as u8,
            self.position as u8,
            self.float as u8,
            self.clear as u8,
            self.box_sizing as u8,
            self.writing_mode as u8,
            self.text_orientation as u8,
            self.direction as u8,
        ]));
        h.write_u64(u64::from_le_bytes([
            self.overflow_x as u8,
            self.overflow_y as u8,
            self.text_align as u8,
            self.white_space as u8,
            self.text_wrap as u8,
            self.word_break as u8,
            self.overflow_wrap as u8,
            self.line_break as u8,
        ]));
        h.write_u64(u64::from(self.flags) | (u64::from(self.generic_family as u8) << 32));
        self.width.style_hash(&mut h);
        self.height.style_hash(&mut h);
        self.margin.style_hash(&mut h);
        self.border.style_hash(&mut h);
        self.font_size.style_hash(&mut h);
        self.line_height.style_hash(&mut h);
        self.font_weight.style_hash(&mut h);
        self.font_style.style_hash(&mut h);
        self.font_families.style_hash(&mut h);
        self.vertical_align.style_hash(&mut h);
        self.rare.style_hash(&mut h);
        h.finish()
    }

    /// Style of the anonymous flex or grid container for the content of a fieldset: how it
    /// arranges its items comes from the fieldset, everything else is initial or inherited.
    pub fn for_fieldset_content(fieldset: &Self) -> Self {
        const CONTAINER_FLAGS: u32 = FLAG_COLUMN_GAP_NORMAL
            | FLAG_ROW_GAP_NORMAL
            | FLAG_GRID_AUTO_FLOW_COLUMN
            | FLAG_GRID_AUTO_FLOW_DENSE;
        let display = match fieldset.display {
            DisplayMode::InlineFlex => DisplayMode::Flex,
            DisplayMode::InlineGrid => DisplayMode::Grid,
            display => display,
        };
        let mut style = Self::inherited_for_anonymous(fieldset, display);
        style.flags |= fieldset.flags & CONTAINER_FLAGS;
        let source = fieldset.rare.as_deref();
        style.set_rare(|rare| {
            rare.flex_direction = fieldset.flex_direction();
            rare.flex_wrap = fieldset.flex_wrap();
            rare.align_items = fieldset.align_items();
            rare.align_content = fieldset.align_content();
            rare.justify_content = fieldset.justify_content();
            rare.justify_items = fieldset.justify_items();
            rare.row_gap = fieldset.row_gap();
            rare.column_gap = fieldset.column_gap();
            rare.grid = fieldset.grid_rare().cloned().map(Box::new);
            if let Some(source) = source {
                rare.align_content_unsafe = source.align_content_unsafe;
                rare.safe_align_items = source.safe_align_items;
                rare.safe_align_self = source.safe_align_self;
                rare.safe_align_content = source.safe_align_content;
                rare.safe_justify_content = source.safe_justify_content;
                rare.safe_justify_items = source.safe_justify_items;
                rare.safe_justify_self = source.safe_justify_self;
            }
        });
        style
    }

    /// Build an anonymous box style inheriting only CSS inherited properties.
    pub fn inherited_for_anonymous(parent: &BoxStyle, display: DisplayMode) -> Self {
        let mut style = Self {
            display,
            font_size: parent.font_size,
            line_height: parent.line_height,
            font_families: parent.font_families.clone(),
            generic_family: parent.generic_family,
            font_weight: parent.font_weight,
            font_style: parent.font_style,
            text_align: parent.text_align,
            white_space: parent.white_space,
            text_wrap: parent.text_wrap,
            word_break: parent.word_break,
            overflow_wrap: parent.overflow_wrap,
            line_break: parent.line_break,
            direction: parent.direction,
            writing_mode: parent.writing_mode,
            text_orientation: parent.text_orientation,
            flags: parent.flags & INHERITED_FLAGS,
            ..BoxStyle::default()
        };
        style.set_rare(|rare| {
            rare.font_stretch = parent.font_stretch();
            rare.text_align_last = parent.text_align_last();
            rare.text_indent = parent.text_indent();
            rare.indented_lines = parent.indented_lines();
            rare.orphans = parent.orphans();
            rare.widows = parent.widows();
            rare.tab_size = parent.tab_size();
            rare.letter_spacing = parent.letter_spacing();
            rare.word_spacing = parent.word_spacing();
            rare.list_style_type = parent.list_style_type();
            rare.ruby_align = parent.ruby_align();
            rare.ruby_overhang = parent.ruby_overhang();
            rare.text_box = parent.text_box().without_trim();
        });
        style
    }
}
