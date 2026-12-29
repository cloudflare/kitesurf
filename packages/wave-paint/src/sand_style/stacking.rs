// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stacking facts, effect scope guards and form-control reads from a Sand style.

use sand::computed::{BlendMode, DisplayMode, OverflowMode, PositionKind, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Piece};
use wave_layout::BoxId;

use super::borders::extract_outline;
use super::effects;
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
    if !effects.box_shadows.is_empty() || !effects.filters.is_empty() || outline.is_some() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rgba8;
    use style::properties::ComputedValues;
    use wave_dom::sand_dom::styled_by_both;

    fn with_case<R>(
        html: &str,
        selector: &str,
        read: impl FnOnce(&StylePool, StyleId, &ComputedValues) -> R,
    ) -> R {
        let (doc, styles) = styled_by_both(html);
        let node = doc.query_selector(doc.root(), selector).unwrap().unwrap();
        let cv = doc.computed_style(node).unwrap();
        let style = styles.style_for(node.index() as usize);
        read(&styles.pool, style, &cv)
    }

    #[test]
    fn style_facts_match_stylo() {
        let cases = [
            ("<div></div>", false, false),
            ("<div style='box-shadow:0 0 2px red'></div>", false, false),
            ("<div style='filter:blur(1px)'></div>", false, false),
            ("<div style='outline:1px solid red'></div>", false, false),
            ("<div style='display:flex'></div>", false, false),
            ("<div style='display:inline-block'></div>", false, false),
            ("<div style='display:inline'></div>", false, false),
            ("<div style='overflow:hidden'></div>", false, true),
            ("<div style='overflow:hidden'></div>", false, false),
            (
                "<div style='position:absolute;clip:rect(0,0,0,0)'></div>",
                true,
                false,
            ),
            (
                "<div style='position:relative;clip:rect(0,0,0,0)'></div>",
                true,
                false,
            ),
        ];
        for (html, positioned, clips_overflow) in cases {
            with_case(html, "div", |pool, style, cv| {
                let actual = compute_style_facts(pool, style, positioned, clips_overflow);
                assert_eq!(
                    actual,
                    crate::stacking::compute_style_facts(cv, positioned, clips_overflow),
                    "{html}"
                );
            });
        }
    }

    #[test]
    fn style_has_effects_matches_stylo() {
        let cases = [
            ("<div></div>", false),
            ("<div style='opacity:1'></div>", false),
            ("<div style='opacity:.5'></div>", false),
            ("<div style='mix-blend-mode:multiply'></div>", false),
            ("<div style='filter:blur(1px)'></div>", false),
            ("<div style='backdrop-filter:blur(2px)'></div>", false),
            ("<div style='clip-path:circle(50%)'></div>", false),
            ("<div style='isolation:isolate'></div>", false),
            ("<div style='will-change:opacity'></div>", false),
            ("<div style='will-change:transform'></div>", false),
            ("<div style='will-change:isolation'></div>", false),
            ("<div style='will-change:clip-path'></div>", false),
        ];
        for (html, has_transform) in cases {
            with_case(html, "div", |pool, style, cv| {
                let actual = style_has_effects(pool, style, has_transform);
                assert_eq!(
                    actual,
                    crate::style_has_effects(cv, has_transform),
                    "{html}"
                );
            });
        }
    }

    #[test]
    fn form_control_reads_match_stylo() {
        let cases = [
            ("<input>", "input"),
            ("<input style='appearance:none'>", "input"),
            ("<input style='appearance:base-select'>", "input"),
            ("<div style='color:red'></div>", "div"),
        ];
        for (html, selector) in cases {
            with_case(html, selector, |pool, style, cv| {
                assert_eq!(
                    draws_native_box(pool, Some(style)),
                    crate::draws_native_box(Some(cv))
                );
                assert_eq!(
                    control_text_color(pool, Some(style)),
                    crate::control_text_color(Some(cv))
                );
            });
        }
        with_case("<div></div>", "div", |pool, _, _| {
            assert!(!draws_native_box(pool, None));
            assert_eq!(control_text_color(pool, None), Rgba8::BLACK);
        });
    }

    #[test]
    fn effect_scope_guard_checks_style() {
        let (doc, styles) = styled_by_both(
            "<div></div><div style='opacity:.5'></div><div style='opacity:0'></div>",
        );
        let mut text = wave_text::TextContext::new();
        let mut layout = wave_layout::LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let view = layout.view();
        let nodes = doc.query_selector_all(doc.root(), "div").unwrap();
        let origin = PhysicalPoint { x: 0.0, y: 0.0 };
        let mut sink = crate::NullSink;
        let mut guard = |node| {
            let piece = view.first_piece(node).unwrap();
            let style = styles.style_for(node.index() as usize);
            push_effect_scope(
                &styles.pool,
                style,
                &doc,
                view,
                piece,
                origin,
                None,
                None,
                &mut sink,
            )
        };
        assert_eq!(guard(nodes[0]), Some(ActiveEffectGuard::default()));
        let faded = guard(nodes[1]).unwrap();
        assert_ne!(faded, ActiveEffectGuard::default());
        assert!(guard(nodes[2]).is_none());
    }
}
