// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a restyle can change on screen, from comparing two Sand computed styles.

use std::cell::RefCell;

use sand::computed::{
    ComputedBox, StyleId, StylePool, FLAG_COLOR_SCHEME_MASK, FLAG_FONT_KEYWORD_MASK,
    FLAG_WS_COLLAPSE_MASK, FLAG_WS_NOWRAP,
};
use sand::properties::{lookup_property, property_meta, PropertyId, ValueGrammar};

/// What a restyle can change on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StyleChange {
    None,
    Paint,
    Ink,
    Layout,
}

/// Which structs differ, for what else asks about them. Comparing them again would cost more than
/// all the rest of what is done for an element that only inherits another color.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChangedStructs {
    /// One with values that boxes hold and a repaint can change.
    pub box_values: bool,
    /// One that can make a stacking context, or reach what is placed outside of the box.
    pub effects: bool,
}

impl ChangedStructs {
    /// Notes that the struct read by `getter` differs.
    #[inline(always)]
    pub fn note(&mut self, getter: &str) {
        let effects = matches!(
            getter,
            "get_box" | "get_effects" | "get_position" | "get_svg"
        );
        self.effects |= effects;
        self.box_values |= effects
            || matches!(
                getter,
                "get_inherited_box" | "get_inherited_ui" | "get_text"
            );
    }
}

/// What one style struct contributes to a restyle, after its shared `Arc` check.
#[derive(Clone, Copy, PartialEq)]
pub enum StructDiff {
    Same,
    Paint,
    Ink,
    Layout,
}

type Restyle = (StyleChange, ChangedStructs);

/// Whether any `Ext` longhand starting with one of `prefixes` differs.
fn same_ext_prefix(p: &StylePool, old: &ComputedBox, new: &ComputedBox, prefixes: &[&str]) -> bool {
    if old.ext == new.ext {
        return true;
    }
    let hit = |prop: PropertyId| {
        let name = property_meta(prop).name();
        prefixes.iter().any(|prefix| name.starts_with(prefix))
    };
    let (old_rows, new_rows) = (&p.ext_style(old.ext).0, &p.ext_style(new.ext).0);
    old_rows
        .iter()
        .all(|(prop, value)| !hit(*prop) || p.ext_value(new.ext, *prop) == Some(value))
        && new_rows
            .iter()
            .all(|(prop, _)| !hit(*prop) || p.ext_value(old.ext, *prop).is_some())
}

