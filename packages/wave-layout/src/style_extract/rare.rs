// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rare box style fields and style interning.
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, OnceLock};

use rustc_hash::FxHashMap;

use super::anchor::AnchorRare;
use super::box_style::BoxStyle;
use super::content::ContentPiece;
use super::enums::{
    AlignValue, BorderCollapse, BreakValue, CaptionSide, ColumnFill, ColumnSpan, ColumnWrap,
    FlexDirection, FlexWrap, IndentedLines, ListStyleType, RubyAlign, RubyOverhang,
    TableLayoutMode, TextAlign, TextBox,
};
use super::font::{font_data_hash, FontFamilies, FontStyleData};
use super::grid::GridRareStyle;
use super::hash::StyleHash;
use super::length::{LengthPct, LengthPctAuto};
use super::transform::DeferredSlot;
use crate::context::KeyHasher;

/// Rare style fields that most boxes with a rare style never set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColdRare {
    pub content_text: Option<String>,
    pub content_pieces: Box<[ContentPiece]>,
    pub content_none: bool,
    pub content_image: bool,
    pub align_self_unsafe: bool,
    pub justify_self_unsafe: bool,
    pub safe_align_items: bool,
    pub safe_align_self: bool,
    pub safe_align_content: bool,
    pub safe_justify_content: bool,
    pub safe_justify_items: bool,
    pub safe_justify_self: bool,
    pub will_change_cb: bool,
    pub will_change_stacking: bool,
    pub column_fill: ColumnFill,
    pub column_wrap: ColumnWrap,
    pub column_span: ColumnSpan,
    pub text_overflow_ellipsis: bool,
    pub clone_decoration: bool,
    pub contain_intrinsic_width: Option<f32>,
    pub contain_intrinsic_height: Option<f32>,
    pub contain_intrinsic_width_auto: bool,
    pub contain_intrinsic_height_auto: bool,
    pub keeps_auto_min: [bool; 2],
    pub hides_baselines: bool,
}

fn default_cold_rare() -> &'static ColdRare {
    static DEFAULT: OnceLock<ColdRare> = OnceLock::new();
    DEFAULT.get_or_init(ColdRare::default)
}

#[inline(never)]
pub(super) fn shared_cold(cold: ColdRare) -> Option<Box<ColdRare>> {
    if &cold == default_cold_rare() {
        None
    } else {
        Some(Box::new(cold))
    }
}

