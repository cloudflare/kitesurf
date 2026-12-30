// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stacking facts, effect scope guards and form-control reads from a Sand style.

use sand::cascade::DocumentStyles;
use sand::computed::{BlendMode, DisplayMode, OverflowMode, PositionKind, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Piece, Rounded};
use wave_layout::BoxId;

use super::backgrounds::has_background;
use super::borders::{computed_border_widths, extract_column_rule, extract_outline};
use super::effects;
use super::inline_text::inline_element_has_effects;
use super::interaction::clip_path;
use super::masks::{has_border_image_source, has_mask_image};
use crate::effects_replaced::{push_effects, ActiveEffectGuard};
use crate::style_extract::transform_is_singular;
use crate::PaintSink;

pub use super::tables::{control_text_color, draws_native_box};

/// What style facts depend on: the Sand style, the fragment flags, and for a pseudo its box
/// and origin. A reused fragment id with another key recomputes its facts.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct StyleKey {
    style: StyleId,
    box_id: u32,
    origin: u32,
    positioned: bool,
    clips_overflow: bool,
}

impl StyleKey {
    pub fn element(style: StyleId, positioned: bool, clips_overflow: bool) -> Self {
        Self {
            style,
            box_id: 0,
            origin: 0,
            positioned,
            clips_overflow,
        }
    }

    pub fn pseudo(box_id: BoxId, origin: NodeId, positioned: bool, clips_overflow: bool) -> Self {
        Self {
            style: StyleId::INITIAL,
            box_id: box_id.index() + 1,
            origin: origin.raw(),
            positioned,
            clips_overflow,
        }
    }
}

/// Style-derived facts for a fragment, computed once per plan walk and cached as bits.
pub const FACT_FETCHED: u16 = 1 << 0;
pub const FACT_STYLE_PRESENT: u16 = 1 << 1;
pub const FACT_REACHES_OUT: u16 = 1 << 2;
pub const FACT_HAS_OUTLINE: u16 = 1 << 3;
/// Style paints no box decoration, clip or mask; an ordinary box may skip its entry.
pub const FACT_NO_BOX_DECORATION: u16 = 1 << 4;
pub const FACT_FLEX_OR_GRID: u16 = 1 << 5;
pub const FACT_ATOMIC_INLINE: u16 = 1 << 6;
pub const FACT_CLIPS_X: u16 = 1 << 7;
pub const FACT_CLIPS_Y: u16 = 1 << 8;
pub const FACT_ABS_CLIP: u16 = 1 << 9;

fn is_flex_or_grid(display: DisplayMode) -> bool {
    matches!(
        display,
        DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid
    )
}

/// Stylo's inline-level display with a non-flow inside; Sand has no `grid-lanes`.
fn is_atomic_inline(display: DisplayMode) -> bool {
    matches!(
        display,
        DisplayMode::InlineBlock
            | DisplayMode::InlineFlex
            | DisplayMode::InlineGrid
            | DisplayMode::InlineTable
            | DisplayMode::Ruby
            | DisplayMode::InlineFlowRootListItem
    )
}

/// Style facts of `style`, matching the Stylo computation for the same element.
pub fn compute_style_facts(
    pool: &StylePool,
    style: StyleId,
    positioned: bool,
    clips_overflow: bool,
) -> u16 {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let effects = pool.effects(paint.effects);
    let mut facts = FACT_FETCHED | FACT_STYLE_PRESENT;
    let outline = extract_outline(pool, style);
    if !effects.box_shadows.is_empty()
        || !effects.text_shadows.is_empty()
        || !effects.filters.is_empty()
        || outline.is_some()
    {
        facts |= FACT_REACHES_OUT;
    }
    if outline.is_some() {
        facts |= FACT_HAS_OUTLINE;
    }
    if is_flex_or_grid(box_.display) {
        facts |= FACT_FLEX_OR_GRID;
    }
    if is_atomic_inline(box_.display) {
        facts |= FACT_ATOMIC_INLINE;
    }
    if clips_overflow {
        if box_.overflow_x != OverflowMode::Visible {
            facts |= FACT_CLIPS_X;
        }
        if box_.overflow_y != OverflowMode::Visible {
            facts |= FACT_CLIPS_Y;
        }
    }
    if positioned
        && matches!(box_.position, PositionKind::Absolute | PositionKind::Fixed)
        && matches!(
            pool.ext_value(box_.ext, PropertyId::Clip),
            Some(ExtValue::Func { name: "rect", .. })
        )
    {
        facts |= FACT_ABS_CLIP;
    }
    let border = computed_border_widths(pool, style);
    let is_plain = !has_background(pool, style)
        && border.top + border.right + border.bottom + border.left <= 0.0
        && outline.is_none()
        && effects.box_shadows.is_empty()
        && !has_border_image_source(pool, style)
        && !has_mask_image(pool, style)
        && extract_column_rule(pool, style).is_none()
        && clip_path(pool, style).is_none()
        && box_.display != DisplayMode::TableCell
        && !super::tables::is_table_style(pool, style)
        && !super::tables::is_separated_borderless_table_part(pool, style);
    if is_plain {
        facts |= FACT_NO_BOX_DECORATION;
    }
    facts
}

