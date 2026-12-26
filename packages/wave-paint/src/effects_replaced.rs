// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS compositing effects and replaced-element painting.

use crate::backgrounds_text::{linear_gradient_endpoints, BackgroundLayer};
use crate::borders_shadows::CornerRadius;
use crate::style_extract::resolve_color;
use crate::{
    BlendModeKind, ClipShape, FilterOp, GradientSpace, GradientStop, PaintPartKind,
    PaintResourceProvider, PaintSink,
};
use style::color::AbsoluteColor;
use style::properties::ComputedValues;
use style::values::computed::image::LineDirection;
use style::values::computed::url::ComputedUrl;
use style::values::computed::{
    BackgroundClip, BackgroundOrigin, BackgroundRepeat, BackgroundSize, Color, Image, Length,
    LengthPercentage, MaskComposite, MaskMode, NonNegativeLengthPercentage, Percentage,
};
use style::values::generics::image::{
    Circle, Ellipse, EndingShape, GradientFlags, GradientItem, ShapeExtent,
};
use style::values::generics::length::GenericLengthPercentageOrAuto;
use style::values::specified::background::BackgroundRepeatKeyword;
use style::values::specified::position::{HorizontalPositionKeyword, VerticalPositionKeyword};
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};

/// Effect and clip state applied around an element's paint operations.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectLayerSpec {
    pub transform: Option<[f64; 6]>,
    pub clip_path: Option<ClipShape>,
    pub filters: Vec<FilterOp>,
    pub backdrop_filters: Vec<FilterOp>,
    pub border_rect: PhysicalRect,
    pub border_radii: [f32; 4],
    /// Visual bounds of the filtered content, or `None` for an unbounded layer.
    pub filter_bounds: Option<PhysicalRect>,
    pub opacity: f32,
    pub blend_mode: BlendModeKind,
    pub isolation: bool,
}

impl Default for EffectLayerSpec {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            blend_mode: BlendModeKind::Normal,
            filters: Vec::new(),
            backdrop_filters: Vec::new(),
            clip_path: None,
            isolation: false,
            transform: None,
            border_rect: PhysicalRect::default(),
            border_radii: [0.0; 4],
            filter_bounds: None,
        }
    }
}

/// Tracks the effects pushed by [`push_effects`] for balanced teardown.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ActiveEffectGuard {
    pushed_transform: bool,
    pushed_filter: bool,
    pushed_clip: bool,
    pushed_layer: bool,
}

/// Project a column-major 4x4 CSS matrix onto the 2D affine plane.
#[must_use]
pub fn project_matrix3d_to_affine(m: [f64; 16]) -> Option<[f64; 6]> {
    const PERSPECTIVE_X: usize = 3;
    const PERSPECTIVE_Y: usize = 7;
    const PERSPECTIVE_W: usize = 15;
    if m[PERSPECTIVE_X] != 0.0 || m[PERSPECTIVE_Y] != 0.0 {
        return None;
    }
    let w = m[PERSPECTIVE_W];
    if !w.is_finite() || w == 0.0 {
        return None;
    }
    let inv_w = 1.0 / w;
    let affine = [
        m[0] * inv_w,
        m[1] * inv_w,
        m[4] * inv_w,
        m[5] * inv_w,
        m[12] * inv_w,
        m[13] * inv_w,
    ];
    if !affine.iter().all(|value| value.is_finite()) {
        return None;
    }
    let det = affine[0] * affine[3] - affine[1] * affine[2];
    if !det.is_finite() || det == 0.0 {
        return None;
    }
    Some(affine)
}

/// Whether `m` is the no-op 5x4 identity color matrix.
#[must_use]
pub fn color_matrix_is_identity(m: &[f32; 20]) -> bool {
    const IDENTITY: [f32; 20] = [
        1.0, 0.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0, 0.0, //
    ];
    *m == IDENTITY
}

fn has_effective_filters(filters: &[FilterOp]) -> bool {
    filters.iter().any(|filter| match filter {
        FilterOp::ColorMatrix(matrix) => !color_matrix_is_identity(matrix),
        FilterOp::GaussianBlur(_) | FilterOp::DropShadow { .. } => true,
    })
}

fn filter_reach(filters: &[FilterOp]) -> f32 {
    filters
        .iter()
        .map(|filter| match *filter {
            FilterOp::GaussianBlur(std_dev) => (std_dev * 3.0).max(0.0),
            FilterOp::DropShadow { dx, dy, blur, .. } => {
                (dx.abs() + dy.abs() + blur * 3.0).max(0.0)
            }
            FilterOp::ColorMatrix(_) => 0.0,
        })
        .filter(|reach| reach.is_finite())
        .sum()
}

fn finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        fallback
    }
}

fn expanded_filter_clip(rect: PhysicalRect, filters: &[FilterOp]) -> ClipShape {
    let reach = filter_reach(filters);
    let width = finite(rect.width, 0.0).max(0.0);
    let height = finite(rect.height, 0.0).max(0.0);
    ClipShape::Rect(PhysicalRect {
        x: finite(rect.x, 0.0) - reach,
        y: finite(rect.y, 0.0) - reach,
        width: width + reach * 2.0,
        height: height + reach * 2.0,
    })
}

/// Push an element's transform, clip, backdrop, and opacity/blend effects.
pub fn push_effects<S: PaintSink>(
    sink: &mut S,
    spec: &EffectLayerSpec,
    layer_budget_remaining: &mut usize,
) -> ActiveEffectGuard {
    let mut guard = ActiveEffectGuard::default();
    if let Some(matrix) = spec.transform {
        sink.push_transform(matrix);
        guard.pushed_transform = true;
    }
    if let Some(clip) = &spec.clip_path {
        sink.push_clip(clip.clone());
        guard.pushed_clip = true;
    }
    let has_filters = has_effective_filters(&spec.filters);
    let has_backdrop = !spec.backdrop_filters.is_empty();
    let alpha = spec.opacity.clamp(0.0, 1.0);
    // The outermost layer blends with the page, so a filter layer carries the blend mode. It also
    // carries the opacity, unless the filtered backdrop has to be drawn inside it first.
    let filter_alpha = if has_backdrop { 1.0 } else { alpha };
    if has_filters && *layer_budget_remaining > 0 {
        *layer_budget_remaining -= 1;
        let layer_clip = spec
            .filter_bounds
            .map(|rect| expanded_filter_clip(rect, &spec.filters));
        sink.push_layer_filter(&spec.filters);
        sink.push_layer(spec.blend_mode, filter_alpha, layer_clip);
        guard.pushed_filter = true;
    }
    if has_backdrop {
        let clip = ClipShape::RoundedRect {
            rect: spec.border_rect,
            radii: spec.border_radii,
        };
        sink.push_backdrop_filter(clip, &spec.backdrop_filters);
        // The backdrop layer is self-contained; pop it before the element paints so its
        // border-box clip limits only the filtered backdrop, not the element's children.
        sink.pop_backdrop_filter();
    }
    let needs_layer = if guard.pushed_filter {
        has_backdrop
    } else {
        spec.opacity < 1.0
            || spec.blend_mode != BlendModeKind::Normal
            || spec.isolation
            || spec.clip_path.is_some()
            || has_backdrop
    };
    if needs_layer && *layer_budget_remaining > 0 {
        *layer_budget_remaining -= 1;
        let blend_mode = if guard.pushed_filter {
            BlendModeKind::Normal
        } else {
            spec.blend_mode
        };
        let isolation_only = alpha >= 1.0 && blend_mode == BlendModeKind::Normal;
        if isolation_only {
            sink.push_isolation_layer();
        } else {
            sink.push_layer(blend_mode, alpha, None);
        }
        guard.pushed_layer = true;
    }
    guard
}

