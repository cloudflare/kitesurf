// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS compositing effects and replaced-element painting.

use crate::{BlendModeKind, ClipShape, FilterOp, PaintPartKind, PaintSink};
use wave_dom::NodeId;
use wave_layout::geometry::PhysicalRect;

/// Effect and clip state applied around an element's paint operations.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectLayerSpec {
    pub opacity: f32,
    pub blend_mode: BlendModeKind,
    pub filters: Vec<FilterOp>,
    pub backdrop_filters: Vec<FilterOp>,
    pub clip_path: Option<ClipShape>,
    pub transform: Option<[f64; 6]>,
    pub border_rect: PhysicalRect,
    pub border_radii: [f32; 4],
}

impl Default for EffectLayerSpec {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            blend_mode: BlendModeKind::Normal,
            filters: Vec::new(),
            backdrop_filters: Vec::new(),
            clip_path: None,
            transform: None,
            border_rect: PhysicalRect::default(),
            border_radii: [0.0; 4],
        }
    }
}

/// Tracks the effects pushed by [`push_effects`] for balanced teardown.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ActiveEffectGuard {
    pushed_transform: bool,
    pushed_backdrop: bool,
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

/// Push an element's transform, backdrop, clip, and opacity/blend effects.
pub fn push_effects<S: PaintSink>(
    sink: &mut S,
    spec: &EffectLayerSpec,
    layer_budget_remaining: &mut u32,
) -> ActiveEffectGuard {
    let mut guard = ActiveEffectGuard::default();
    if let Some(matrix) = spec.transform {
        sink.push_transform(matrix);
        guard.pushed_transform = true;
    }
    if !spec.backdrop_filters.is_empty() {
        let clip = ClipShape::RoundedRect {
            rect: spec.border_rect,
            radii: spec.border_radii,
        };
        sink.push_backdrop_filter(clip, &spec.backdrop_filters);
        guard.pushed_backdrop = true;
    }
    if let Some(clip) = &spec.clip_path {
        sink.push_clip(clip.clone());
        guard.pushed_clip = true;
    }
    let needs_layer = spec.opacity < 1.0
        || spec.blend_mode != BlendModeKind::Normal
        || has_effective_filters(&spec.filters);
    if needs_layer && *layer_budget_remaining > 0 {
        *layer_budget_remaining -= 1;
        let alpha = spec.opacity.clamp(0.0, 1.0);
        if has_effective_filters(&spec.filters) {
            sink.push_layer_filter(&spec.filters);
        }
        sink.push_layer(spec.blend_mode, alpha, None);
        guard.pushed_layer = true;
    }
    guard
}

/// Pop effects pushed by [`push_effects`] in reverse order and restore budget.
pub fn pop_effects<S: PaintSink>(
    sink: &mut S,
    guard: ActiveEffectGuard,
    layer_budget_remaining: &mut u32,
) {
    if guard.pushed_layer {
        sink.pop_layer();
        *layer_budget_remaining = (*layer_budget_remaining).saturating_add(1);
    }
    if guard.pushed_clip {
        sink.pop_clip();
    }
    if guard.pushed_backdrop {
        sink.pop_backdrop_filter();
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

/// Compute the concrete object rectangle for `object-fit` inside `content_box`.
#[must_use]
pub fn compute_object_fit_rect(
    content_box: PhysicalRect,
    natural_w: f32,
    natural_h: f32,
    fit: ObjectFit,
) -> PhysicalRect {
    if !natural_w.is_finite() || !natural_h.is_finite() || natural_w <= 0.0 || natural_h <= 0.0 {
        return content_box;
    }
    let scale_x = content_box.width / natural_w;
    let scale_y = content_box.height / natural_h;
    let contain_scale = scale_x.min(scale_y);
    let scale = match fit {
        ObjectFit::Fill => return content_box,
        ObjectFit::Contain => contain_scale,
        ObjectFit::Cover => scale_x.max(scale_y),
        ObjectFit::None => 1.0,
        ObjectFit::ScaleDown => contain_scale.min(1.0),
    };
    let width = natural_w * scale;
    let height = natural_h * scale;
    PhysicalRect {
        x: content_box.x + (content_box.width - width) * 0.5,
        y: content_box.y + (content_box.height - height) * 0.5,
        width,
        height,
    }
}

fn rect_overflows(rect: PhysicalRect, bounds: PhysicalRect) -> bool {
    rect.x < bounds.x
        || rect.y < bounds.y
        || rect.x + rect.width > bounds.x + bounds.width
        || rect.y + rect.height > bounds.y + bounds.height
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
    let dest_rect = compute_object_fit_rect(content_box, natural_w, natural_h, fit);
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

#[cfg(test)]
mod tests {
    use super::{
        color_matrix_is_identity, compute_object_fit_rect, paint_replaced_image, pop_effects,
        project_matrix3d_to_affine, push_effects, EffectLayerSpec, ObjectFit,
    };
    use crate::{BlendModeKind, ClipShape, FilterOp, PaintPartKind, PaintSink, Rgba8};
    use wave_dom::NodeId;
    use wave_layout::geometry::PhysicalRect;

    #[derive(Default)]
    struct RecordingSink {
        ops: Vec<&'static str>,
        layer: Option<(BlendModeKind, f32)>,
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
        push_layer(blend: BlendModeKind, alpha: f32, _clip: Option<ClipShape>) => |s| {
            s.ops.push("layer");
            s.layer = Some((blend, alpha));
        };
        pop_layer() => |s| { s.ops.push("/layer"); };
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
            transform: Some([1.0, 0.0, 0.0, 1.0, 5.0, 6.0]),
            border_rect,
            border_radii: [4.0, 4.0, 4.0, 4.0],
        };
        let mut sink = RecordingSink::default();
        let mut budget = 2;
        let guard = push_effects(&mut sink, &spec, &mut budget);
        assert_eq!(budget, 1);
        assert_eq!(sink.ops, ["transform", "backdrop", "clip", "layer"]);
        assert_eq!(sink.layer, Some((BlendModeKind::Multiply, 0.5)));
        sink.ops.clear();
        pop_effects(&mut sink, guard, &mut budget);
        assert_eq!(budget, 2);
        assert_eq!(sink.ops, ["/layer", "/clip", "/backdrop", "/transform"]);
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
        assert_eq!(sink.ops, ["layer"]);
        pop_effects(&mut sink, inner, &mut budget);
        assert_eq!(budget, 0);
        pop_effects(&mut sink, outer, &mut budget);
        assert_eq!(budget, 1);
        assert_eq!(sink.ops, ["layer", "/layer"]);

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
