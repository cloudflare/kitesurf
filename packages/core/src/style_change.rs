// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a restyle can change on screen, from comparing the old and new computed values.

use std::cell::RefCell;
use std::fmt;

use style::properties::{ComputedValues, LonghandId, NonCustomPropertyId, PropertyId};
use style::values::resolved;
use style_traits::CssStringWriter;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum StyleChange {
    None,
    Paint,
    Ink,
    Layout,
}

/// Which structs differ, for what else asks about them. Comparing them again would cost more than
/// all the rest of what is done for an element that only inherits another color.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ChangedStructs {
    /// One with values that boxes hold and a repaint can change.
    pub box_values: bool,
    /// One that can make a stacking context, or reach what is placed outside of the box.
    pub effects: bool,
}

impl ChangedStructs {
    #[inline(always)]
    fn note(&mut self, getter: &str) {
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
enum StructDiff {
    Same,
    Paint,
    Ink,
    Layout,
}

/// Defines `classify`, which checks each style struct by `Arc` identity first and only calls the
/// outlined `#[inline(never)]` diff for the structs that differ. Logical longhands are absent:
/// they share the value of a physical one, and a new writing mode is itself a layout change.
macro_rules! classified_longhands {
    ($($getter:ident => $diff:ident: layout [$($layout:ident)*], overflow [$($overflow:ident)*];)*) => {
        fn classify(
            old_style: &ComputedValues,
            new_style: &ComputedValues,
            buffers: &mut Option<(String, String)>,
        ) -> (StyleChange, ChangedStructs) {
            let mut change = StyleChange::None;
            let mut structs = ChangedStructs::default();
            $({
                if !std::ptr::eq(old_style.$getter(), new_style.$getter()) {
                    let found = $diff(old_style, new_style, buffers, change != StyleChange::Ink);
                    if found != StructDiff::Same {
                        structs.note(stringify!($getter));
                        match found {
                            StructDiff::Layout => return (StyleChange::Layout, structs),
                            StructDiff::Ink => change = StyleChange::Ink,
                            StructDiff::Paint if change == StyleChange::None => {
                                change = StyleChange::Paint;
                            }
                            _ => {}
                        }
                    }
                }
            })*
            (change, structs)
        }

        $(
            /// Compares only the listed longhands of one differing style struct.
            #[inline(never)]
            #[allow(unused_mut, unused_variables)]
            fn $diff(
                old_style: &ComputedValues,
                new_style: &ComputedValues,
                buffers: &mut Option<(String, String)>,
                want_ink: bool,
            ) -> StructDiff {
                let (old, new) = (old_style.$getter(), new_style.$getter());
                let mut differs = false;
                $(if old.$layout != new.$layout {
                    differs = true;
                    if serializes_differently(old_style, new_style, stringify!($layout), buffers) {
                        return StructDiff::Layout;
                    }
                })*
                $(if want_ink && old.$overflow != new.$overflow {
                    differs = true;
                    if serializes_differently(old_style, new_style, stringify!($overflow), buffers) {
                        return StructDiff::Ink;
                    }
                })*
                if differs || old != new {
                    StructDiff::Paint
                } else {
                    StructDiff::Same
                }
            }
        )*

        #[cfg(test)]
        const FIELDS: &[&str] = &[$($(stringify!($layout),)* $(stringify!($overflow),)*)*];
    };
}

classified_longhands! {
    get_background => diff_background: layout [], overflow [];
    get_border => diff_border: layout [
        border_bottom_style border_bottom_width border_left_style border_left_width
        border_right_style border_right_width border_top_style border_top_width
        box_decoration_break
    ], overflow [];
    get_box => diff_box: layout [
        _servo_top_layer alignment_baseline baseline_shift baseline_source block_step_align
        block_step_insert block_step_round block_step_size break_after break_before break_inside
        clear contain container_type content_visibility display fit_tolerance float line_clamp
        overflow_x overflow_y position reading_flow reading_order resize scrollbar_gutter
        shape_image_threshold shape_margin shape_outside will_change zoom
    ], overflow [
        offset_path perspective perspective_origin rotate scale transform transform_box
        transform_origin transform_style translate
    ];
    get_column => diff_column: layout [
        column_count column_fill column_height column_rule_width column_span column_width
        column_wrap
    ], overflow [];
    get_counters => diff_counters: layout [
        content counter_increment counter_reset counter_set
    ], overflow [];
    get_effects => diff_effects: layout [], overflow [
        backdrop_filter box_shadow clip filter
    ];
    get_font => diff_font: layout [
        _moz_min_font_size_ratio _x_lang _x_text_scale font_family font_feature_settings
        font_kerning font_language_override font_optical_sizing font_palette font_size
        font_size_adjust font_style font_synthesis_position font_synthesis_small_caps
        font_synthesis_style font_synthesis_weight font_variant_alternates font_variant_caps
        font_variant_east_asian font_variant_emoji font_variant_ligatures font_variant_numeric
        font_variant_position font_variation_settings font_weight font_width line_height
        math_style
    ], overflow [];
    get_inherited_box => diff_inherited_box: layout [
        direction dominant_baseline image_orientation orphans text_orientation widows
        writing_mode
    ], overflow [];
    get_inherited_svg => diff_inherited_svg: layout [
        marker_end marker_mid marker_start stroke_linecap stroke_linejoin stroke_miterlimit
        stroke_width text_anchor
    ], overflow [];
    get_inherited_table => diff_inherited_table: layout [
        border_collapse border_spacing caption_side
    ], overflow [];
    get_inherited_text => diff_inherited_text: layout [
        _webkit_text_security hyphenate_character hyphenate_limit_chars hyphens letter_spacing
        line_break overflow_wrap ruby_align ruby_overhang ruby_position tab_size text_align
        text_align_all text_align_last text_autospace text_box_edge text_combine_upright
        text_emphasis_position text_group_align text_indent text_justify text_rendering
        text_spacing_trim text_transform text_wrap_mode text_wrap_style white_space_collapse
        word_break word_spacing
    ], overflow [
        text_decoration_skip_ink text_emphasis_style text_shadow text_underline_offset
        text_underline_position
    ];
    get_inherited_ui => diff_inherited_ui: layout [], overflow [];
    get_list => diff_list: layout [
        list_style_image list_style_position list_style_type quotes
    ], overflow [];
    get_margin => diff_margin: layout [
        margin_bottom margin_left margin_right margin_top
    ], overflow [
        overflow_clip_margin
    ];
    get_outline => diff_outline: layout [], overflow [
        outline_offset outline_style outline_width
    ];
    get_padding => diff_padding: layout [
        padding_bottom padding_left padding_right padding_top
    ], overflow [];
    get_page => diff_page: layout [
        page page_orientation size
    ], overflow [];
    get_position => diff_position: layout [
        align_content align_items align_self aspect_ratio bottom box_sizing column_gap
        contain_intrinsic_height contain_intrinsic_width flex_basis flex_direction flex_grow
        flex_line_count flex_shrink flex_wrap grid_auto_columns grid_auto_flow grid_auto_rows
        grid_column_end grid_column_start grid_row_end grid_row_start grid_template_areas
        grid_template_columns grid_template_rows height justify_content justify_items
        justify_self left max_height max_width min_height min_width object_fit object_position
        order position_anchor position_area position_try_fallbacks position_try_order
        position_visibility right row_gap top width
    ], overflow [];
    get_svg => diff_svg: layout [
        cx cy d r rx ry vector_effect x y
    ], overflow [];
    get_table => diff_table: layout [
        table_layout
    ], overflow [];
    get_text => diff_text: layout [
        initial_letter text_box_trim unicode_bidi
    ], overflow [
        text_decoration_inset text_decoration_line text_decoration_style
        text_decoration_thickness
    ];
    get_ui => diff_ui: layout [
        field_sizing scrollbar_width
    ], overflow [];
    get_xul => diff_xul: layout [
        _moz_box_orient
    ], overflow [];
}

pub(crate) fn classify_style_change(old: &ComputedValues, new: &ComputedValues) -> StyleChange {
    compare_styles(old, new).0
}

/// The structs are only complete if the change is not one of layout.
pub(crate) fn compare_styles(
    old: &ComputedValues,
    new: &ComputedValues,
) -> (StyleChange, ChangedStructs) {
    if std::ptr::eq(old, new) {
        return (StyleChange::None, ChangedStructs::default());
    }
    let mut buffers = None;
    classify(old, new, &mut buffers)
}

/// Whether a longhand whose stored values differ also differs as CSS text. `font-size: medium`
/// and `16px` do not: the stored value also keeps the keyword.
#[cold]
fn serializes_differently(
    old: &ComputedValues,
    new: &ComputedValues,
    field: &'static str,
    buffers: &mut Option<(String, String)>,
) -> bool {
    let Some(id) = longhand_of_field(field) else {
        return true;
    };
    let (old_css, new_css) = buffers.get_or_insert_with(|| (String::new(), String::new()));
    old_css.clear();
    new_css.clear();
    if write_computed_value(old, id, old_css).is_err()
        || write_computed_value(new, id, new_css).is_err()
    {
        return true;
    }
    old_css.as_str() != new_css.as_str()
}

fn write_computed_value(
    style: &ComputedValues,
    id: LonghandId,
    dest: &mut CssStringWriter,
) -> fmt::Result {
    let mut context = resolved::Context {
        style,
        for_property: PropertyId::NonCustom(id.into()),
        current_longhand: Some(id),
    };
    style.computed_or_resolved_value(id, Some(&mut context), dest)
}

thread_local! {
    /// Maps the static field literals to their longhand ids; bounded by the classified fields.
    static LONGHAND_IDS: RefCell<Vec<(&'static str, Option<LonghandId>)>> = RefCell::new(Vec::new());
}

fn longhand_of_field(field: &'static str) -> Option<LonghandId> {
    LONGHAND_IDS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((_, id)) = cache.iter().find(|(name, _)| std::ptr::eq(*name, field)) {
            return *id;
        }
        let id = find_longhand_of_field(field);
        cache.push((field, id));
        id
    })
}

fn find_longhand_of_field(field: &str) -> Option<LonghandId> {
    NonCustomPropertyId::iter()
        .filter_map(|id| id.as_longhand())
        .find(|id| {
            let name = id.name().bytes();
            name.eq(field.bytes().map(|b| if b == b'_' { b'-' } else { b }))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use html5ever::LocalName;
    use wave_dom::element::NamespaceId;
    use wave_dom::Document;

    fn change(from: &str, to: &str) -> StyleChange {
        let mut doc =
            Document::from_html("<!doctype html><div style='font-size:16px'><p>x</p></div>");
        let p = doc
            .query_selector(doc.root(), "p")
            .ok()
            .flatten()
            .expect("p");
        let mut style = |css: &str| {
            doc.set_attr(p, LocalName::from("style"), NamespaceId::None, None, css);
            doc.resolve_styles();
            doc.computed_style(p).expect("style")
        };
        let (old, new) = (style(from), style(to));
        classify_style_change(&old, &new)
    }

    #[test]
    fn every_field_names_a_longhand() {
        for &field in FIELDS {
            assert!(longhand_of_field(field).is_some(), "{field}");
        }
    }

    #[test]
    fn changes_are_classified_by_what_they_can_move() {
        for (from, to, expected) in [
            ("color:red", "color:red", StyleChange::None),
            ("color:red", "color:blue", StyleChange::Paint),
            ("", "background:red", StyleChange::Paint),
            ("", "box-shadow:0 0 3px red", StyleChange::Ink),
            ("", "transform:scale(2)", StyleChange::Ink),
            ("", "text-shadow:1px 1px red", StyleChange::Ink),
            ("", "letter-spacing:1px", StyleChange::Layout),
            ("", "color:red;font-weight:700", StyleChange::Layout),
            ("", "box-shadow:0 0 3px red;width:9px", StyleChange::Layout),
            ("", "margin-inline-start:4px", StyleChange::Layout),
            ("", "writing-mode:vertical-rl", StyleChange::Layout),
            ("", "content-visibility:hidden", StyleChange::Layout),
            ("", "column-height:90px", StyleChange::Layout),
            ("", "column-wrap:wrap", StyleChange::Layout),
        ] {
            assert_eq!(change(from, to), expected, "{from:?} to {to:?}");
            assert_eq!(change(to, from), expected, "{to:?} to {from:?}");
        }
    }

    #[test]
    fn a_keyword_and_its_length_are_the_same_font_size() {
        let same = change("font-size:medium", "font-size:16px");
        assert!(
            matches!(same, StyleChange::None | StyleChange::Paint),
            "{same:?}"
        );
    }
}
