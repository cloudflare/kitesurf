// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The display list builder and its paint walk with scope markers.
use wave_dom::{Document, NodeId};
use wave_layout::fragment::FragmentTree;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Piece, Rounded};

use crate::backgrounds_text;
use crate::borders_shadows;
use crate::box_styles::{BoxStyles, PseudoBox};
use crate::canvas::{canvas_background, element_child};
use crate::effects_replaced;
use crate::fragment::paint_fragment_entry;
use crate::selected_text;
use crate::sink::{ClipShape, PaintGlyph, PaintResourceProvider, PaintSink, Rgba8};
use crate::stacking;
use crate::style_extract;
use crate::transforms;
use crate::{local_to_abs, style_has_effects};

/// Retained glyph scratch capacity above this glyph count is released after a paint.
const PAINT_SCRATCH_KEEP: usize = 1024;

/// Top-level paint coordinator over a laid-out `LayoutView`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayListBuilder {
    omit_background: bool,
    glyph_scratch: Vec<PaintGlyph>,
    line_scratch: backgrounds_text::LineScratch,
    frames: Vec<ActiveFrame>,
    plan: stacking::StackingPlan,
}

impl DisplayListBuilder {
    /// Create a display list builder with the default settings.
    pub fn new() -> Self {
        Self {
            omit_background: false,
            glyph_scratch: Vec::new(),
            line_scratch: backgrounds_text::LineScratch::default(),
            frames: Vec::new(),
            plan: stacking::StackingPlan::default(),
        }
    }

    /// Skip the fallback opaque white viewport fill painted before canvas backgrounds.
    pub fn set_omit_background(&mut self, omit: bool) {
        self.omit_background = omit;
    }

