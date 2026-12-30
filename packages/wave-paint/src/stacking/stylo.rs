// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style-derived stacking facts; the one module that reads Stylo computed values.
use style::properties::ComputedValues;
use style::values::computed::basic_shape::ClipPath;
use style::values::computed::Overflow;
use style::values::generics::ClipRectOrAuto;
use wave_dom::{Document, NodeId};

/// Style-derived facts for a fragment, computed once per plan walk and cached as bits.
pub(super) const FACT_FETCHED: u16 = 1 << 0;
pub(super) const FACT_STYLE_PRESENT: u16 = 1 << 1;
pub(super) const FACT_REACHES_OUT: u16 = 1 << 2;
pub(super) const FACT_HAS_OUTLINE: u16 = 1 << 3;
/// Style paints no box decoration, clip or mask; an ordinary box may skip its entry.
pub(super) const FACT_NO_BOX_DECORATION: u16 = 1 << 4;
pub(super) const FACT_FLEX_OR_GRID: u16 = 1 << 5;
pub(super) const FACT_ATOMIC_INLINE: u16 = 1 << 6;
pub(super) const FACT_CLIPS_X: u16 = 1 << 7;
pub(super) const FACT_CLIPS_Y: u16 = 1 << 8;
pub(super) const FACT_ABS_CLIP: u16 = 1 << 9;

pub(crate) fn compute_style_facts(
    cv: &ComputedValues,
    positioned: bool,
    clips_overflow: bool,
) -> u16 {
    use style::values::specified::box_::{DisplayInside, DisplayOutside};
    use DisplayInside as DI;
    let mut facts = FACT_FETCHED | FACT_STYLE_PRESENT;
    let effects = cv.get_effects();
    let outline = crate::style_extract::extract_outline(cv);
    if !effects.box_shadow.0.is_empty()
        || !cv.get_inherited_text().text_shadow.0.is_empty()
        || !effects.filter.0.is_empty()
        || crate::border_image::border_image_outset_reach(cv) > 0.0
    {
        facts |= FACT_REACHES_OUT;
    }
    if outline.is_some() {
        facts |= FACT_HAS_OUTLINE;
    }
    let display = cv.get_box().display;
    if matches!(
        display.inside(),
        DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes
    ) {
        facts |= FACT_FLEX_OR_GRID;
    }
    if display.outside() == DisplayOutside::Inline && display.inside() != DisplayInside::Flow {
        facts |= FACT_ATOMIC_INLINE;
    }
    if clips_overflow {
        if *cv.get_overflow_x() != Overflow::Visible {
            facts |= FACT_CLIPS_X;
        }
        if *cv.get_overflow_y() != Overflow::Visible {
            facts |= FACT_CLIPS_Y;
        }
    }
    if positioned
        && cv.get_box().position.is_absolutely_positioned()
        && matches!(&effects.clip, ClipRectOrAuto::Rect(_))
    {
        facts |= FACT_ABS_CLIP;
    }
    let inside = display.inside();
    let table = matches!(
        inside,
        DI::Table | DI::TableCell | DI::TableRow | DI::TableRowGroup
    ) || matches!(inside, DI::TableHeaderGroup | DI::TableFooterGroup)
        || matches!(inside, DI::TableColumn | DI::TableColumnGroup);
    let border = crate::style_extract::computed_border_widths(cv);
    let no_border = border.top + border.right + border.bottom + border.left <= 0.0;
    let plain = !crate::style_extract::has_background(cv)
        && no_border
        && outline.is_none()
        && effects.box_shadow.0.is_empty()
        && !crate::border_image::has_border_image_source(cv)
        && crate::style_extract::extract_column_rule(cv).is_none()
        && !crate::effects_replaced::has_mask_image(cv)
        && matches!(cv.get_svg().clip_path, ClipPath::None)
        && !table;
    if plain {
        facts |= FACT_NO_BOX_DECORATION;
    }
    facts
}

/// The reach and outline facts the child-index walk reads, without resolving colours or borders.
/// A transparent outline reaches nothing, so its band is the same as if this had not set the bit.
pub(super) fn compute_reach_facts(cv: &ComputedValues) -> u16 {
    let effects = cv.get_effects();
    let mut facts = 0;
    if !effects.box_shadow.0.is_empty()
        || !cv.get_inherited_text().text_shadow.0.is_empty()
        || !effects.filter.0.is_empty()
        || crate::border_image::border_image_outset_reach(cv) > 0.0
    {
        facts |= FACT_REACHES_OUT;
    }
    let outline = cv.get_outline();
    if outline.outline_width.0.to_f32_px() > 0.0 && !outline.outline_style.none_or_hidden() {
        facts |= FACT_HAS_OUTLINE;
    }
    facts
}

/// How far above or below its ink an element draws, or `None` if a filter carries that further.
pub(super) fn vertical_reach(cv: &ComputedValues) -> Option<f32> {
    const BLUR_REACH: f32 = 2.5;
    let effects = cv.get_effects();
    if !effects.filter.0.is_empty() {
        return None;
    }
    let outline = crate::style_extract::extract_outline(cv);
    let mut reach = outline.map_or(0.0, |outline| (outline.offset + outline.width).max(0.0));
    for shadow in effects.box_shadow.0.iter().filter(|shadow| !shadow.inset) {
        let own = shadow.base.vertical.px().abs() + shadow.spread.px().max(0.0);
        reach = reach.max(own + shadow.base.blur.px() * BLUR_REACH);
    }
    for shadow in cv.get_inherited_text().text_shadow.0.iter() {
        reach = reach.max(shadow.vertical.px().abs() + shadow.blur.px() * BLUR_REACH);
    }
    reach = reach.max(crate::border_image::border_image_outset_reach(cv));
    Some(reach)
}

/// Whether a restyle changes how far a box's paint reaches, so the paint index bands are stale.
pub fn paint_reach_changed(old: &ComputedValues, new: &ComputedValues) -> bool {
    let old_text = old.get_inherited_text();
    let new_text = new.get_inherited_text();
    let shadows_differ =
        !std::ptr::eq(old_text, new_text) && old_text.text_shadow.0 != new_text.text_shadow.0;
    let effects_differ = !std::ptr::eq(old.get_effects(), new.get_effects());
    let outline_differs = !std::ptr::eq(old.get_outline(), new.get_outline());
    let border_differs = !std::ptr::eq(old.get_border(), new.get_border());
    if !effects_differ && !outline_differs && !shadows_differ && !border_differs {
        return false;
    }
    compute_reach_facts(old) != compute_reach_facts(new)
        || vertical_reach(old) != vertical_reach(new)
}

pub(super) fn inline_ancestor_has_effects(doc: &Document, node: NodeId) -> bool {
    doc.with_computed_style(node, |cv| {
        cv.get_effects().opacity < 1.0 || crate::backgrounds_text::inline_element_has_effects(cv)
    })
    .unwrap_or(false)
}
