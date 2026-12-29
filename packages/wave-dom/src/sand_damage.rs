// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Twins of the Stylo style comparisons, reading Sand computed styles.
//! Callers switch later; nothing calls these yet.
#![allow(dead_code)]

use sand::cascade::damage::{style_damage as sand_style_damage, StyleDamage};
use sand::cascade::DocumentStyles;
use sand::computed::bg_filters::BgImage;
use sand::computed::{
    BlendMode, ComputedBox, Content, CustomPropsId, DisplayMode, ExtId, FontFamilyId, RareLayoutId,
    StyleId, StylePool, FLAG_COLOR_SCHEME_MASK, FLAG_IN_RUBY, FLAG_ORIGINAL_INLINE_LEVEL,
    FLAG_RESOLVED, FLAG_WEBKIT_BOX, FLAG_ZOOMED,
};
use sand::properties::ext::ExtValue;
use sand::properties::{
    property_meta, PropertyId as Prop, CONTAINER_TYPE_INLINE_SIZE, CONTAINER_TYPE_SIZE,
};
use sand::selectors::PseudoElement;
use crate::Damage;

type PseudoSet = [Option<StyleId>; 3];
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct StyleSet {
    pub primary: Option<StyleId>,
    pub pseudos: PseudoSet,
}
macro_rules! same_fields {
    ($a:expr, $b:expr, $($f:ident),+) => { $($a.$f == $b.$f)&&+ };
}
fn ext_value(pool: &StylePool, style: StyleId, prop: Prop) -> Option<&ExtValue> {
    pool.ext_value(pool.get(style).ext, prop)
}
fn ext_is_none(value: Option<&ExtValue>) -> bool {
    matches!(value, None | Some(ExtValue::Keyword("none")))
}
fn same_ext(pool: &StylePool, old: StyleId, new: StyleId, prop: Prop) -> bool {
    ext_value(pool, old, prop) == ext_value(pool, new, prop)
}
pub(crate) fn has_fixed_background_attachment(pool: &StylePool, style: StyleId) -> bool {
    let is_fixed = |item: &ExtValue| matches!(item, ExtValue::Keyword(word) if *word == "fixed");
    match ext_value(pool, style, Prop::BackgroundAttachment) {
        None => false,
        Some(ExtValue::List { items, .. }) => items.iter().any(is_fixed),
        Some(value) => is_fixed(value),
    }
}
fn ext_has_url(value: Option<&ExtValue>) -> bool {
    match value {
        Some(ExtValue::Image(image)) => matches!(image.as_ref(), BgImage::Url(_)),
        Some(ExtValue::Url(_)) => true,
        Some(ExtValue::List { items, .. }) => items.iter().any(|item| ext_has_url(Some(item))),
        _ => false,
    }
}
pub(crate) fn names_image(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    let fx = pool.effects(pool.paint(box_.paint).effects);
    let is_url = |image: &BgImage| matches!(image, BgImage::Url(_));
    let content = pool.content(pool.rare_layout(box_.rare_layout).content);
    fx.background_images.iter().any(is_url)
        || ext_has_url(ext_value(pool, style, Prop::MaskImage))
        || ext_has_url(ext_value(pool, style, Prop::BorderImageSource))
        || ext_has_url(ext_value(pool, style, Prop::ListStyleImage))
        || matches!(content, Content::Items { .. })
}
pub(crate) fn generated_styles(styles: &DocumentStyles, slot: usize) -> PseudoSet {
    let pseudos = [
        PseudoElement::Before,
        PseudoElement::After,
        PseudoElement::FirstLetter,
    ];
    pseudos.map(|pseudo| styles.pseudo_style_for(slot, pseudo))
}
pub(crate) fn same_pseudo_styles(old: &PseudoSet, new: &PseudoSet) -> bool {
    old == new
}
pub(crate) fn same_style_structs(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    if old == new {
        return true;
    }
    let (a, b) = (*pool.get(old), *pool.get(new));
    let rest = |s: ComputedBox| ComputedBox {
        custom_props: CustomPropsId(0),
        rare_layout: RareLayoutId(0),
        flags: 0,
        ..s
    };
    if rest(a) != rest(b) {
        return false;
    }
    let mut ra = *pool.rare_layout(a.rare_layout);
    let mut rb = *pool.rare_layout(b.rare_layout);
    ra.effective_zoom = 1.0;
    rb.effective_zoom = 1.0;
    ra == rb
}
pub(crate) fn replaced_styles_differ(
    pool: &StylePool,
    old: &StyleSet,
    new: &StyleSet,
    has_parts: bool,
) -> bool {
    let (old_primary, new_primary) = match (old.primary, new.primary) {
        (None, None) => return false,
        (Some(old), Some(new)) => (old, new),
        _ => return true,
    };
    if old_primary == new_primary {
        return !same_pseudo_styles(&old.pseudos, &new.pseudos);
    }
    let pseudo_differs = !same_pseudo_styles(&old.pseudos, &new.pseudos);
    let custom_differs = pool.get(old_primary).custom_props != pool.get(new_primary).custom_props;
    has_parts
        || !same_style_structs(pool, old_primary, new_primary)
        || pool.effective_zoom(old_primary) != pool.effective_zoom(new_primary)
        || custom_differs
        || pseudo_differs
        || names_image(pool, new_primary)
}
pub(crate) fn paints_fixed_background(pool: &StylePool, styles: &StyleSet) -> bool {
    let primary = styles.primary.into_iter();
    primary
        .chain(styles.pseudos.into_iter().flatten())
        .any(|s| has_fixed_background_attachment(pool, s))
}
pub(crate) fn fragment_state_changed(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    let stacking = |style: StyleId| {
        let paint = pool.paint(pool.get(style).paint);
        let fx = pool.effects(paint.effects);
        let isolated = ext_value(pool, style, Prop::Isolation);
        paint.opacity != 1.0
            || paint.mix_blend_mode != BlendMode::Normal
            || fx.clip_path.is_some()
            || matches!(isolated, Some(ExtValue::Keyword("isolate")))
    };
    let (a, b) = (pool.get(old), pool.get(new));
    let fa = pool.effects(pool.paint(a.paint).effects);
    let fb = pool.effects(pool.paint(b.paint).effects);
    let changed = |prop: Prop| !same_ext(pool, old, new, prop);
    let ra = pool.rare_layout(a.rare_layout);
    let rb = pool.rare_layout(b.rare_layout);
    fa.transforms != fb.transforms
        || changed(Prop::Translate)
        || changed(Prop::Rotate)
        || changed(Prop::Scale)
        || changed(Prop::TransformOrigin)
        || changed(Prop::TransformStyle)
        || changed(Prop::Perspective)
        || changed(Prop::PerspectiveOrigin)
        || ra.z_index != rb.z_index
        || stacking(old) != stacking(new)
}
fn same_filtered_ext(pool: &StylePool, old_ext: ExtId, new_ext: ExtId) -> bool {
    let keep = |row: &(Prop, ExtValue)| {
        let name = property_meta(row.0).name();
        name.starts_with("background-")
            || name.starts_with("font-")
            || name.starts_with("text-")
            || name.starts_with("hyphen")
            || matches!(name, "quotes" | "image-rendering" | "color-scheme")
    };
    let old = pool.ext_style(old_ext).0.iter().filter(|row| keep(row));
    let new = pool.ext_style(new_ext).0.iter().filter(|row| keep(row));
    old.eq(new)
}
fn same_first_line_style(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    let (a, b) = (*pool.get(old), *pool.get(new));
    let mask = !(BOX_FLAGS | FLAG_RESOLVED);
    let ra = pool.rare_layout(a.rare_layout);
    let rb = pool.rare_layout(b.rare_layout);
    let (pa, pb) = (pool.paint(a.paint), pool.paint(b.paint));
    let (fa, fb) = (pool.effects(pa.effects), pool.effects(pb.effects));
    same_fields!(a, b, font_size, font_weight, font_family, font_style)
        && same_fields!(a, b, line_height, generic_family, text_align)
        && same_fields!(a, b, text_orientation, direction, writing_mode)
        && same_fields!(a, b, white_space, text_wrap, word_break)
        && same_fields!(a, b, overflow_wrap, line_break)
        && (a.flags & mask) == (b.flags & mask)
        && same_fields!(ra, rb, letter_spacing, word_spacing, text_indent, tab_size)
        && same_fields!(ra, rb, text_indent_flags, color_scheme)
        && same_fields!(pa, pb, color, background_color, opacity, mix_blend_mode)
        && same_fields!(pa, pb, visibility, text_decoration_line)
        && same_fields!(pa, pb, text_decoration_color)
        && same_fields!(fa, fb, clip_path, box_shadows, text_shadows, filters)
        && same_fields!(fa, fb, background_images)
        && same_filtered_ext(pool, a.ext, b.ext)
}
pub(crate) fn first_line_style_changed(
    pool: &StylePool,
    old: Option<StyleId>,
    new: Option<StyleId>,
) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(old), Some(new)) => old != new && !same_first_line_style(pool, old, new),
        _ => true,
    }
}
pub(crate) fn counters_changed(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    let (a, b) = (pool.get(old), pool.get(new));
    pool.rare_layout(a.rare_layout).content != pool.rare_layout(b.rare_layout).content
        || !same_ext(pool, old, new, Prop::CounterReset)
        || !same_ext(pool, old, new, Prop::CounterIncrement)
        || !same_ext(pool, old, new, Prop::CounterSet)
}
pub(crate) fn pseudo_style_needs_rebuild(
    pool: &StylePool,
    old: Option<StyleId>,
    new: Option<StyleId>,
) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(old), Some(new)) => {
            let (a, b) = (pool.get(old), pool.get(new));
            let box_changed = !same_fields!(a, b, display, position, float);
            box_changed || counters_changed(pool, old, new)
        }
        _ => true,
    }
}
fn base_style_damage(pool: &StylePool, old: StyleId, new: StyleId) -> Damage {
    match sand_style_damage(pool, old, new) {
        StyleDamage::None => Damage::NONE,
        StyleDamage::Repaint => Damage::PAINT,
        StyleDamage::Layout => Damage::LAYOUT | Damage::PAINT,
        StyleDamage::Boxes => Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT,
    }
}
pub(crate) fn style_damage(pool: &StylePool, old: StyleId, new: StyleId) -> Damage {
    let mut damage = base_style_damage(pool, old, new);
    if pseudo_style_needs_rebuild(pool, Some(old), Some(new)) {
        damage.insert(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }
    if counters_changed(pool, old, new) {
        damage.insert(Damage::COUNTERS);
    }
    damage
}
pub(crate) fn marker_damage(pool: &StylePool, old: StyleId, new: StyleId) -> Damage {
    if pseudo_style_needs_rebuild(pool, Some(old), Some(new)) {
        return Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT;
    }
    let damage = base_style_damage(pool, old, new);
    if damage.is_empty() {
        Damage::NONE
    } else if damage.contains(Damage::LAYOUT) {
        Damage::LAYOUT | Damage::PAINT
    } else {
        Damage::PAINT
    }
}
fn contain_bits(value: Option<&ExtValue>) -> u8 {
    let word = |w: &str| match w {
        "strict" | "content" => 3,
        "layout" => 1,
        "paint" => 2,
        _ => 0,
    };
    match value {
        Some(ExtValue::Keyword(name)) => word(name),
        Some(ExtValue::List { items, .. }) => items.iter().fold(0, |bits, item| match item {
            ExtValue::Keyword(name) => bits | word(name),
            _ => bits,
        }),
        _ => 0,
    }
}
#[rustfmt::skip]
const WILL_CHANGE_CB: [&str; 11] = [
    "contain", "perspective", "transform", "transform-style", "translate", "rotate", "scale",
    "offset", "offset-path", "filter", "backdrop-filter",
];
fn will_change_any(value: Option<&ExtValue>, names: &[&str]) -> bool {
    let is_listed = |item: &ExtValue| {
        let name: &str = match item {
            ExtValue::Ident(name) => name,
            ExtValue::Keyword(name) => name,
            _ => return false,
        };
        names.iter().any(|listed| name.eq_ignore_ascii_case(listed))
    };
    match value {
        Some(ExtValue::List { items, .. }) => items.iter().any(is_listed),
        Some(item) => is_listed(item),
        None => false,
    }
}
pub(crate) fn establishes_fixed_cb(pool: &StylePool, style: StyleId) -> bool {
    let fx = pool.effects(pool.paint(pool.get(style).paint).effects);
    let transform = !fx.transforms.is_empty()
        || !ext_is_none(ext_value(pool, style, Prop::Translate))
        || !ext_is_none(ext_value(pool, style, Prop::Rotate))
        || !ext_is_none(ext_value(pool, style, Prop::Scale));
    transform
        || !fx.filters.is_empty()
        || !ext_is_none(ext_value(pool, style, Prop::BackdropFilter))
        || !ext_is_none(ext_value(pool, style, Prop::Perspective))
        || contain_bits(ext_value(pool, style, Prop::Contain)) & 3 != 0
        || will_change_any(ext_value(pool, style, Prop::WillChange), &WILL_CHANGE_CB)
}
pub(crate) fn uses_color_scheme(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    let rare = pool.rare_layout(box_.rare_layout);
    box_.flags & FLAG_COLOR_SCHEME_MASK != 0 || rare.color_scheme != FontFamilyId(0)
}
pub(crate) fn style_reads_attr(_pool: &StylePool, _style: StyleId, _name: &str) -> bool {
    false
}
pub(crate) fn display_is_none(pool: &StylePool, style: StyleId) -> bool {
    pool.get(style).display == DisplayMode::None
}
pub(crate) fn field_sizing_is_content(pool: &StylePool, style: StyleId) -> bool {
    let value = ext_value(pool, style, Prop::FieldSizing);
    matches!(value, Some(ExtValue::Keyword("content")))
}
const BOX_FLAGS: u32 = FLAG_ZOOMED | FLAG_WEBKIT_BOX | FLAG_ORIGINAL_INLINE_LEVEL | FLAG_IN_RUBY;
const CONTAINER_SIZE: u8 = CONTAINER_TYPE_INLINE_SIZE | CONTAINER_TYPE_SIZE;
#[rustfmt::skip]
const BOX_EXT: [Prop; 39] = [
    Prop::AlignmentBaseline, Prop::AnchorName, Prop::AnchorScope, Prop::Appearance,
    Prop::BackfaceVisibility, Prop::BaselineShift, Prop::BaselineSource,
    Prop::BlockStepAlign, Prop::BlockStepInsert, Prop::BlockStepRound, Prop::BlockStepSize,
    Prop::BreakAfter, Prop::BreakBefore, Prop::BreakInside, Prop::Contain,
    Prop::ContentVisibility, Prop::Isolation, Prop::OffsetPath, Prop::OverscrollBehaviorX,
    Prop::OverscrollBehaviorY, Prop::Perspective, Prop::PerspectiveOrigin, Prop::ReadingFlow,
    Prop::ReadingOrder, Prop::Resize, Prop::Rotate, Prop::Scale, Prop::ScrollBehavior,
    Prop::ScrollbarGutter, Prop::ShapeImageThreshold, Prop::ShapeMargin, Prop::ShapeOutside,
    Prop::TouchAction, Prop::TransformBox, Prop::TransformOrigin, Prop::TransformStyle,
    Prop::Translate, Prop::WillChange, Prop::Zoom,
];
pub(crate) fn same_box_struct(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    let (a, b) = (pool.get(old), pool.get(new));
    let (ra, rb) = (
        pool.rare_layout(a.rare_layout),
        pool.rare_layout(b.rare_layout),
    );
    let fa = pool.effects(pool.paint(a.paint).effects);
    let fb = pool.effects(pool.paint(b.paint).effects);
    same_fields!(a, b, display, position, float, clear)
        && same_fields!(a, b, overflow_x, overflow_y)
        && (a.flags & BOX_FLAGS) == (b.flags & BOX_FLAGS)
        && same_fields!(ra, rb, line_clamp, container_name, container_type, zoom)
        && fa.transforms == fb.transforms
        && BOX_EXT.iter().all(|&prop| same_ext(pool, old, new, prop))
}
pub(crate) fn box_struct_unchanged(pool: &StylePool, old: Option<StyleId>, new: StyleId) -> bool {
    old.is_some_and(|old| same_box_struct(pool, old, new))
}
pub(crate) fn container_type_of(pool: &StylePool, style: StyleId) -> u8 {
    pool.rare_layout(pool.get(style).rare_layout).container_type
}
pub(crate) fn is_size_container(kind: u8) -> bool {
    kind & CONTAINER_SIZE != 0
}
pub(crate) fn container_type_changed(pool: &StylePool, old: Option<StyleId>, new: StyleId) -> bool {
    old.is_some_and(|old| container_type_of(pool, old) != container_type_of(pool, new))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sand_dom::styled_by_both;
    use crate::{Document, NodeId};
    use style::properties::generated::longhands::background_attachment::single_value::computed_value::T as Attachment;
    use style::properties::ComputedValues;
    use style::servo_arc::Arc as ServoArc;
    use style::values::computed::{Content as SContent, FieldSizing, Image as SImage};

    fn pair(old: &str, new: &str) -> (Document, DocumentStyles, NodeId, NodeId) {
        let html =
            format!("<div id='old' style=\"{old}\"></div><div id='new' style=\"{new}\"></div>");
        let (doc, styles) = styled_by_both(&html);
        let find = |sel: &str| {
            let found = doc.query_selector(doc.root(), sel).expect("selector");
            found.expect("node")
        };
        let (old, new) = (find("#old"), find("#new"));
        (doc, styles, old, new)
    }
    fn sand(styles: &DocumentStyles, node: NodeId) -> StyleId {
        styles.style_for(node.index() as usize)
    }
    fn stylo(doc: &Document, node: NodeId) -> ServoArc<ComputedValues> {
        doc.computed_style(node).expect("stylo style")
    }
    fn cv_fixed(cv: &ComputedValues) -> bool {
        let attachment = &cv.get_background().background_attachment.0;
        attachment.contains(&Attachment::Fixed)
    }
    fn cv_image(cv: &ComputedValues) -> bool {
        let is_url = |img: &SImage| matches!(img, SImage::Url(_));
        let background = cv.get_background().background_image.0.iter().any(is_url);
        let mask = cv.get_svg().mask_image.0.iter().any(is_url);
        let border = is_url(&cv.get_border().border_image_source);
        let list = is_url(&cv.get_list().list_style_image);
        let content = matches!(cv.get_content(), SContent::Items(_));
        background || mask || border || list || content
    }
    fn cv_fragment(a: &ComputedValues, b: &ComputedValues) -> bool {
        let (ab, bb) = (a.get_box(), b.get_box());
        ab.transform != bb.transform
            || ab.translate != bb.translate
            || ab.scale != bb.scale
            || ab.rotate != bb.rotate
            || ab.transform_origin != bb.transform_origin
            || ab.transform_style != bb.transform_style
            || ab.perspective != bb.perspective
            || ab.perspective_origin != bb.perspective_origin
            || a.get_position().z_index != b.get_position().z_index
            || a.guarantees_stacking_context() != b.guarantees_stacking_context()
    }
    fn cv_first_line(a: &ComputedValues, b: &ComputedValues) -> bool {
        let font = a.get_font() != b.get_font();
        let text = a.get_text() != b.get_text();
        !std::ptr::eq(a, b)
            && (font
                || text
                || a.get_inherited_text() != b.get_inherited_text()
                || a.get_background() != b.get_background()
                || a.get_inherited_box() != b.get_inherited_box()
                || a.get_effects() != b.get_effects())
    }

    #[test]
    fn predicates_match_stylo() {
        let cases = [
            ("", ""),
            (
                "background-attachment:fixed",
                "background-attachment:scroll",
            ),
            ("background-image:url(a.png)", "background-image:none"),
            ("mask-image:url(m.png)", ""),
            ("border-image-source:url(b.png)", ""),
            ("list-style-image:url(l.png)", ""),
            ("content:'x'", ""),
            ("transform:translateX(2px)", ""),
            ("translate:1px", ""),
            ("z-index:2", ""),
            ("opacity:0.5", ""),
            ("color:red", "color:blue"),
            ("margin:1px", "margin:2px"),
            ("filter:blur(1px)", ""),
            ("backdrop-filter:blur(1px)", ""),
            ("contain:layout", "contain:size"),
            ("will-change:transform", "will-change:opacity"),
            ("display:none", ""),
            ("field-sizing:content", ""),
            ("container-type:size", "container-type:inline-size"),
        ];
        for (old_css, new_css) in cases {
            let case = format!("{old_css} -> {new_css}");
            let (doc, styles, old_node, new_node) = pair(old_css, new_css);
            let (old_s, new_s) = (sand(&styles, old_node), sand(&styles, new_node));
            let (old_cv, new_cv) = (stylo(&doc, old_node), stylo(&doc, new_node));
            let pool = &styles.pool;
            for (style, cv) in [(old_s, &old_cv), (new_s, &new_cv)] {
                let fixed = has_fixed_background_attachment(pool, style);
                assert_eq!(fixed, cv_fixed(cv), "{case}");
                let image = names_image(pool, style);
                assert_eq!(image, cv_image(cv), "{case}");
                let cb = establishes_fixed_cb(pool, style);
                assert_eq!(cb, crate::establishes_fixed_cb(cv), "{case}");
                let none = display_is_none(pool, style);
                assert_eq!(none, cv.get_box().display.is_none(), "{case}");
                let content = cv.get_ui().field_sizing == FieldSizing::Content;
                assert_eq!(field_sizing_is_content(pool, style), content, "{case}");
                let kind = *cv.get_box().get_container_type();
                let is_size = kind.is_size_container_type();
                assert_eq!(
                    is_size_container(container_type_of(pool, style)),
                    is_size,
                    "{case}"
                );
            }
            let fragment = fragment_state_changed(pool, old_s, new_s);
            assert_eq!(fragment, cv_fragment(&old_cv, &new_cv), "{case}");
            let same_box = same_box_struct(pool, old_s, new_s);
            assert_eq!(same_box, old_cv.get_box() == new_cv.get_box(), "{case}");
        }
    }

    #[test]
    fn damage_and_pseudos_match_stylo() {
        let cases = [
            ("", "", Damage::NONE),
            ("color:red", "color:red", Damage::NONE),
            ("color:red", "color:blue", Damage::PAINT),
            ("width:10px", "width:20px", Damage::LAYOUT | Damage::PAINT),
            (
                "display:block",
                "display:none",
                Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT,
            ),
            (
                "font-size:10px",
                "font-size:20px",
                Damage::LAYOUT | Damage::PAINT,
            ),
            ("margin:1px", "margin:2px", Damage::LAYOUT | Damage::PAINT),
            (
                "transform:translateX(2px)",
                "",
                Damage::LAYOUT | Damage::PAINT,
            ),
            ("visibility:hidden", "", Damage::LAYOUT | Damage::PAINT),
        ];
        for (old_css, new_css, expected) in cases {
            let case = format!("{old_css} -> {new_css}");
            let (doc, styles, old_node, new_node) = pair(old_css, new_css);
            let (old_s, new_s) = (sand(&styles, old_node), sand(&styles, new_node));
            let damage = style_damage(&styles.pool, old_s, new_s);
            assert_eq!(damage, expected, "{case}");
            let (old_cv, new_cv) = (stylo(&doc, old_node), stylo(&doc, new_node));
            let changed = first_line_style_changed(&styles.pool, Some(old_s), Some(new_s));
            assert_eq!(changed, cv_first_line(&old_cv, &new_cv), "{case}");
        }
        let (_, styles, old_node, new_node) = pair("content:'a'", "content:'b'");
        let old_s = sand(&styles, old_node);
        let new_s = sand(&styles, new_node);
        let damage = style_damage(&styles.pool, old_s, new_s);
        assert!(damage.contains(Damage::COUNTERS | Damage::CONSTRUCT_BOX));
        let html = "<style>\
            li#a::marker{color:red} li#b::marker{color:blue}\
            li#c::marker{font-size:10px} li#d::marker{font-size:40px}\
            li#e::marker{content:'x'} li#f::marker{content:none}\
            #old::before{content:'a';background-attachment:fixed} #new::before{content:'b'}\
            </style><ul><li id='a'></li><li id='b'></li><li id='c'></li><li id='d'></li>\
            <li id='e'></li><li id='f'></li></ul><div id='old'></div><div id='new'></div>";
        let (doc, styles) = styled_by_both(html);
        let find = |sel: &str| {
            let found = doc.query_selector(doc.root(), sel).expect("selector");
            found.expect("node")
        };
        let marker = |sel: &str| {
            let node = find(sel);
            let slot = node.index() as usize;
            let style = styles.pseudo_style_for(slot, PseudoElement::Marker);
            style.expect("marker")
        };
        let pool = &styles.pool;
        let (a, b) = (marker("#a"), marker("#b"));
        assert_eq!(marker_damage(pool, a, b), Damage::PAINT);
        let (c, d) = (marker("#c"), marker("#d"));
        assert_eq!(marker_damage(pool, c, d), Damage::LAYOUT | Damage::PAINT);
        let (e, f) = (marker("#e"), marker("#f"));
        let rebuild = Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT;
        assert_eq!(marker_damage(pool, e, f), rebuild);
        assert!(pseudo_style_needs_rebuild(pool, Some(e), Some(f)));
        assert!(!pseudo_style_needs_rebuild(pool, Some(a), Some(b)));
        let set = |sel: &str| {
            let node = find(sel);
            let slot = node.index() as usize;
            StyleSet {
                primary: Some(styles.style_for(slot)),
                pseudos: generated_styles(&styles, slot),
            }
        };
        let (old, new) = (set("#old"), set("#new"));
        assert!(paints_fixed_background(pool, &old));
        assert!(!paints_fixed_background(pool, &new));
        assert!(replaced_styles_differ(pool, &old, &new, false));
        assert!(!replaced_styles_differ(pool, &old, &old, false));
        assert!(same_pseudo_styles(&old.pseudos, &old.pseudos));
    }
}