    /// Paint a laid-out `FragmentTree` into `sink` in CSS Appendix E stacking order.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_document<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
    ) -> &stacking::StackingPlan {
        self.paint_document_inner(doc, fragments, scroll, viewport_clip, sink, None, None)
    }

    /// Paint with host-supplied resources for replaced elements and backgrounds.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn paint_document_with_resources<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
    ) -> &stacking::StackingPlan {
        self.paint_document_inner(doc, fragments, scroll, viewport_clip, sink, resources, None)
    }

    /// Paint with host-supplied resources, reusing style facts kept across the pages of a print.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_document_with_resources_cached<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
        cache: &mut stacking::PlanStyleCache,
    ) -> &stacking::StackingPlan {
        self.paint_document_inner(
            doc,
            fragments,
            scroll,
            viewport_clip,
            sink,
            resources,
            Some(cache),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn paint_document_inner<S: PaintSink>(
        &mut self,
        doc: &Document,
        fragments: &FragmentTree,
        scroll: &wave_layout::query::ScrollState,
        viewport_clip: PhysicalRect,
        sink: &mut S,
        resources: Option<&dyn PaintResourceProvider>,
        cache: Option<&mut stacking::PlanStyleCache>,
    ) -> &stacking::StackingPlan {
        let view = LayoutView::for_paint(fragments);
        let styles = BoxStyles::new(doc, resources);
        let clip_radii = |piece: Piece| -> [borders_shadows::CornerRadius; 4] {
            let radii = view.border_box(piece).and_then(|Rounded(border)| {
                styles.with_style(view, piece, |cv| {
                    style_extract::padding_clip_elliptical_radii(cv, border)
                })
            });
            radii.unwrap_or([borders_shadows::CornerRadius::ZERO; 4])
        };
        let root_scroll = view.root_piece().map_or(PhysicalPoint::default(), |root| {
            view.scroll_offset_in(scroll, root)
        });
        let mut plan = std::mem::take(&mut self.plan);
        stacking::build_stacking_plan_into(
            &mut plan,
            view,
            scroll,
            viewport_clip,
            Some(styles),
            &clip_radii,
            cache,
        );
        sink.set_viewport_scroll(root_scroll.x, root_scroll.y);
        if !self.omit_background {
            sink.fill_rect(viewport_clip, Rgba8::WHITE);
        }
        let mut canvas = canvas_background(doc, view, viewport_clip, root_scroll, resources);
        let propagated_node = canvas.as_ref().map(|(node, _)| *node);
        let html_fragment =
            element_child(doc, doc.root(), "html").and_then(|html| view.own_pieces(html).next());
        let canvas_entry = html_fragment.and_then(|fragment| {
            plan.scope_markers
                .iter()
                .find_map(|marker| match marker.kind {
                    stacking::ScopeMarkerKind::BeginEffectScope {
                        piece,
                        node_id: None,
                        ..
                    } if piece == fragment => Some(marker.entry_index as usize),
                    _ => None,
                })
        });
        let paint_canvas =
            |sink: &mut S,
             canvas: &mut Option<(NodeId, Vec<backgrounds_text::BackgroundLayer>)>| {
                let Some((node, layers)) = canvas.take() else {
                    return;
                };
                if !layers.is_empty() {
                    backgrounds_text::paint_backgrounds(
                        sink,
                        Some(node),
                        viewport_clip,
                        [borders_shadows::CornerRadius::ZERO; 4],
                        viewport_clip,
                        &layers,
                    );
                }
            };
        let mut canvas_painted = false;
        if canvas_entry.is_none() {
            paint_canvas(sink, &mut canvas);
            canvas_painted = true;
        }
        self.glyph_scratch.clear();
        let selection = selected_text::SelectedTexts::of(doc);
        self.frames.clear();
        let frames = &mut self.frames;
        let mut suppressed_depth: u32 = 0;
        let mut marker_index = 0usize;
        for (index, entry) in plan.entries.iter().enumerate() {
            while marker_index < plan.scope_markers.len()
                && plan.scope_markers[marker_index].entry_index as usize <= index
            {
                apply_scope_marker(
                    plan.scope_markers[marker_index],
                    styles,
                    view,
                    sink,
                    &mut *frames,
                    &mut suppressed_depth,
                );
                marker_index += 1;
            }
            if !canvas_painted && canvas_entry == Some(index) {
                canvas_painted = true;
                if suppressed_depth == 0 {
                    paint_canvas(sink, &mut canvas);
                }
            }
            if suppressed_depth > 0 {
                continue;
            }
            let piece = entry.piece;
            let Some(Rounded(border)) = view.border_box(piece) else {
                continue;
            };
            let pseudo = styles.pseudo(view, piece);
            let element_style = if pseudo.is_none() {
                view.node(piece).and_then(|nid| doc.computed_style(nid))
            } else {
                None
            };
            let style = match &pseudo {
                Some(pseudo) => Some(&*pseudo.style),
                None => element_style.as_deref(),
            };
            let bounds = PhysicalRect {
                x: entry.abs_origin.x,
                y: entry.abs_origin.y,
                width: border.width,
                height: border.height,
            };
            let mut clip = entry.clip_rect.unwrap_or(viewport_clip);
            if entry.transformed {
                let x0 = clip.x.min(bounds.x);
                let y0 = clip.y.min(bounds.y);
                let x1 = (clip.x + clip.width).max(bounds.x + bounds.width);
                let y1 = (clip.y + clip.height).max(bounds.y + bounds.height);
                clip = PhysicalRect {
                    x: x0,
                    y: y0,
                    width: (x1 - x0).max(0.0),
                    height: (y1 - y0).max(0.0),
                };
            }
            if let Some(pseudo) = &pseudo {
                let mask = pseudo_mask(pseudo, view, piece, bounds, resources);
                sink.begin_pseudo(pseudo.origin, mask);
            }
            paint_fragment_entry(
                sink,
                doc,
                view,
                piece,
                entry,
                clip,
                scroll,
                style,
                pseudo.as_ref().map(|pseudo| pseudo.origin),
                propagated_node,
                resources,
                selection.as_ref(),
                &mut self.glyph_scratch,
                &mut self.line_scratch,
            );
            if pseudo.is_some() {
                sink.end_pseudo();
            }
        }
        while marker_index < plan.scope_markers.len() {
            apply_scope_marker(
                plan.scope_markers[marker_index],
                styles,
                view,
                sink,
                &mut *frames,
                &mut suppressed_depth,
            );
            marker_index += 1;
        }
        if !canvas_painted {
            paint_canvas(sink, &mut canvas);
        }
        debug_assert!(frames.is_empty());
        self.trim_scratch();
        self.plan = plan;
        &self.plan
    }

    /// Release transient paint scratch state.
    pub fn release_scratch(&mut self) {
        self.glyph_scratch = Vec::new();
        self.line_scratch = backgrounds_text::LineScratch::default();
    }

    fn trim_scratch(&mut self) {
        if self.glyph_scratch.capacity() > PAINT_SCRATCH_KEEP {
            self.glyph_scratch = Vec::new();
        } else {
            self.glyph_scratch.clear();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ActiveFrame {
    EffectApplied(effects_replaced::ActiveEffectGuard),
    EffectSuppressed,
    Clip,
}

pub(super) fn clip_shape_for_radii(
    rect: PhysicalRect,
    radii: [borders_shadows::CornerRadius; 4],
) -> ClipShape {
    if radii.iter().all(|radius| radius.is_zero()) {
        return ClipShape::Rect(rect);
    }
    if radii
        .iter()
        .all(|radius| (radius.rx - radius.ry).abs() <= f32::EPSILON)
    {
        return ClipShape::RoundedRect {
            rect,
            radii: radii.map(|radius| radius.rx.max(0.0)),
        };
    }
    ClipShape::RoundedRectElliptical { rect, radii }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn apply_scope_marker<S: PaintSink>(
    marker: stacking::ScopeMarker,
    styles: BoxStyles<'_>,
    view: LayoutView,
    sink: &mut S,
    frames: &mut Vec<ActiveFrame>,
    suppressed_depth: &mut u32,
) {
    match marker.kind {
        stacking::ScopeMarkerKind::BeginEffectScope {
            piece,
            abs_origin,
            node_id,
            border_rect,
        } => {
            if *suppressed_depth > 0 {
                frames.push(ActiveFrame::EffectSuppressed);
                *suppressed_depth += 1;
                return;
            }
            match begin_effect_scope(styles, view, piece, abs_origin, node_id, border_rect, sink) {
                Some(guard) => frames.push(ActiveFrame::EffectApplied(guard)),
                None => {
                    frames.push(ActiveFrame::EffectSuppressed);
                    *suppressed_depth += 1;
                }
            }
        }
        stacking::ScopeMarkerKind::EndEffectScope { .. } => match frames.pop() {
            Some(ActiveFrame::EffectApplied(guard)) => {
                effects_replaced::pop_effects(sink, guard);
            }
            Some(ActiveFrame::EffectSuppressed) => {
                *suppressed_depth = suppressed_depth.saturating_sub(1);
            }
            Some(ActiveFrame::Clip) | None => {}
        },
        stacking::ScopeMarkerKind::BeginClip { rect, radii, .. } => {
            sink.push_clip(clip_shape_for_radii(rect, radii));
            frames.push(ActiveFrame::Clip);
        }
        stacking::ScopeMarkerKind::EndClip { .. } => {
            if matches!(frames.pop(), Some(ActiveFrame::Clip)) {
                sink.pop_clip();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn begin_effect_scope<S: PaintSink>(
    styles: BoxStyles<'_>,
    view: LayoutView,
    piece: Piece,
    abs_origin: PhysicalPoint,
    node_override: Option<NodeId>,
    border_rect_override: Option<PhysicalRect>,
    sink: &mut S,
) -> Option<effects_replaced::ActiveEffectGuard> {
    if !view.contains(piece) {
        return Some(effects_replaced::ActiveEffectGuard::default());
    }
    let node = view.node(piece);
    let doc = styles.doc;
    let foreign_anchor = node_override.is_some() && node != node_override;
    let has_transform =
        border_rect_override.is_none() && !foreign_anchor && view.transform(piece).is_some();
    let push = |cv: &style::properties::ComputedValues| {
        if !style_has_effects(cv, has_transform) {
            return Some(effects_replaced::ActiveEffectGuard::default());
        }
        let mut spec = match border_rect_override {
            Some(rect) => style_extract::extract_effect_spec_with_border_rect(cv, doc, rect),
            None => style_extract::extract_effect_spec(cv, doc, view, piece, abs_origin),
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
        let singular = spec
            .transform
            .is_some_and(transforms::transform_is_singular);
        if spec.opacity <= 0.0 || singular {
            None
        } else {
            Some(effects_replaced::push_effects(sink, &spec))
        }
    };
    let pushed = match node_override {
        Some(node) => doc.with_computed_style(node, push),
        None => styles.with_style(view, piece, push),
    };
    pushed.unwrap_or(Some(effects_replaced::ActiveEffectGuard::default()))
}

/// The mask of a pseudo-element's own box. The sink finds an element's mask by its node, which
/// this box does not have.
fn pseudo_mask(
    pseudo: &PseudoBox,
    view: LayoutView,
    piece: Piece,
    bounds: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<effects_replaced::MaskSpec> {
    if !effects_replaced::has_mask_image(&pseudo.style) {
        return None;
    }
    let origin = PhysicalPoint {
        x: bounds.x,
        y: bounds.y,
    };
    let Rounded(border_rect) = view.border_box(piece)?;
    let Rounded(padding_rect) = view.padding_box(piece)?;
    let Rounded(content_rect) = view.content_box(piece)?;
    let edges = view.edges(piece)?;
    effects_replaced::extract_mask_spec(
        &pseudo.style,
        Some(pseudo.origin),
        bounds,
        local_to_abs(padding_rect, border_rect, origin),
        local_to_abs(content_rect, border_rect, origin),
        style_extract::border_radii(&pseudo.style, bounds),
        edges.border,
        edges.padding,
        resources,
    )
}
