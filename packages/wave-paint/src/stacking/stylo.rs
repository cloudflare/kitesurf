// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style-derived stacking facts; the one module that reads Stylo computed values.
use style::properties::ComputedValues;
use style::values::computed::Overflow;
use style::values::generics::ClipRectOrAuto;
use wave_dom::{Document, NodeId};

/// Style-derived facts for a fragment, computed once per plan walk and cached as bits.
pub(super) const FACT_FETCHED: u16 = 1 << 0;
pub(super) const FACT_STYLE_PRESENT: u16 = 1 << 1;
pub(super) const FACT_REACHES_OUT: u16 = 1 << 2;
pub(super) const FACT_HAS_OUTLINE: u16 = 1 << 3;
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
    let mut facts = FACT_FETCHED | FACT_STYLE_PRESENT;
    let effects = cv.get_effects();
    let outline = crate::style_extract::extract_outline(cv);
    if !effects.box_shadow.0.is_empty() || !effects.filter.0.is_empty() || outline.is_some() {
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
    facts
}

pub(super) fn inline_ancestor_has_effects(doc: &Document, node: NodeId) -> bool {
    doc.with_computed_style(node, |cv| {
        cv.get_effects().opacity < 1.0 || crate::backgrounds_text::inline_element_has_effects(cv)
    })
    .unwrap_or(false)
}
