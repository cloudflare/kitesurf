// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Twins of the Stylo style comparisons, reading Sand computed styles.
//! Callers switch later; nothing calls these yet.
#![allow(dead_code)]

use sand::cascade::changes::Restyled;
use sand::cascade::damage::{style_damage as sand_style_damage, StyleDamage};
use sand::cascade::DocumentStyles;
use sand::computed::bg_filters::BgImage;
use sand::computed::{
    BlendMode, ComputedBox, Content, CustomPropsId, DisplayMode, ExtId, FontFamilyId, RareLayoutId,
    StyleId, StylePool, FLAG_COLOR_SCHEME_MASK, FLAG_IN_RUBY, FLAG_ORIGINAL_INLINE_LEVEL,
    FLAG_PAGE_LOOK, FLAG_RESOLVED, FLAG_WEBKIT_BOX, FLAG_ZOOMED,
};
use sand::properties::ext::ExtValue;
use sand::properties::{
    property_meta, PropertyId as Prop, CONTAINER_TYPE_INLINE_SIZE, CONTAINER_TYPE_SIZE,
};
use sand::selectors::PseudoElement;
use crate::{Damage, Document, NodeId};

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
/// Whether the page itself gives `style` a border or a background.
pub(crate) fn style_has_page_look(pool: &StylePool, style: StyleId) -> bool {
    pool.get(style).flags & FLAG_PAGE_LOOK != 0
}
/// The elements that started or stopped to contain fixed boxes, from a restyle report.
pub(crate) fn changed_fixed_cbs(
    doc: &Document,
    pool: &StylePool,
    restyled: &[Restyled],
) -> Vec<NodeId> {
    let mut out = Vec::new();
    for entry in restyled {
        if entry.pseudo.is_some() || entry.old == StyleId::INITIAL {
            continue;
        }
        let Some(generation) = doc.node_slot_generation(entry.node.0) else {
            continue;
        };
        let Some(node) = NodeId::from_parts(entry.node.0, generation) else {
            continue;
        };
        let old = establishes_fixed_cb(pool, entry.old);
        let new = entry.new != StyleId::INITIAL && establishes_fixed_cb(pool, entry.new);
        if old != new {
            out.push(node);
        }
    }
    out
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
mod tests;