/// Pop effects pushed by [`push_effects`] in reverse order and restore budget.
pub fn pop_effects<S: PaintSink>(
    sink: &mut S,
    guard: ActiveEffectGuard,
    layer_budget_remaining: &mut usize,
) {
    if guard.pushed_layer {
        sink.pop_layer();
        *layer_budget_remaining = (*layer_budget_remaining).saturating_add(1);
    }
    if guard.pushed_filter {
        sink.pop_layer();
        *layer_budget_remaining = (*layer_budget_remaining).saturating_add(1);
    }
    if guard.pushed_clip {
        sink.pop_clip();
    }
    if guard.pushed_transform {
        sink.pop_transform();
    }
}

/// CSS `object-fit` keyword.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ObjectFit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

/// Default `object-position` of 50% 50%.
#[must_use]
pub fn default_object_position() -> [LengthPercentage; 2] {
    let center = LengthPercentage::new_percent(Percentage(0.5));
    [center.clone(), center]
}

fn resolve_object_axis(position: &LengthPercentage, basis: f32) -> f32 {
    let value = position.resolve(Length::new(basis)).px();
    finite(value, basis * 0.5)
}

/// Compute the concrete object rectangle for `object-fit` and `object-position`.
#[must_use]
pub fn compute_object_fit_rect_with_position(
    content_box: PhysicalRect,
    natural_w: f32,
    natural_h: f32,
    fit: ObjectFit,
    object_position: [LengthPercentage; 2],
) -> PhysicalRect {
    if !natural_w.is_finite() || !natural_h.is_finite() || natural_w <= 0.0 || natural_h <= 0.0 {
        return content_box;
    }
    let scale_x = content_box.width / natural_w;
    let scale_y = content_box.height / natural_h;
    let contain_scale = scale_x.min(scale_y);
    let scale = match fit {
        ObjectFit::Fill => 0.0,
        ObjectFit::Contain => contain_scale,
        ObjectFit::Cover => scale_x.max(scale_y),
        ObjectFit::None => 1.0,
        ObjectFit::ScaleDown => contain_scale.min(1.0),
    };
    let (width, height) = match fit {
        ObjectFit::Fill => (content_box.width, content_box.height),
        _ => (natural_w * scale, natural_h * scale),
    };
    let free_x = content_box.width - width;
    let free_y = content_box.height - height;
    PhysicalRect {
        x: content_box.x + resolve_object_axis(&object_position[0], free_x),
        y: content_box.y + resolve_object_axis(&object_position[1], free_y),
        width,
        height,
    }
}

/// Compute the concrete object rectangle for `object-fit` inside `content_box`.
#[must_use]
pub fn compute_object_fit_rect(
    content_box: PhysicalRect,
    natural_w: f32,
    natural_h: f32,
    fit: ObjectFit,
) -> PhysicalRect {
    compute_object_fit_rect_with_position(
        content_box,
        natural_w,
        natural_h,
        fit,
        default_object_position(),
    )
}

/// Build the rounded clip for replaced content when `border-radius` is non-zero.
#[must_use]
pub fn replaced_clip_shape(
    border_rect: PhysicalRect,
    radii: [CornerRadius; 4],
) -> Option<ClipShape> {
    if radii.iter().all(|r| r.is_zero()) {
        return None;
    }
    if radii.iter().all(|r| (r.rx - r.ry).abs() <= f32::EPSILON) {
        return Some(ClipShape::RoundedRect {
            rect: border_rect,
            radii: radii.map(|r| r.rx.max(0.0)),
        });
    }
    Some(ClipShape::RoundedRectElliptical {
        rect: border_rect,
        radii,
    })
}

/// Build a content-box clip for replaced SVG/img overflow when either axis clips.
#[must_use]
pub fn replaced_overflow_clip_shape(
    content_box: PhysicalRect,
    clip_x: bool,
    clip_y: bool,
) -> Option<ClipShape> {
    const UNCLIPPED_REACH: f32 = 1.0e6;
    if !clip_x && !clip_y {
        return None;
    }
    let (x, width) = if clip_x {
        (content_box.x, content_box.width.max(0.0))
    } else {
        (-UNCLIPPED_REACH, UNCLIPPED_REACH * 2.0)
    };
    let (y, height) = if clip_y {
        (content_box.y, content_box.height.max(0.0))
    } else {
        (-UNCLIPPED_REACH, UNCLIPPED_REACH * 2.0)
    };
    Some(ClipShape::Rect(PhysicalRect {
        x,
        y,
        width,
        height,
    }))
}

fn rect_overflows(rect: PhysicalRect, bounds: PhysicalRect) -> bool {
    rect.x < bounds.x
        || rect.y < bounds.y
        || rect.x + rect.width > bounds.x + bounds.width
        || rect.y + rect.height > bounds.y + bounds.height
}

/// Paint a replaced image with `object-fit` and `object-position` geometry.
#[allow(clippy::too_many_arguments)]
pub fn paint_replaced_image_with_position<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    content_box: PhysicalRect,
    natural_w: f32,
    natural_h: f32,
    fit: ObjectFit,
    object_position: [LengthPercentage; 2],
    image_hash: u64,
) {
    let dest_rect = compute_object_fit_rect_with_position(
        content_box,
        natural_w,
        natural_h,
        fit,
        object_position,
    );
    let needs_clip =
        matches!(fit, ObjectFit::Cover | ObjectFit::None) && rect_overflows(dest_rect, content_box);
    if needs_clip {
        sink.push_clip(ClipShape::Rect(content_box));
    }
    if let Some(node) = node {
        sink.begin_part(node, PaintPartKind::Image);
    }
    sink.draw_image_ref(dest_rect, image_hash);
    if node.is_some() {
        sink.end_part();
    }
    if needs_clip {
        sink.pop_clip();
    }
}

/// Paint a replaced image with `object-fit` geometry and part markers.
pub fn paint_replaced_image<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    content_box: PhysicalRect,
    natural_w: f32,
    natural_h: f32,
    fit: ObjectFit,
    image_hash: u64,
) {
    paint_replaced_image_with_position(
        sink,
        node,
        content_box,
        natural_w,
        natural_h,
        fit,
        default_object_position(),
        image_hash,
    );
}

/// Channel of a mask layer that supplies its mask alpha.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MaskModeKind {
    #[default]
    Alpha,
    Luminance,
}

/// Porter-Duff operator combining a mask layer with the layers below it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MaskCompositeKind {
    #[default]
    Add,
    Subtract,
    Intersect,
    Exclude,
}

/// One resolved CSS `mask-image` layer.
#[derive(Clone, Debug, PartialEq)]
pub struct MaskLayerSpec {
    pub clip: ClipShape,
    pub clip_rect: PhysicalRect,
    pub mode: MaskModeKind,
    pub composite: MaskCompositeKind,
    pub source: Option<BackgroundLayer>,
}

/// Resolved CSS mask for one element.
#[derive(Clone, Debug, PartialEq)]
pub struct MaskSpec {
    pub clip: ClipShape,
    pub border_rect: PhysicalRect,
    pub layers: Vec<MaskLayerSpec>,
}

/// Sink operations required to paint a resolved CSS mask.
pub trait MaskPaintSink: PaintSink {
    fn push_mask_layer_mode(&mut self, clip: ClipShape, mode: MaskModeKind) {
        let _ = mode;
        self.push_mask_layer(clip);
    }
    fn push_mask_compose_layer(&mut self, clip: ClipShape, composite: MaskCompositeKind) {
        let _ = composite;
        self.push_layer(BlendModeKind::Normal, 1.0, Some(clip));
    }
}