/// Whether any listed `Ext` longhand differs; other grammars are checked by the caller.
fn same_ext(p: &StylePool, old: &ComputedBox, new: &ComputedBox, fields: &[&'static str]) -> bool {
    if old.ext == new.ext || fields.is_empty() {
        return true;
    }
    fields.iter().all(|field| {
        let Some(id) = field_property(field) else {
            return true;
        };
        property_meta(id).grammar != ValueGrammar::Ext
            || p.ext_value(old.ext, id) == p.ext_value(new.ext, id)
    })
}

macro_rules! classified_longhands {
    ($($getter:ident => $diff:ident:
        same |$old:ident, $new:ident, $pool:ident| { $($same_expr:tt)* }
        layout [$($layout:ident)*], overflow [$($overflow:ident)*];)*) => {
        /// What a restyle from `o` to `n` can change on screen.
        pub fn classify_style_change(p: &StylePool, o: StyleId, n: StyleId) -> StyleChange {
            compare_styles(p, o, n).0
        }

        /// The structs are only complete if the change is not one of layout.
        pub fn compare_styles(p: &StylePool, o: StyleId, n: StyleId) -> Restyle {
            if o == n {
                return (StyleChange::None, ChangedStructs::default());
            }
            classify(p, o, n)
        }

        fn classify(p: &StylePool, o: StyleId, n: StyleId) -> Restyle {
            let (old_box, new_box) = (p.get(o), p.get(n));
            let (mut change, mut structs) = (StyleChange::None, ChangedStructs::default());
            $({
                #[allow(unused_variables)]
                let same = |$old: &ComputedBox, $new: &ComputedBox| -> bool {
                    let ($pool, old, new) = (p, $old, $new);
                    ({ $($same_expr)* })
                        && same_ext(
                            p,
                            old,
                            new,
                            &[$(stringify!($layout),)* $(stringify!($overflow),)*],
                        )
                };
                if !same(old_box, new_box) {
                    structs.note(stringify!($getter));
                    match $diff(p, o, n, change != StyleChange::Ink) {
                        StructDiff::Layout => return (StyleChange::Layout, structs),
                        StructDiff::Ink => change = StyleChange::Ink,
                        StructDiff::Paint if change == StyleChange::None => {
                            change = StyleChange::Paint;
                        }
                        _ => {}
                    }
                }
            })*
            (change, structs)
        }

        $(
            /// Compares only the listed longhands of one differing style struct.
            #[inline(never)]
            #[allow(unused_variables)]
            fn $diff(p: &StylePool, o: StyleId, n: StyleId, want_ink: bool) -> StructDiff {
                $(if serializes_differently(p, o, n, stringify!($layout)) {
                    return StructDiff::Layout;
                })*
                $(if want_ink && serializes_differently(p, o, n, stringify!($overflow)) {
                    return StructDiff::Ink;
                })*
                StructDiff::Paint
            }
        )*
    };
}

classified_longhands! {
    get_background => diff_background: same |old, new, pool| { old.paint == new.paint && old.ext == new.ext }
        layout [], overflow [];
    get_border => diff_border: same |old, new, pool| { old.border_width == new.border_width && old.paint == new.paint && old.ext == new.ext }
        layout [border_bottom_style border_bottom_width border_left_style border_left_width border_right_style border_right_width border_top_style border_top_width box_decoration_break], overflow [];
    get_box => diff_box: same |old, new, pool| {
        old.display == new.display && old.position == new.position && old.float == new.float && old.clear == new.clear && old.overflow_x == new.overflow_x && old.overflow_y == new.overflow_y
            && old.rare_layout == new.rare_layout && pool.effects(pool.paint(old.paint).effects).transforms == pool.effects(pool.paint(new.paint).effects).transforms
    } layout [_servo_top_layer alignment_baseline baseline_shift baseline_source block_step_align block_step_insert block_step_round block_step_size break_after break_before break_inside clear contain container_type content_visibility display fit_tolerance float line_clamp overflow_x overflow_y position reading_flow reading_order resize scrollbar_gutter shape_image_threshold shape_margin shape_outside will_change zoom], overflow [offset_path perspective perspective_origin rotate scale transform transform_box transform_origin transform_style translate];
    get_column => diff_column: same |old, new, pool| { old.rare_layout == new.rare_layout && old.ext == new.ext }
        layout [column_count column_fill column_height column_rule_width column_span column_width column_wrap], overflow [];
    get_counters => diff_counters: same |old, new, pool| { pool.rare_layout(old.rare_layout).content == pool.rare_layout(new.rare_layout).content && old.ext == new.ext }
        layout [content counter_increment counter_reset counter_set], overflow [];
    get_effects => diff_effects: same |old, new, pool| {
        pool.paint(old.paint).opacity == pool.paint(new.paint).opacity && pool.paint(old.paint).mix_blend_mode == pool.paint(new.paint).mix_blend_mode
            && pool.effects(pool.paint(old.paint).effects).box_shadows == pool.effects(pool.paint(new.paint).effects).box_shadows && pool.effects(pool.paint(old.paint).effects).filters == pool.effects(pool.paint(new.paint).effects).filters
            && same_ext_prefix(pool, old, new, &["isolation"])
    } layout [], overflow [backdrop_filter box_shadow clip filter];
    get_font => diff_font: same |old, new, pool| {
        old.font_family == new.font_family && old.font_size == new.font_size && old.font_weight == new.font_weight && old.font_style == new.font_style && old.line_height == new.line_height && old.generic_family == new.generic_family
            && (old.flags & FLAG_FONT_KEYWORD_MASK) == (new.flags & FLAG_FONT_KEYWORD_MASK) && old.ext == new.ext
    } layout [_moz_min_font_size_ratio _x_lang _x_text_scale font_family font_feature_settings font_kerning font_language_override font_optical_sizing font_palette font_size font_size_adjust font_style font_synthesis_position font_synthesis_small_caps font_synthesis_style font_synthesis_weight font_variant_alternates font_variant_caps font_variant_east_asian font_variant_emoji font_variant_ligatures font_variant_numeric font_variant_position font_variation_settings font_weight font_width line_height math_style], overflow [];
    get_inherited_box => diff_inherited_box: same |old, new, pool| {
        old.direction == new.direction && old.writing_mode == new.writing_mode && old.text_orientation == new.text_orientation && pool.paint(old.paint).visibility == pool.paint(new.paint).visibility && old.rare_layout == new.rare_layout
            && (old.flags & FLAG_COLOR_SCHEME_MASK) == (new.flags & FLAG_COLOR_SCHEME_MASK)
    } layout [direction dominant_baseline image_orientation orphans text_orientation widows writing_mode], overflow [];
    get_inherited_svg => diff_inherited_svg: same |old, new, pool| { old.ext == new.ext }
        layout [marker_end marker_mid marker_start stroke_linecap stroke_linejoin stroke_miterlimit stroke_width text_anchor], overflow [];
    get_inherited_table => diff_inherited_table: same |old, new, pool| { old.rare_layout == new.rare_layout }
        layout [border_collapse border_spacing caption_side], overflow [];
    get_inherited_text => diff_inherited_text: same |old, new, pool| {
        old.text_align == new.text_align && old.white_space == new.white_space && old.word_break == new.word_break && old.overflow_wrap == new.overflow_wrap && old.line_break == new.line_break && old.text_wrap == new.text_wrap
            && (old.flags & (FLAG_WS_COLLAPSE_MASK | FLAG_WS_NOWRAP)) == (new.flags & (FLAG_WS_COLLAPSE_MASK | FLAG_WS_NOWRAP)) && old.rare_layout == new.rare_layout
            && pool.paint(old.paint).color == pool.paint(new.paint).color && pool.effects(pool.paint(old.paint).effects).text_shadows == pool.effects(pool.paint(new.paint).effects).text_shadows && same_ext_prefix(pool, old, new, &["text-emphasis-", "-webkit-text-"])
    } layout [_webkit_text_security hyphenate_character hyphenate_limit_chars hyphens letter_spacing line_break overflow_wrap ruby_align ruby_overhang ruby_position tab_size text_align text_align_all text_align_last text_autospace text_box_edge text_combine_upright text_emphasis_position text_group_align text_indent text_justify text_rendering text_spacing_trim text_transform text_wrap_mode text_wrap_style white_space_collapse word_break word_spacing], overflow [text_decoration_skip_ink text_emphasis_style text_shadow text_underline_offset text_underline_position];
    get_inherited_ui => diff_inherited_ui: same |old, new, pool| {
        same_ext_prefix(pool, old, new, &["cursor", "pointer-events", "user-select", "touch-action", "accent-color", "caret-color", "print-color-adjust", "scrollbar-color", "-webkit-user-", "-webkit-tap-highlight-color", "-moz-user-"])
    } layout [], overflow [];
    get_list => diff_list: same |old, new, pool| { old.rare_layout == new.rare_layout && old.ext == new.ext }
        layout [list_style_image list_style_position list_style_type quotes], overflow [];
    get_margin => diff_margin: same |old, new, pool| { old.margin == new.margin && old.ext == new.ext }
        layout [margin_bottom margin_left margin_right margin_top], overflow [overflow_clip_margin];
    get_outline => diff_outline: same |old, new, pool| { old.paint == new.paint }
        layout [], overflow [outline_offset outline_style outline_width];
    get_padding => diff_padding: same |old, new, pool| { old.padding == new.padding }
        layout [padding_bottom padding_left padding_right padding_top], overflow [];
    get_page => diff_page: same |old, new, pool| { old.ext == new.ext }
        layout [page page_orientation size], overflow [];
    get_position => diff_position: same |old, new, pool| {
        old.width == new.width && old.height == new.height && old.box_sizing == new.box_sizing && old.rare_layout == new.rare_layout
            && same_ext_prefix(pool, old, new, &["anchor-"])
    } layout [align_content align_items align_self aspect_ratio bottom box_sizing column_gap contain_intrinsic_height contain_intrinsic_width flex_basis flex_direction flex_grow flex_line_count flex_shrink flex_wrap grid_auto_columns grid_auto_flow grid_auto_rows grid_column_end grid_column_start grid_row_end grid_row_start grid_template_areas grid_template_columns grid_template_rows height justify_content justify_items justify_self left max_height max_width min_height min_width object_fit object_position order position_anchor position_area position_try_fallbacks position_try_order position_visibility right row_gap top width], overflow [];
    get_svg => diff_svg: same |old, new, pool| { pool.effects(pool.paint(old.paint).effects).clip_path == pool.effects(pool.paint(new.paint).effects).clip_path && same_ext_prefix(pool, old, new, &["mask-", "-webkit-mask-"]) }
        layout [cx cy d r rx ry vector_effect x y], overflow [];
    get_table => diff_table: same |old, new, pool| { old.rare_layout == new.rare_layout }
        layout [table_layout], overflow [];
    get_text => diff_text: same |old, new, pool| { pool.paint(old.paint).text_decoration_line == pool.paint(new.paint).text_decoration_line && pool.paint(old.paint).text_decoration_color == pool.paint(new.paint).text_decoration_color }
        layout [initial_letter text_box_trim unicode_bidi], overflow [text_decoration_inset text_decoration_line text_decoration_style text_decoration_thickness];
    get_ui => diff_ui: same |old, new, pool| { old.ext == new.ext && old.rare_layout == new.rare_layout }
        layout [field_sizing scrollbar_width], overflow [];
    get_xul => diff_xul: same |old, new, pool| { pool.rare_layout(old.rare_layout).box_orient_vertical == pool.rare_layout(new.rare_layout).box_orient_vertical && old.ext == new.ext }
        layout [_moz_box_orient], overflow [];
}

/// Whether a longhand whose Sand values differ also differs as CSS text.
#[cold]
fn serializes_differently(p: &StylePool, o: StyleId, n: StyleId, field: &'static str) -> bool {
    let Some(id) = field_property(field) else {
        return false;
    };
    let name = property_meta(id).name();
    match (p.serialize_property(o, name), p.serialize_property(n, name)) {
        (Some(old_css), Some(new_css)) => old_css != new_css,
        (None, None) => false,
        _ => true,
    }
}

thread_local! {
    /// Maps static field literals to Sand property ids; bounded by the fields.
    static FIELD_PROPS: RefCell<Vec<(&'static str, Option<PropertyId>)>> = const { RefCell::new(Vec::new()) };
}

fn field_property(field: &'static str) -> Option<PropertyId> {
    FIELD_PROPS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((_, id)) = cache.iter().find(|(name, _)| std::ptr::eq(*name, field)) {
            return *id;
        }
        let id = find_property_of_field(field);
        cache.push((field, id));
        id
    })
}

fn find_property_of_field(field: &str) -> Option<PropertyId> {
    let name = field.replace('_', "-");
    let name = if name == "-moz-box-orient" {
        "-webkit-box-orient"
    } else {
        &name
    };
    lookup_property(name)
}