/// Whether `style` needs an effect scope; `has_transform` is the layout transform flag.
pub fn style_has_effects(pool: &StylePool, style: StyleId, has_transform: bool) -> bool {
    if has_transform {
        return true;
    }
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let effects = pool.effects(paint.effects);
    paint.opacity < 1.0
        || paint.mix_blend_mode != BlendMode::Normal
        || !effects.filters.is_empty()
        || !wave_layout::sand_style::is_none(pool.ext_value(box_.ext, PropertyId::BackdropFilter))
        || effects.clip_path.is_some()
        || effects::isolates(pool, style)
}

/// Push the effect scope of `style` for a fragment, mirroring `begin_effect_scope`.
#[allow(clippy::too_many_arguments)]
pub fn push_effect_scope<S: PaintSink>(
    pool: &StylePool,
    style: StyleId,
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    abs_origin: PhysicalPoint,
    node_override: Option<NodeId>,
    border_rect_override: Option<PhysicalRect>,
    sink: &mut S,
) -> Option<ActiveEffectGuard> {
    let node = view.node(piece);
    let foreign_anchor = node_override.is_some() && node != node_override;
    let has_transform =
        border_rect_override.is_none() && !foreign_anchor && view.transform(piece).is_some();
    if !style_has_effects(pool, style, has_transform) {
        return Some(ActiveEffectGuard::default());
    }
    let mut spec = match border_rect_override {
        Some(rect) => effects::extract_effect_spec_with_border_rect(pool, style, doc, rect),
        None => effects::extract_effect_spec(pool, style, doc, view, piece, abs_origin),
    };
    if foreign_anchor {
        spec.transform = None;
    }
    // The root element has no backdrop to filter, and a backdrop layer here would clip
    // the canvas background, which paints inside this scope, to the root's border box.
    let node = node_override.or(node);
    if !spec.backdrop_filters.is_empty()
        && node.and_then(|node| doc.links(node)?.parent) == Some(doc.root())
    {
        spec.backdrop_filters.clear();
    }
    let singular = spec.transform.is_some_and(transform_is_singular);
    if spec.opacity <= 0.0 || singular {
        None
    } else {
        Some(push_effects(sink, &spec))
    }
}

pub fn resolve_legacy_clip(
    pool: &StylePool,
    style: StyleId,
    view: LayoutView,
    id: Piece,
    origin: PhysicalPoint,
) -> Option<PhysicalRect> {
    let clip = pool.ext_value(pool.get(style).ext, PropertyId::Clip);
    let Some(ExtValue::Func { name: "rect", args }) = clip else {
        return None;
    };
    let ExtValue::List { items, .. } = args.as_ref() else {
        return None;
    };
    let [top, right, bottom, left] = items.as_ref() else {
        return None;
    };
    let resolve = |component: &ExtValue, fallback: f32| match component {
        ExtValue::Keyword("auto") => Some(fallback),
        ExtValue::Px(px) => Some(*px),
        _ => None,
    };
    let Rounded(border) = view.border_box(id)?;
    let left = resolve(left, 0.0)?;
    let top = resolve(top, 0.0)?;
    let right = resolve(right, border.width)?.max(left);
    let bottom = resolve(bottom, border.height)?.max(top);
    Some(PhysicalRect {
        x: origin.x + left,
        y: origin.y + top,
        width: right - left,
        height: bottom - top,
    })
}

pub fn has_clip_path(pool: &StylePool, style: StyleId) -> bool {
    clip_path(pool, style).is_some()
}

pub fn column_box_is_plain(
    pool: &StylePool,
    style: StyleId,
    doc: &Document,
    border_rect: PhysicalRect,
) -> bool {
    let spec = effects::extract_effect_spec_with_border_rect(pool, style, doc, border_rect);
    let bits = compute_style_facts(pool, style, false, false);
    bits & FACT_NO_BOX_DECORATION != 0
        && bits & FACT_REACHES_OUT == 0
        && spec.backdrop_filters.is_empty()
        && spec.opacity >= 1.0
        && spec.blend_mode == crate::BlendModeKind::Normal
        && !spec.isolation
        && spec.border_radii.iter().all(|r| *r <= 0.0)
        && pool.get(style).display == DisplayMode::Block
}

pub fn inline_ancestor_has_effects(styles: &DocumentStyles, node: NodeId) -> bool {
    let pool = &styles.pool;
    let style = styles.style_for(node.index() as usize);
    pool.paint(pool.get(style).paint).opacity < 1.0 || inline_element_has_effects(pool, style)
}

#[cfg(test)]
mod tests;