macro_rules! rare_style_fields {
    ($( $(#[$meta:meta])* $tag:ident $name:ident $(, $set:ident)?: $ty:ty = $default:expr ),*
     $(,)?) => {
        /// Cold style fields stored out of line so [`BoxStyle`] stays compact and cheap to clone.
        #[derive(Clone, Debug, PartialEq)]
        pub struct RareBoxStyle {
            $( $(#[$meta])* pub $name: $ty, )*
            /// Transform waiting on the used box size, owned and reclaimed with this style.
            pub deferred_transform: DeferredSlot,
        }
        impl Default for RareBoxStyle {
            fn default() -> Self {
                Self { $($name: $default,)* deferred_transform: DeferredSlot(None) }
            }
        }
        impl Hash for RareBoxStyle {
            fn hash<H: Hasher>(&self, state: &mut H) {
                $( self.$name.style_hash(state); )*
                self.deferred_transform.style_hash(state);
            }
        }
        impl BoxStyle {
            $( rare_style_fields!(@method $tag $name $(, $set)?: $ty = $default); )*
            /// Drop the rare fields that inline text does not inherit, keeping the inherited ones.
            pub fn keep_inherited_rare(&mut self) {
                let Some(rare) = self.rare.as_deref() else { return; };
                let mut kept = RareBoxStyle::default();
                $( rare_style_fields!(@keep $tag $name, kept, rare); )*
                self.rare = kept.into_shared();
            }
        }
    };
    (@method plain $name:ident: $ty:ty = $default:expr) => {};
    (@method $tag:ident $name:ident, $set:ident: $ty:ty = $default:expr) => {
        #[inline] pub fn $name(&self) -> $ty { self.rare.as_ref().map_or($default, |r| r.$name) }
        /// Store the field only when it changes, so its default leaves `rare` unallocated.
        #[inline]
        pub fn $set(&mut self, value: $ty) {
            if self.$name() != value {
                self.rare_mut().$name = value;
            }
        }
    };
    (@keep inherit $name:ident, $kept:ident, $rare:ident) => {
        $kept.$name = $rare.$name;
    };
    (@keep $tag:ident $name:ident, $kept:ident, $rare:ident) => {};
}

rare_style_fields! {
    plain transform: Option<[f32; 6]> = None,
    plain transform_origin_pct: [f32; 2] = [0.5, 0.5],
    plain align_content_unsafe: bool = false,
    plain clips_paint_contain: bool = false,
    plain aspect_ratio_auto: bool = false,
    plain grid: Option<Box<GridRareStyle>> = None,
    plain column_count: u16 = 0,
    plain column_width: Option<f32> = None,
    plain column_height: Option<f32> = None,
    /// How `<center>` and the `align` attributes align the block-level children: `Left`, `Center`
    /// or `Right`.
    plain block_align: Option<AlignValue> = None,
    plain anchor: Option<Box<AnchorRare>> = None,
    plain cold: Option<Box<ColdRare>> = None,
    accessor padding, set_padding: [LengthPct; 4] = [LengthPct::Px(0.0); 4],
    accessor inset, set_inset: [LengthPctAuto; 4] = [LengthPctAuto::Auto; 4],
    accessor min_width, set_min_width: LengthPctAuto = LengthPctAuto::Auto,
    accessor min_height, set_min_height: LengthPctAuto = LengthPctAuto::Auto,
    accessor max_width, set_max_width: LengthPctAuto = LengthPctAuto::Auto,
    accessor max_height, set_max_height: LengthPctAuto = LengthPctAuto::Auto,
    accessor aspect_ratio, set_aspect_ratio: Option<f32> = None,
    accessor z_index, set_z_index: Option<i32> = None,
    accessor opacity, set_opacity: f32 = 1.0,
    accessor order, set_order: i32 = 0,
    accessor flex_direction, set_flex_direction: FlexDirection = FlexDirection::Row,
    accessor flex_wrap, set_flex_wrap: FlexWrap = FlexWrap::NoWrap,
    accessor flex_grow, set_flex_grow: f32 = 0.0,
    accessor flex_shrink, set_flex_shrink: f32 = 1.0,
    accessor flex_basis, set_flex_basis: LengthPctAuto = LengthPctAuto::Auto,
    accessor align_items, set_align_items: AlignValue = AlignValue::Normal,
    accessor align_self, set_align_self: AlignValue = AlignValue::Auto,
    accessor align_content, set_align_content: AlignValue = AlignValue::Normal,
    accessor justify_content, set_justify_content: AlignValue = AlignValue::Normal,
    accessor justify_items, set_justify_items: AlignValue = AlignValue::Normal,
    accessor justify_self, set_justify_self: AlignValue = AlignValue::Auto,
    accessor row_gap, set_row_gap: LengthPct = LengthPct::Px(0.0),
    accessor column_gap, set_column_gap: LengthPct = LengthPct::Px(0.0),
    accessor table_layout, set_table_layout: TableLayoutMode = TableLayoutMode::Auto,
    inherit border_collapse, set_border_collapse: BorderCollapse = BorderCollapse::Separate,
    inherit border_spacing, set_border_spacing: (f32, f32) = (0.0, 0.0),
    inherit caption_side, set_caption_side: CaptionSide = CaptionSide::Top,
    inherit font_stretch, set_font_stretch: f32 = 100.0,
    inherit text_align_last, set_text_align_last: Option<TextAlign> = None,
    inherit text_indent, set_text_indent: LengthPct = LengthPct::Px(0.0),
    inherit indented_lines, set_indented_lines: IndentedLines = IndentedLines::First,
    inherit orphans, set_orphans: u8 = 2,
    inherit widows, set_widows: u8 = 2,
    inherit tab_size, set_tab_size: f32 = 8.0,
    inherit letter_spacing, set_letter_spacing: f32 = 0.0,
    inherit word_spacing, set_word_spacing: f32 = 0.0,
    inherit list_style_type, set_list_style_type: ListStyleType = ListStyleType::Disc,
    inherit ruby_align, set_ruby_align: RubyAlign = RubyAlign::SpaceAround,
    inherit ruby_overhang, set_ruby_overhang: RubyOverhang = RubyOverhang::Auto,
    accessor line_clamp, set_line_clamp: Option<NonZeroU32> = None,
    inherit text_box, set_text_box: TextBox = TextBox::default(),
    accessor break_before, set_break_before: BreakValue = BreakValue::Auto,
    accessor break_after, set_break_after: BreakValue = BreakValue::Auto,
    accessor break_inside, set_break_inside: BreakValue = BreakValue::Auto,
}

/// Deduplicates the rare fields and font lists of one document's styles, so equal values share
/// one allocation. It holds strong references and never outlives the table that owns it.
#[derive(Debug, Default)]
pub struct StyleInterner {
    rare: FxHashMap<u64, Arc<RareBoxStyle>>,
    fonts: FxHashMap<u64, Arc<FontStyleData>>,
}

impl StyleInterner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop the table's own references and capacity. Shared values that styles still hold stay
    /// alive.
    pub fn clear(&mut self) {
        self.rare = FxHashMap::default();
        self.fonts = FxHashMap::default();
    }

    /// Share the rare fields and font list of `style` with the styles already taken in.
    pub fn adopt(&mut self, style: &mut BoxStyle) {
        style.rare = self.adopt_rare(style.rare.take());
        style.font_families = self.adopt_fonts(std::mem::take(&mut style.font_families));
    }

    fn adopt_rare(&mut self, rare: Option<Arc<RareBoxStyle>>) -> Option<Arc<RareBoxStyle>> {
        let rare = rare?;
        // A transform that waits on layout is owned by its rare style.
        if has_deferred_transform(&rare) {
            return Some(rare);
        }
        let mut hasher = KeyHasher::new();
        rare.as_ref().style_hash(&mut hasher);
        let hash = hasher.finish();
        if let Some(shared) = self.rare.get(&hash) {
            if **shared == *rare {
                return Some(shared.clone());
            }
        }
        self.rare.entry(hash).or_insert_with(|| rare.clone());
        Some(rare)
    }

    fn adopt_fonts(&mut self, families: FontFamilies) -> FontFamilies {
        let Some(data) = families.0 else {
            return families;
        };
        let hash = font_data_hash(&data.families, data.variant_caps, &data.feature_settings);
        if let Some(shared) = self.fonts.get(&hash) {
            if shared.matches(&data.families, data.variant_caps, &data.feature_settings) {
                return FontFamilies(Some(shared.clone()));
            }
        }
        self.fonts.entry(hash).or_insert_with(|| data.clone());
        FontFamilies(Some(data))
    }
}

fn has_deferred_transform(rare: &Arc<RareBoxStyle>) -> bool {
    rare.deferred_transform.0.is_some()
}

impl RareBoxStyle {
    #[inline(never)]
    pub(crate) fn into_shared(self) -> Option<Arc<Self>> {
        if self == Self::default() {
            None
        } else {
            Some(Arc::new(self))
        }
    }

    pub(crate) fn normalize_cold(&mut self) {
        if self
            .cold
            .as_deref()
            .is_some_and(|cold| cold == default_cold_rare())
        {
            self.cold = None;
        }
    }
}

impl Deref for RareBoxStyle {
    type Target = ColdRare;

    fn deref(&self) -> &ColdRare {
        self.cold.as_deref().unwrap_or(default_cold_rare())
    }
}

impl DerefMut for RareBoxStyle {
    fn deref_mut(&mut self) -> &mut ColdRare {
        self.cold
            .get_or_insert_with(|| Box::new(ColdRare::default()))
    }
}