/// Whether `cv` carries any non-`none` CSS `mask-image` layer.
#[must_use]
pub fn has_mask_image(cv: &ComputedValues) -> bool {
    let images = &cv.get_svg().mask_image.0;
    !images.is_empty() && images.iter().any(|image| !matches!(image, Image::None))
}

const LUMINANCE_TO_ALPHA: [f32; 20] = [
    0.0, 0.0, 0.0, 0.0, 0.0, //
    0.0, 0.0, 0.0, 0.0, 0.0, //
    0.0, 0.0, 0.0, 0.0, 0.0, //
    0.2126, 0.7152, 0.0722, 0.0, 0.0,
];

/// Paint a resolved CSS mask over the element content already in `sink`.
pub fn paint_mask_layers<S: MaskPaintSink>(sink: &mut S, mask: &MaskSpec) {
    let count = mask.layers.len().min(crate::DEFAULT_MAX_LAYERS as usize);
    if count == 0 {
        return;
    }
    // Luminance layers are converted to alpha by a filter, so the mask
    // layer itself is always an alpha layer for backend parity.
    sink.push_mask_layer_mode(mask.clip.clone(), MaskModeKind::Alpha);
    for index in (0..count).rev() {
        let layer = &mask.layers[index];
        let composite = if index + 1 == count {
            MaskCompositeKind::Add
        } else {
            layer.composite
        };
        sink.push_mask_compose_layer(layer.clip.clone(), composite);
        paint_mask_layer(sink, layer, mask.border_rect);
        sink.pop_layer();
    }
    sink.pop_mask_layer();
}

fn paint_mask_layer<S: MaskPaintSink>(sink: &mut S, layer: &MaskLayerSpec, bounds: PhysicalRect) {
    let luminance = layer.mode == MaskModeKind::Luminance;
    if luminance {
        sink.push_layer_filter(&[FilterOp::ColorMatrix(LUMINANCE_TO_ALPHA)]);
        sink.push_layer(BlendModeKind::Normal, 1.0, None);
    }
    if let Some(source) = &layer.source {
        crate::backgrounds_text::paint_backgrounds(
            sink,
            None,
            layer.clip_rect,
            [CornerRadius::ZERO; 4],
            bounds,
            std::slice::from_ref(source),
        );
    }
    if luminance {
        sink.pop_layer();
    }
}

