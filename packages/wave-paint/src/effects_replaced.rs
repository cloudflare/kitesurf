// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS compositing effects and replaced-element painting.

use crate::backgrounds_text::BackgroundLayer;
use crate::borders_shadows::{CornerRadius, CornerShape};
use crate::background_layers::{nth_layer, IntrinsicSize};
use crate::radii::rounded_clip_shape;
use crate::style_extract::{gradient_layer, layer_geometry, resolve_color, LayerGeometry, LayerLists};
use crate::{BlendModeKind, ClipShape, FilterOp, PaintPartKind, PaintResourceProvider, PaintSink};
use style::color::AbsoluteColor;
use style::properties::ComputedValues;
use style::values::computed::url::ComputedUrl;
use style::values::computed::{
    BackgroundOrigin, Image, Length, LengthPercentage, MaskComposite, MaskMode, Percentage,
};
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
pub(crate) fn push_effects<S: PaintSink>(
    sink: &mut S,
    spec: &EffectLayerSpec,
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
    if has_filters {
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
    if needs_layer {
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

/// Pop effects pushed by [`push_effects`] in reverse order.
pub(crate) fn pop_effects<S: PaintSink>(sink: &mut S, guard: ActiveEffectGuard) {
    if guard.pushed_layer {
        sink.pop_layer();
    }
    if guard.pushed_filter {
        sink.pop_layer();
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
    let count = mask.layers.len();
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
    let lists = LayerLists {
        images: &svg.mask_image.0,
        position_x: &svg.mask_position_x.0,
        position_y: &svg.mask_position_y.0,
        repeat: &svg.mask_repeat.0,
        size: &svg.mask_size.0,
        clip: &svg.mask_clip.0,
        origin: &svg.mask_origin.0,
    };
    let current = cv.get_inherited_text().color;
    let mut layers = Vec::with_capacity(lists.images.len());
    for (index, image) in lists.images.iter().enumerate() {
        let natural = mask_image_natural(image, node, provider);
        let geometry = layer_geometry(
            &lists,
            index,
            border_rect,
            padding_rect,
            content_rect,
            radii,
            [CornerShape::Round; 4],
            border,
            padding,
            natural,
            None,
            BackgroundOrigin::BorderBox,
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
) -> IntrinsicSize {
    let Image::Url(url) = image else {
        return IntrinsicSize::None;
    };
    let (Some(url), Some(provider), Some(node)) = (url.url(), provider, node) else {
        return IntrinsicSize::None;
    };
    let Some((_, width, height)) = provider.background_image(node, url.as_str()) else {
        return IntrinsicSize::None;
    };
    if width > 0.0 && height > 0.0 {
        IntrinsicSize::Size([width, height])
    } else {
        IntrinsicSize::None
    }
}

#[inline(never)]
fn mask_image_source(
    image: &Image,
    node: Option<NodeId>,
    provider: Option<&dyn PaintResourceProvider>,
    geometry: &LayerGeometry,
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
    geometry: &LayerGeometry,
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
    })
}

#[inline(never)]
fn mask_gradient_layer(
    gradient: &style::values::computed::Gradient,
    geometry: &LayerGeometry,
    current: &AbsoluteColor,
) -> Option<BackgroundLayer> {
    let rect = geometry.paint_rect;
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    Some(gradient_layer(gradient, geometry, current))
}

#[cfg(test)]
mod tests;