/// Resolve the element's CSS mask into concrete layers for painting. The cheap "no mask" check
/// stays inline so a box without one never marshals the rectangles or the return slot.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn extract_mask_spec(
    cv: &ComputedValues,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<MaskSpec> {
    if !has_mask_image(cv) {
        return None;
    }
    extract_mask_layers(
        cv,
        node,
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
        provider,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn extract_mask_layers(
    cv: &ComputedValues,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<MaskSpec> {
    let svg = cv.get_svg();
    let current = cv.get_inherited_text().color;
    let max_layers = crate::DEFAULT_MAX_LAYERS as usize;
    let images = &svg.mask_image.0;
    let count = images.len().min(max_layers);
    let mut layers = Vec::with_capacity(count);
    for (index, image) in images.iter().take(count).enumerate() {
        let natural = mask_image_natural(image, node, provider);
        let geometry = mask_layer_geometry(
            cv,
            index,
            border_rect,
            padding_rect,
            content_rect,
            radii,
            border,
            padding,
            natural,
        );
        let source = mask_image_source(image, node, provider, &geometry, &current);
        layers.push(MaskLayerSpec {
            clip: geometry.clip,
            clip_rect: geometry.clip_rect,
            mode: mask_mode_at(cv, index),
            composite: mask_composite_at(cv, index),
            source,
        });
    }
    Some(MaskSpec {
        clip: rounded_clip_shape(border_rect, radii),
        border_rect,
        layers,
    })
}

fn nth_layer<T>(list: &[T], index: usize) -> Option<&T> {
    if list.is_empty() {
        None
    } else {
        list.get(index % list.len())
    }
}

fn mask_mode_at(cv: &ComputedValues, index: usize) -> MaskModeKind {
    match nth_layer(&cv.get_svg().mask_mode.0, index) {
        Some(MaskMode::Luminance) => MaskModeKind::Luminance,
        _ => MaskModeKind::Alpha,
    }
}

fn mask_composite_at(cv: &ComputedValues, index: usize) -> MaskCompositeKind {
    match nth_layer(&cv.get_svg().mask_composite.0, index) {
        Some(MaskComposite::Subtract) => MaskCompositeKind::Subtract,
        Some(MaskComposite::Intersect) => MaskCompositeKind::Intersect,
        Some(MaskComposite::Exclude) => MaskCompositeKind::Exclude,
        _ => MaskCompositeKind::Add,
    }
}

#[inline(never)]
fn mask_image_natural(
    image: &Image,
    node: Option<NodeId>,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<[f32; 2]> {
    let Image::Url(url) = image else {
        return None;
    };
    let url = url.url()?.as_str();
    let (_, width, height) = provider?.background_image(node?, url)?;
    (width > 0.0 && height > 0.0).then_some([width, height])
}

struct MaskGeometry {
    paint_rect: PhysicalRect,
    tile_size: [f32; 2],
    tile_position: [f32; 2],
    repeat: [bool; 2],
    clip: ClipShape,
    clip_rect: PhysicalRect,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn mask_layer_geometry(
    cv: &ComputedValues,
    index: usize,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    natural: Option<[f32; 2]>,
) -> MaskGeometry {
    let svg = cv.get_svg();
    let origin = nth_layer(&svg.mask_origin.0, index)
        .copied()
        .unwrap_or(BackgroundOrigin::BorderBox);
    let clip_kind = nth_layer(&svg.mask_clip.0, index)
        .copied()
        .unwrap_or(BackgroundClip::BorderBox);
    let origin_rect = mask_box_rect(origin, border_rect, padding_rect, content_rect);
    let clip_rect = mask_clip_rect(clip_kind, border_rect, padding_rect, content_rect);
    let clip_radii = mask_clip_radii(clip_kind, radii, border, padding);
    let clip = rounded_clip_shape(clip_rect, clip_radii);
    let size = nth_layer(&svg.mask_size.0, index)
        .cloned()
        .unwrap_or_else(BackgroundSize::auto);
    let extent = natural.unwrap_or([origin_rect.width, origin_rect.height]);
    let (width, height) = resolve_mask_size(&size, origin_rect, extent);
    let width = finite(width, 0.0).max(0.0);
    let height = finite(height, 0.0).max(0.0);
    let pos_x = nth_layer(&svg.mask_position_x.0, index)
        .map_or(0.0, |lp| resolve_position_lp(lp, origin_rect.width - width));
    let pos_y = nth_layer(&svg.mask_position_y.0, index).map_or(0.0, |lp| {
        resolve_position_lp(lp, origin_rect.height - height)
    });
    let tile_position = [origin_rect.x + pos_x, origin_rect.y + pos_y];
    let repeat = nth_layer(&svg.mask_repeat.0, index)
        .map(mask_repeat_flags)
        .unwrap_or([true, true]);
    MaskGeometry {
        paint_rect: PhysicalRect {
            x: tile_position[0],
            y: tile_position[1],
            width,
            height,
        },
        tile_size: [width, height],
        tile_position,
        repeat,
        clip,
        clip_rect,
    }
}

fn mask_box_rect(
    origin: BackgroundOrigin,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
) -> PhysicalRect {
    match origin {
        BackgroundOrigin::PaddingBox => padding_rect,
        BackgroundOrigin::ContentBox => content_rect,
        _ => border_rect,
    }
}

fn mask_clip_rect(
    clip: BackgroundClip,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
) -> PhysicalRect {
    match clip {
        BackgroundClip::PaddingBox => padding_rect,
        BackgroundClip::ContentBox => content_rect,
        _ => border_rect,
    }
}

#[inline(never)]
fn mask_clip_radii(
    clip: BackgroundClip,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
) -> [CornerRadius; 4] {
    match clip {
        BackgroundClip::PaddingBox => inset_radii(radii, border, padding, false),
        BackgroundClip::ContentBox => inset_radii(radii, border, padding, true),
        _ => radii,
    }
}

fn mask_repeat_flags(repeat: &BackgroundRepeat) -> [bool; 2] {
    let axis =
        |keyword: BackgroundRepeatKeyword| !matches!(keyword, BackgroundRepeatKeyword::NoRepeat);
    [axis(repeat.0), axis(repeat.1)]
}

#[inline(never)]
fn resolve_mask_size(
    size: &BackgroundSize,
    origin_rect: PhysicalRect,
    extent: [f32; 2],
) -> (f32, f32) {
    let has_extent = extent[0] > 0.0 && extent[1] > 0.0;
    if let BackgroundSize::ExplicitSize { width, height } = size {
        let w = resolve_size_component(width, origin_rect.width);
        let h = resolve_size_component(height, origin_rect.height);
        return match (w, h) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => {
                let ratio_h = if has_extent {
                    w * (extent[1] / extent[0])
                } else {
                    origin_rect.height
                };
                (w, ratio_h)
            }
            (None, Some(h)) => {
                let ratio_w = if has_extent {
                    h * (extent[0] / extent[1])
                } else {
                    origin_rect.width
                };
                (ratio_w, h)
            }
            (None, None) => (extent[0], extent[1]),
        };
    }
    let scale = if has_extent {
        let sx = origin_rect.width / extent[0];
        let sy = origin_rect.height / extent[1];
        if matches!(size, BackgroundSize::Cover) {
            sx.max(sy)
        } else {
            sx.min(sy)
        }
    } else {
        1.0
    };
    (extent[0] * scale, extent[1] * scale)
}

fn resolve_size_component(
    value: &GenericLengthPercentageOrAuto<NonNegativeLengthPercentage>,
    basis: f32,
) -> Option<f32> {
    match value {
        GenericLengthPercentageOrAuto::LengthPercentage(lp) => {
            let resolved = lp.0.resolve(Length::new(basis.max(0.0))).px();
            resolved.is_finite().then_some(resolved.max(0.0))
        }
        GenericLengthPercentageOrAuto::Auto => None,
    }
}

fn resolve_position_lp(lp: &LengthPercentage, basis: f32) -> f32 {
    let value = lp.resolve(Length::new(finite(basis, 0.0))).px();
    finite(value, 0.0)
}

#[inline(never)]
fn inset_radii(
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    include_padding: bool,
) -> [CornerRadius; 4] {
    let pad = |value: f32| if include_padding { value } else { 0.0 };
    [
        CornerRadius::new(
            radii[0].rx - border.left - pad(padding.left),
            radii[0].ry - border.top - pad(padding.top),
        ),
        CornerRadius::new(
            radii[1].rx - border.right - pad(padding.right),
            radii[1].ry - border.top - pad(padding.top),
        ),
        CornerRadius::new(
            radii[2].rx - border.right - pad(padding.right),
            radii[2].ry - border.bottom - pad(padding.bottom),
        ),
        CornerRadius::new(
            radii[3].rx - border.left - pad(padding.left),
            radii[3].ry - border.bottom - pad(padding.bottom),
        ),
    ]
    .map(|r| CornerRadius::new(r.rx.max(0.0), r.ry.max(0.0)))
}

#[inline(never)]
fn rounded_clip_shape(rect: PhysicalRect, radii: [CornerRadius; 4]) -> ClipShape {
    if radii.iter().all(|r| r.is_zero()) {
        return ClipShape::Rect(rect);
    }
    if radii.iter().all(|r| (r.rx - r.ry).abs() <= f32::EPSILON) {
        return ClipShape::RoundedRect {
            rect,
            radii: radii.map(|r| r.rx.max(0.0)),
        };
    }
    ClipShape::RoundedRectElliptical { rect, radii }
}

#[inline(never)]
fn mask_image_source(
    image: &Image,
    node: Option<NodeId>,
    provider: Option<&dyn PaintResourceProvider>,
    geometry: &MaskGeometry,
    current: &AbsoluteColor,
) -> Option<BackgroundLayer> {
    match image {
        Image::None => None,
        Image::Url(url) => mask_url_layer(url, node, provider, geometry),
        Image::Gradient(gradient) => mask_gradient_layer(gradient, geometry, current),
        Image::Image(color) => Some(BackgroundLayer::Solid {
            color: resolve_color(color, current),
            clip: Some(geometry.clip.clone()),
        }),
        _ => None,
    }
}

#[inline(never)]
fn mask_url_layer(
    url: &ComputedUrl,
    node: Option<NodeId>,
    provider: Option<&dyn PaintResourceProvider>,
    geometry: &MaskGeometry,
) -> Option<BackgroundLayer> {
    let url = url.url()?.as_str();
    let provider = provider?;
    let node = node?;
    let (hash, _, _) = provider.background_image(node, url)?;
    if geometry.tile_size[0] <= 0.0 || geometry.tile_size[1] <= 0.0 {
        return None;
    }
    Some(BackgroundLayer::TiledImage {
        image_hash: hash,
        tile_size: PhysicalSize {
            width: geometry.tile_size[0],
            height: geometry.tile_size[1],
        },
        tile_position: PhysicalPoint {
            x: geometry.tile_position[0],
            y: geometry.tile_position[1],
        },
        repeat_x: geometry.repeat[0],
        repeat_y: geometry.repeat[1],
        clip: Some(geometry.clip.clone()),
        work: provider.background_image_work(node, url),
    })
}

#[inline(never)]
fn mask_gradient_layer(
    gradient: &style::values::computed::Gradient,
    geometry: &MaskGeometry,
    current: &AbsoluteColor,
) -> Option<BackgroundLayer> {
    let rect = geometry.paint_rect;
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    match gradient {
        style::values::computed::Gradient::Linear {
            direction,
            items,
            flags,
            color_interpolation_method,
            ..
        } => {
            let angle_deg = line_direction_degrees(*direction, rect.width, rect.height);
            let (start, end) = linear_gradient_endpoints(rect, angle_deg);
            let length = (end[0] - start[0]).hypot(end[1] - start[1]);
            Some(BackgroundLayer::LinearGradient {
                rect,
                angle_deg,
                stops: gradient_stops_linear(items, current, length),
                space: mask_gradient_space(color_interpolation_method.space),
                repeating: flags.contains(GradientFlags::REPEATING),
                repeat: geometry.repeat,
                clip: Some(geometry.clip.clone()),
            })
        }
        style::values::computed::Gradient::Radial {
            shape,
            position,
            items,
            flags,
            color_interpolation_method,
            ..
        } => {
            let center = [
                rect.x + resolve_position_lp(&position.horizontal, rect.width),
                rect.y + resolve_position_lp(&position.vertical, rect.height),
            ];
            let [rx, ry] = match shape {
                EndingShape::Circle(Circle::Radius(radius)) => {
                    let r = radius.0.px().max(0.0);
                    [r, r]
                }
                EndingShape::Circle(Circle::Extent(extent)) => {
                    extent_radii(*extent, center, rect, true)
                }
                EndingShape::Ellipse(Ellipse::Radii(rx, ry)) => [
                    rx.0.resolve(Length::new(rect.width)).px().max(0.0),
                    ry.0.resolve(Length::new(rect.height)).px().max(0.0),
                ],
                EndingShape::Ellipse(Ellipse::Extent(extent)) => {
                    extent_radii(*extent, center, rect, false)
                }
            };
            Some(BackgroundLayer::RadialGradient {
                rect,
                center,
                radii: [rx, ry],
                stops: gradient_stops_linear(items, current, rx),
                space: mask_gradient_space(color_interpolation_method.space),
                repeating: flags.contains(GradientFlags::REPEATING),
                repeat: geometry.repeat,
                clip: Some(geometry.clip.clone()),
            })
        }
        style::values::computed::Gradient::Conic {
            angle,
            position,
            items,
            flags,
            color_interpolation_method,
            ..
        } => {
            let center = [
                rect.x + resolve_position_lp(&position.horizontal, rect.width),
                rect.y + resolve_position_lp(&position.vertical, rect.height),
            ];
            Some(BackgroundLayer::ConicGradient {
                rect,
                center,
                angle_deg: angle.degrees(),
                stops: gradient_stops_conic(items, current),
                space: mask_gradient_space(color_interpolation_method.space),
                repeating: flags.contains(GradientFlags::REPEATING),
                repeat: geometry.repeat,
                clip: Some(geometry.clip.clone()),
            })
        }
    }
}

#[inline(never)]
fn mask_gradient_space(space: style::color::ColorSpace) -> GradientSpace {
    use style::color::ColorSpace as Css;
    match space {
        Css::Srgb => GradientSpace::Srgb,
        Css::Hsl => GradientSpace::Hsl,
        Css::Hwb => GradientSpace::Hwb,
        Css::Lab => GradientSpace::Lab,
        Css::Lch => GradientSpace::Lch,
        Css::Oklab => GradientSpace::Oklab,
        Css::Oklch => GradientSpace::Oklch,
        Css::SrgbLinear => GradientSpace::LinearSrgb,
        Css::DisplayP3 => GradientSpace::DisplayP3,
        Css::DisplayP3Linear => GradientSpace::LinearSrgb,
        Css::A98Rgb => GradientSpace::A98Rgb,
        Css::ProphotoRgb => GradientSpace::ProphotoRgb,
        Css::Rec2020 => GradientSpace::Rec2020,
        Css::XyzD50 => GradientSpace::XyzD50,
        Css::XyzD65 => GradientSpace::XyzD65,
    }
}

#[inline(never)]
fn gradient_stops_linear(
    items: &[GradientItem<Color, LengthPercentage>],
    current: &AbsoluteColor,
    line_length: f32,
) -> Vec<GradientStop> {
    let raw = items
        .iter()
        .filter_map(|item| match item {
            GradientItem::SimpleColorStop(color) => Some(GradientStop {
                offset: f32::NAN,
                color: resolve_color(color, current),
            }),
            GradientItem::ComplexColorStop { color, position } => {
                let p = resolve_position_lp(position, line_length);
                let offset = if line_length > 0.0 {
                    p / line_length
                } else {
                    0.0
                };
                Some(GradientStop {
                    offset,
                    color: resolve_color(color, current),
                })
            }
            GradientItem::InterpolationHint(_) => None,
        })
        .collect();
    normalize_stops(raw)
}

#[inline(never)]
fn gradient_stops_conic(
    items: &[GradientItem<Color, style::values::computed::AngleOrPercentage>],
    current: &AbsoluteColor,
) -> Vec<GradientStop> {
    let raw = items
        .iter()
        .filter_map(|item| match item {
            GradientItem::SimpleColorStop(color) => Some(GradientStop {
                offset: f32::NAN,
                color: resolve_color(color, current),
            }),
            GradientItem::ComplexColorStop { color, position } => {
                let offset = match position {
                    style::values::computed::AngleOrPercentage::Percentage(p) => p.0,
                    style::values::computed::AngleOrPercentage::Angle(a) => a.degrees() / 360.0,
                };
                Some(GradientStop {
                    offset,
                    color: resolve_color(color, current),
                })
            }
            GradientItem::InterpolationHint(_) => None,
        })
        .collect();
    normalize_stops(raw)
}

/// Resolve omitted stop positions, using NaN as the omitted marker.
#[inline(never)]
fn normalize_stops(mut raw: Vec<GradientStop>) -> Vec<GradientStop> {
    if raw.is_empty() {
        return raw;
    }
    let len = raw.len();
    if raw[0].offset.is_nan() {
        raw[0].offset = 0.0;
    }
    if raw[len - 1].offset.is_nan() {
        raw[len - 1].offset = 1.0;
    }
    let mut index = 0;
    while index < len {
        if !raw[index].offset.is_nan() {
            index += 1;
            continue;
        }
        let start = index - 1;
        let mut end = index;
        while end < len && raw[end].offset.is_nan() {
            end += 1;
        }
        let start_pos = raw[start].offset;
        let end_pos = raw[end].offset;
        let count = end - start;
        for step in 1..count {
            let fraction = step as f32 / count as f32;
            raw[start + step].offset = start_pos + (end_pos - start_pos) * fraction;
        }
        index = end;
    }
    let mut max = f32::NEG_INFINITY;
    for stop in &mut raw {
        let fallback = if max.is_finite() { max } else { 0.0 };
        let candidate = if stop.offset.is_finite() {
            stop.offset
        } else {
            fallback
        };
        max = candidate.max(max);
        stop.offset = max;
    }
    raw
}

fn line_direction_degrees(direction: LineDirection, width: f32, height: f32) -> f32 {
    match direction {
        LineDirection::Angle(angle) => angle.degrees(),
        LineDirection::Horizontal(HorizontalPositionKeyword::Left) => 270.0,
        LineDirection::Horizontal(HorizontalPositionKeyword::Right) => 90.0,
        LineDirection::Vertical(VerticalPositionKeyword::Top) => 0.0,
        LineDirection::Vertical(VerticalPositionKeyword::Bottom) => 180.0,
        LineDirection::Corner(x, y) => {
            let hx = if matches!(x, HorizontalPositionKeyword::Right) {
                1.0
            } else {
                -1.0
            };
            let vy = if matches!(y, VerticalPositionKeyword::Bottom) {
                1.0
            } else {
                -1.0
            };
            (hx * height)
                .atan2(-vy * width)
                .to_degrees()
                .rem_euclid(360.0)
        }
    }
}

fn extent_radii(
    extent: ShapeExtent,
    center: [f32; 2],
    rect: PhysicalRect,
    circle: bool,
) -> [f32; 2] {
    let cx = center[0] - rect.x;
    let cy = center[1] - rect.y;
    let left = cx.max(0.0);
    let right = (rect.width - cx).max(0.0);
    let top = cy.max(0.0);
    let bottom = (rect.height - cy).max(0.0);
    let near_x = left.min(right);
    let near_y = top.min(bottom);
    let far_x = left.max(right);
    let far_y = top.max(bottom);
    let sqrt2 = std::f32::consts::SQRT_2;
    match extent {
        ShapeExtent::ClosestSide | ShapeExtent::Contain => {
            if circle {
                let r = near_x.min(near_y);
                [r, r]
            } else {
                [near_x, near_y]
            }
        }
        ShapeExtent::FarthestSide | ShapeExtent::Cover => {
            if circle {
                let r = far_x.max(far_y);
                [r, r]
            } else {
                [far_x, far_y]
            }
        }
        ShapeExtent::ClosestCorner => {
            if circle {
                let r = near_x.hypot(near_y);
                [r, r]
            } else {
                [near_x * sqrt2, near_y * sqrt2]
            }
        }
        ShapeExtent::FarthestCorner => {
            if circle {
                let r = far_x.hypot(far_y);
                [r, r]
            } else {
                [far_x * sqrt2, far_y * sqrt2]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        color_matrix_is_identity, compute_object_fit_rect, compute_object_fit_rect_with_position,
        default_object_position, paint_mask_layers, paint_replaced_image,
        paint_replaced_image_with_position, pop_effects, project_matrix3d_to_affine, push_effects,
        replaced_clip_shape, EffectLayerSpec, MaskCompositeKind, MaskLayerSpec, MaskModeKind,
        MaskPaintSink, MaskSpec, ObjectFit,
    };
    use crate::borders_shadows::CornerRadius;
    use crate::{BlendModeKind, ClipShape, FilterOp, PaintPartKind, PaintSink, Rgba8};
    use style::values::computed::{Length, LengthPercentage, Percentage};
    use wave_dom::NodeId;
    use wave_layout::geometry::PhysicalRect;

    #[derive(Default)]
    struct RecordingSink {
        ops: Vec<&'static str>,
        layer: Option<(BlendModeKind, f32)>,
        layer_clips: Vec<Option<ClipShape>>,
        image: Option<PhysicalRect>,
    }

    macro_rules! record_sink {
        ($($method:ident($($arg:ident: $ty:ty),*) => |$sink:ident| $body:block;)*) => {
            impl PaintSink for RecordingSink {
                $(fn $method(&mut self, $($arg: $ty),*) {
                    let $sink = self;
                    $body
                })*
            }
        };
    }

    record_sink! {
        push_transform(_matrix: [f64; 6]) => |s| { s.ops.push("transform"); };
        pop_transform() => |s| { s.ops.push("/transform"); };
        push_clip(_clip: ClipShape) => |s| { s.ops.push("clip"); };
        pop_clip() => |s| { s.ops.push("/clip"); };
        push_opacity(alpha: f32) => |s| {
            s.ops.push("opacity");
            s.layer = Some((BlendModeKind::Normal, alpha));
        };
        pop_opacity() => |s| { s.ops.push("/opacity"); };
        push_layer(blend: BlendModeKind, alpha: f32, clip: Option<ClipShape>) => |s| {
            s.ops.push("layer");
            s.layer = Some((blend, alpha));
            s.layer_clips.push(clip);
        };
        pop_layer() => |s| { s.ops.push("/layer"); };
        push_layer_filter(_filters: &[FilterOp]) => |s| { s.ops.push("filter"); };
        push_backdrop_filter(_clip: ClipShape, _filters: &[FilterOp]) => |s| {
            s.ops.push("backdrop");
        };
        pop_backdrop_filter() => |s| { s.ops.push("/backdrop"); };
        fill_rect(_rect: PhysicalRect, _color: Rgba8) => |_s| {};
        draw_image_ref(rect: PhysicalRect, _image_hash: u64) => |s| {
            s.ops.push("image");
            s.image = Some(rect);
        };
        begin_part(_node: NodeId, _part: PaintPartKind) => |s| { s.ops.push("begin"); };
        end_part() => |s| { s.ops.push("end"); };
    }

    impl MaskPaintSink for RecordingSink {
        fn push_mask_layer_mode(&mut self, _clip: ClipShape, mode: MaskModeKind) {
            self.ops.push(match mode {
                MaskModeKind::Alpha => "mask-alpha",
                MaskModeKind::Luminance => "mask-luma",
            });
        }
        fn push_mask_compose_layer(&mut self, _clip: ClipShape, composite: MaskCompositeKind) {
            self.ops.push(match composite {
                MaskCompositeKind::Add => "mask-add",
                MaskCompositeKind::Subtract => "mask-subtract",
                MaskCompositeKind::Intersect => "mask-intersect",
                MaskCompositeKind::Exclude => "mask-exclude",
            });
        }
    }

    fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
        PhysicalRect {
            x,
            y,
            width,
            height,
        }
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_rect_close(actual: PhysicalRect, expected: PhysicalRect) {
        assert_close(actual.x, expected.x);
        assert_close(actual.y, expected.y);
        assert_close(actual.width, expected.width);
        assert_close(actual.height, expected.height);
    }

    fn assert_affine_close(actual: Option<[f64; 6]>, expected: [f64; 6]) {
        let actual = actual.expect("matrix must project to affine");
        for (got, want) in actual.into_iter().zip(expected) {
            assert!((got - want).abs() < 1e-9, "expected {want}, got {got}");
        }
    }

    fn matrix3d(sx: f64, sy: f64, tx: f64, ty: f64, w: f64) -> [f64; 16] {
        [
            sx, 0.0, 0.0, 0.0, //
            0.0, sy, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            tx, ty, 0.0, w, //
        ]
    }

    fn identity_color_matrix() -> [f32; 20] {
        let mut matrix = [0.0; 20];
        for index in [0, 6, 12, 18] {
            matrix[index] = 1.0;
        }
        matrix
    }

    #[test]
    fn project_matrix3d_to_affine_projects_affine_and_normalized_matrices() {
        assert_affine_close(
            project_matrix3d_to_affine(matrix3d(1.0, 1.0, 0.0, 0.0, 1.0)),
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        );
        assert_affine_close(
            project_matrix3d_to_affine(matrix3d(2.0, 3.0, 10.0, 20.0, 1.0)),
            [2.0, 0.0, 0.0, 3.0, 10.0, 20.0],
        );
        assert_affine_close(
            project_matrix3d_to_affine(matrix3d(2.0, 4.0, 10.0, 20.0, 2.0)),
            [1.0, 0.0, 0.0, 2.0, 5.0, 10.0],
        );
    }

    #[test]
    fn project_matrix3d_to_affine_rejects_degenerate_and_perspective() {
        assert_eq!(
            project_matrix3d_to_affine(matrix3d(1.0, 1.0, 0.0, 0.0, 0.0)),
            None
        );
        assert_eq!(
            project_matrix3d_to_affine(matrix3d(0.0, 1.0, 0.0, 0.0, 1.0)),
            None
        );
        let mut perspective = matrix3d(1.0, 1.0, 0.0, 0.0, 1.0);
        perspective[3] = 0.25;
        assert_eq!(project_matrix3d_to_affine(perspective), None);
        let mut non_finite = matrix3d(1.0, 1.0, 0.0, 0.0, 1.0);
        non_finite[15] = f64::INFINITY;
        assert_eq!(project_matrix3d_to_affine(non_finite), None);
    }

    #[test]
    fn push_and_pop_effects_are_balanced_in_reverse_order() {
        let border_rect = rect(5.0, 6.0, 100.0, 80.0);
        let spec = EffectLayerSpec {
            opacity: 0.5,
            blend_mode: BlendModeKind::Multiply,
            filters: vec![FilterOp::GaussianBlur(2.0)],
            backdrop_filters: vec![FilterOp::GaussianBlur(3.0)],
            clip_path: Some(ClipShape::Rect(border_rect)),
            isolation: false,
            transform: Some([1.0, 0.0, 0.0, 1.0, 5.0, 6.0]),
            border_rect,
            border_radii: [4.0, 4.0, 4.0, 4.0],
            filter_bounds: Some(border_rect),
        };
        let mut sink = RecordingSink::default();
        let mut budget = 2;
        let guard = push_effects(&mut sink, &spec, &mut budget);
        assert_eq!(budget, 0);
        assert_eq!(
            sink.ops,
            [
                "transform",
                "clip",
                "filter",
                "layer",
                "backdrop",
                "/backdrop",
                "layer"
            ]
        );
        assert_eq!(sink.layer, Some((BlendModeKind::Normal, 0.5)));
        assert!(matches!(
            sink.layer_clips.first(),
            Some(Some(ClipShape::Rect(rect))) if (rect.width - 112.0).abs() < 1e-3
        ));
        sink.ops.clear();
        pop_effects(&mut sink, guard, &mut budget);
        assert_eq!(budget, 2);
        assert_eq!(sink.ops, ["/layer", "/layer", "/clip", "/transform"]);
    }

    #[test]
    fn a_filter_layer_blends_with_the_page() {
        let spec = EffectLayerSpec {
            blend_mode: BlendModeKind::Multiply,
            opacity: 0.5,
            filters: vec![FilterOp::GaussianBlur(1.0)],
            ..EffectLayerSpec::default()
        };
        let mut sink = RecordingSink::default();
        let mut budget = 4;
        push_effects(&mut sink, &spec, &mut budget);
        assert_eq!(sink.ops, ["filter", "layer"]);
        assert_eq!(sink.layer, Some((BlendModeKind::Multiply, 0.5)));
    }

    #[test]
    fn push_effects_caps_layers_and_applies_opacity_with_filters() {
        let spec = EffectLayerSpec {
            opacity: 0.25,
            filters: vec![FilterOp::GaussianBlur(1.0)],
            ..EffectLayerSpec::default()
        };
        let mut sink = RecordingSink::default();
        let mut budget = 1;
        let outer = push_effects(&mut sink, &spec, &mut budget);
        assert_eq!(budget, 0);
        assert_eq!(sink.layer, Some((BlendModeKind::Normal, 0.25)));
        let inner = push_effects(&mut sink, &spec, &mut budget);
        assert_eq!(budget, 0);
        assert_eq!(sink.ops, ["filter", "layer"]);
        pop_effects(&mut sink, inner, &mut budget);
        assert_eq!(budget, 0);
        pop_effects(&mut sink, outer, &mut budget);
        assert_eq!(budget, 1);
        assert_eq!(sink.ops, ["filter", "layer", "/layer"]);

        let identity_filter_spec = EffectLayerSpec {
            filters: vec![FilterOp::ColorMatrix(identity_color_matrix())],
            ..EffectLayerSpec::default()
        };
        sink.ops.clear();
        let guard = push_effects(&mut sink, &identity_filter_spec, &mut budget);
        assert!(sink.ops.is_empty());
        pop_effects(&mut sink, guard, &mut budget);
    }

    #[test]
    fn push_effects_isolation_pushes_normal_alpha_layer() {
        let spec = EffectLayerSpec {
            isolation: true,
            border_rect: rect(10.0, 20.0, 30.0, 40.0),
            ..EffectLayerSpec::default()
        };
        let mut sink = RecordingSink::default();
        let mut budget = 1;
        let guard = push_effects(&mut sink, &spec, &mut budget);
        assert_eq!(budget, 0);
        assert_eq!(sink.ops, ["layer"]);
        assert_eq!(sink.layer, Some((BlendModeKind::Normal, 1.0)));
        assert_eq!(sink.layer_clips, vec![None]);
        pop_effects(&mut sink, guard, &mut budget);
        assert_eq!(budget, 1);
        assert_eq!(sink.ops, ["layer", "/layer"]);
    }

    #[test]
    fn push_effects_leaves_filter_layer_unbounded_without_filter_bounds() {
        let spec = EffectLayerSpec {
            opacity: 0.5,
            filters: vec![FilterOp::GaussianBlur(2.0)],
            border_rect: rect(10.0, 20.0, 30.0, 40.0),
            ..EffectLayerSpec::default()
        };
        let mut sink = RecordingSink::default();
        let mut budget = 1;
        let guard = push_effects(&mut sink, &spec, &mut budget);
        assert_eq!(sink.layer_clips, vec![None]);
        pop_effects(&mut sink, guard, &mut budget);
    }

    #[test]
    fn push_effects_expands_filter_bounds_by_filter_reach() {
        let spec = EffectLayerSpec {
            opacity: 0.5,
            filters: vec![FilterOp::GaussianBlur(2.0)],
            border_rect: rect(10.0, 20.0, 30.0, 40.0),
            filter_bounds: Some(rect(10.0, 20.0, 30.0, 40.0)),
            ..EffectLayerSpec::default()
        };
        let mut sink = RecordingSink::default();
        let mut budget = 1;
        let guard = push_effects(&mut sink, &spec, &mut budget);
        let Some(Some(ClipShape::Rect(clip))) = sink.layer_clips.first() else {
            panic!("expected filter layer clip, got {:?}", sink.layer_clips);
        };
        assert!((clip.x - 4.0).abs() < 1e-3);
        assert!((clip.y - 14.0).abs() < 1e-3);
        assert!((clip.width - 42.0).abs() < 1e-3);
        assert!((clip.height - 52.0).abs() < 1e-3);
        pop_effects(&mut sink, guard, &mut budget);
    }

    #[test]
    fn filter_layer_clip_covers_overflowing_child() {
        let child = rect(10.0, 20.0, 160.0, 40.0);
        let spec = EffectLayerSpec {
            filters: vec![FilterOp::GaussianBlur(2.0)],
            border_rect: rect(10.0, 20.0, 30.0, 40.0),
            filter_bounds: Some(child),
            ..EffectLayerSpec::default()
        };
        let mut sink = RecordingSink::default();
        let mut budget = 1;
        let guard = push_effects(&mut sink, &spec, &mut budget);
        let Some(Some(ClipShape::Rect(clip))) = sink.layer_clips.first() else {
            panic!("expected filter layer clip, got {:?}", sink.layer_clips);
        };
        assert!(clip.x <= 4.0 + 1e-3);
        assert!(clip.x + clip.width >= 170.0 - 1e-3);
        pop_effects(&mut sink, guard, &mut budget);
    }

    #[test]
    fn push_effects_opacity_only_layer_has_no_clip() {
        let spec = EffectLayerSpec {
            opacity: 0.5,
            border_rect: rect(10.0, 20.0, 30.0, 40.0),
            ..EffectLayerSpec::default()
        };
        let mut sink = RecordingSink::default();
        let mut budget = 1;
        let guard = push_effects(&mut sink, &spec, &mut budget);
        assert_eq!(sink.layer_clips, vec![None]);
        pop_effects(&mut sink, guard, &mut budget);
    }

    #[test]
    fn compute_object_fit_rect_handles_all_modes() {
        let content_box = rect(0.0, 0.0, 400.0, 400.0);
        let cases = [
            (ObjectFit::Fill, rect(0.0, 0.0, 400.0, 400.0)),
            (ObjectFit::Contain, rect(0.0, 100.0, 400.0, 200.0)),
            (ObjectFit::Cover, rect(-200.0, 0.0, 800.0, 400.0)),
            (ObjectFit::None, rect(100.0, 150.0, 200.0, 100.0)),
            (ObjectFit::ScaleDown, rect(100.0, 150.0, 200.0, 100.0)),
        ];
        for (fit, expected) in cases {
            assert_rect_close(
                compute_object_fit_rect(content_box, 200.0, 100.0, fit),
                expected,
            );
        }
    }

    #[test]
    fn compute_object_fit_rect_honors_object_position() {
        let content_box = rect(0.0, 0.0, 400.0, 400.0);
        let top_left = [
            LengthPercentage::new_percent(Percentage(0.0)),
            LengthPercentage::new_percent(Percentage(0.0)),
        ];
        let bottom_left = [
            LengthPercentage::new_percent(Percentage(0.0)),
            LengthPercentage::new_percent(Percentage(1.0)),
        ];
        assert_rect_close(
            compute_object_fit_rect_with_position(
                content_box,
                200.0,
                100.0,
                ObjectFit::Contain,
                top_left,
            ),
            rect(0.0, 0.0, 400.0, 200.0),
        );
        assert_rect_close(
            compute_object_fit_rect_with_position(
                content_box,
                200.0,
                100.0,
                ObjectFit::Contain,
                bottom_left,
            ),
            rect(0.0, 200.0, 400.0, 200.0),
        );
        let lengths = [
            LengthPercentage::new_length(Length::new(10.0)),
            LengthPercentage::new_length(Length::new(20.0)),
        ];
        assert_rect_close(
            compute_object_fit_rect_with_position(
                content_box,
                200.0,
                100.0,
                ObjectFit::Contain,
                lengths,
            ),
            rect(10.0, 20.0, 400.0, 200.0),
        );
        let default = default_object_position();
        assert_rect_close(
            compute_object_fit_rect_with_position(
                content_box,
                200.0,
                100.0,
                ObjectFit::Contain,
                default,
            ),
            rect(0.0, 100.0, 400.0, 200.0),
        );
    }

    #[test]
    fn replaced_clip_shape_preserves_elliptical_radii() {
        let bounds = rect(10.0, 20.0, 100.0, 80.0);
        assert!(replaced_clip_shape(bounds, [CornerRadius::ZERO; 4]).is_none());
        let circular = replaced_clip_shape(bounds, [CornerRadius::circular(6.0); 4]);
        assert!(matches!(
            circular,
            Some(ClipShape::RoundedRect { radii, .. }) if radii.iter().all(|r| (*r - 6.0).abs() < 1e-6)
        ));
        let elliptical_radii = [
            CornerRadius::new(10.0, 5.0),
            CornerRadius::new(8.0, 4.0),
            CornerRadius::new(6.0, 3.0),
            CornerRadius::new(4.0, 2.0),
        ];
        let elliptical = replaced_clip_shape(bounds, elliptical_radii);
        match elliptical {
            Some(ClipShape::RoundedRectElliptical { rect: r, radii }) => {
                assert_rect_close(r, bounds);
                assert_eq!(radii, elliptical_radii);
            }
            other => panic!("expected elliptical clip, got {other:?}"),
        }
    }

    #[test]
    fn paint_replaced_image_with_position_shifts_rect_and_marks_part() {
        let content_box = rect(0.0, 0.0, 400.0, 400.0);
        let node = NodeId::from_index(0).expect("zero index fits in NodeId");
        let position = [
            LengthPercentage::new_percent(Percentage(0.0)),
            LengthPercentage::new_percent(Percentage(1.0)),
        ];
        let mut sink = RecordingSink::default();
        paint_replaced_image_with_position(
            &mut sink,
            Some(node),
            content_box,
            200.0,
            100.0,
            ObjectFit::Contain,
            position,
            77,
        );
        assert_eq!(sink.ops, ["begin", "image", "end"]);
        assert_eq!(sink.image, Some(rect(0.0, 200.0, 400.0, 200.0)));
    }

    #[test]
    fn compute_object_fit_scale_down_shrinks_but_never_upscales() {
        let small_box = rect(10.0, 20.0, 100.0, 100.0);
        assert_rect_close(
            compute_object_fit_rect(small_box, 200.0, 100.0, ObjectFit::ScaleDown),
            rect(10.0, 45.0, 100.0, 50.0),
        );
        let large_box = rect(10.0, 20.0, 400.0, 400.0);
        assert_rect_close(
            compute_object_fit_rect(large_box, 100.0, 50.0, ObjectFit::ScaleDown),
            rect(160.0, 195.0, 100.0, 50.0),
        );
    }

    #[test]
    fn color_matrix_is_identity_checks_all_entries() {
        assert!(color_matrix_is_identity(&identity_color_matrix()));
        let mut scaled = identity_color_matrix();
        scaled[6] = 0.5;
        assert!(!color_matrix_is_identity(&scaled));
        let mut offset = identity_color_matrix();
        offset[4] = 0.1;
        assert!(!color_matrix_is_identity(&offset));
        assert!(!color_matrix_is_identity(&[0.0; 20]));
    }

    #[test]
    fn paint_mask_layers_orders_composites_bottom_up() {
        let clip = ClipShape::Rect(rect(0.0, 0.0, 100.0, 100.0));
        let layer = |composite, mode| MaskLayerSpec {
            clip: clip.clone(),
            clip_rect: rect(0.0, 0.0, 100.0, 100.0),
            mode,
            composite,
            source: None,
        };
        let mask = MaskSpec {
            clip: clip.clone(),
            border_rect: rect(0.0, 0.0, 100.0, 100.0),
            layers: vec![
                layer(MaskCompositeKind::Subtract, MaskModeKind::Alpha),
                layer(MaskCompositeKind::Exclude, MaskModeKind::Alpha),
            ],
        };
        let mut sink = RecordingSink::default();
        paint_mask_layers(&mut sink, &mask);
        assert_eq!(
            sink.ops,
            [
                "mask-alpha",
                "mask-add",
                "/layer",
                "mask-subtract",
                "/layer",
                "/clip"
            ]
        );
    }

    #[test]
    fn paint_mask_layers_converts_luminance_with_a_filter() {
        let clip = ClipShape::Rect(rect(0.0, 0.0, 10.0, 10.0));
        let mask = MaskSpec {
            clip: clip.clone(),
            border_rect: rect(0.0, 0.0, 10.0, 10.0),
            layers: vec![MaskLayerSpec {
                clip,
                clip_rect: rect(0.0, 0.0, 10.0, 10.0),
                mode: MaskModeKind::Luminance,
                composite: MaskCompositeKind::Add,
                source: None,
            }],
        };
        let mut sink = RecordingSink::default();
        paint_mask_layers(&mut sink, &mask);
        assert_eq!(
            sink.ops,
            [
                "mask-alpha",
                "mask-add",
                "filter",
                "layer",
                "/layer",
                "/layer",
                "/clip"
            ]
        );
    }

    #[test]
    fn paint_mask_layers_caps_layer_count() {
        let clip = ClipShape::Rect(rect(0.0, 0.0, 10.0, 10.0));
        let layer = MaskLayerSpec {
            clip: clip.clone(),
            clip_rect: rect(0.0, 0.0, 10.0, 10.0),
            mode: MaskModeKind::Alpha,
            composite: MaskCompositeKind::Add,
            source: None,
        };
        let mask = MaskSpec {
            clip,
            border_rect: rect(0.0, 0.0, 10.0, 10.0),
            layers: vec![layer; crate::DEFAULT_MAX_LAYERS as usize + 32],
        };
        let mut sink = RecordingSink::default();
        paint_mask_layers(&mut sink, &mask);
        let capped = crate::DEFAULT_MAX_LAYERS as usize;
        assert_eq!(
            sink.ops.iter().filter(|op| **op == "mask-add").count(),
            capped
        );
        assert_eq!(sink.ops.len(), capped * 2 + 2);
    }

    #[test]
    fn paint_replaced_image_clips_cover_overflow_and_marks_part() {
        let content_box = rect(10.0, 20.0, 100.0, 100.0);
        let node = NodeId::from_index(0).expect("zero index fits in NodeId");
        let mut sink = RecordingSink::default();
        paint_replaced_image(
            &mut sink,
            Some(node),
            content_box,
            200.0,
            100.0,
            ObjectFit::Cover,
            42,
        );
        assert_eq!(sink.ops, ["clip", "begin", "image", "end", "/clip"]);
        assert_eq!(sink.image, Some(rect(-40.0, 20.0, 200.0, 100.0)));
    }
}
