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
    let guard = push_effects(&mut sink, &spec);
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
    pop_effects(&mut sink, guard);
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
    push_effects(&mut sink, &spec);
    assert_eq!(sink.ops, ["filter", "layer"]);
    assert_eq!(sink.layer, Some((BlendModeKind::Multiply, 0.5)));
}

#[test]
fn push_effects_isolation_pushes_normal_alpha_layer() {
    let spec = EffectLayerSpec {
        isolation: true,
        border_rect: rect(10.0, 20.0, 30.0, 40.0),
        ..EffectLayerSpec::default()
    };
    let mut sink = RecordingSink::default();
    let guard = push_effects(&mut sink, &spec);
    assert_eq!(sink.ops, ["layer"]);
    assert_eq!(sink.layer, Some((BlendModeKind::Normal, 1.0)));
    assert_eq!(sink.layer_clips, vec![None]);
    pop_effects(&mut sink, guard);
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
    let guard = push_effects(&mut sink, &spec);
    assert_eq!(sink.layer_clips, vec![None]);
    pop_effects(&mut sink, guard);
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
    let guard = push_effects(&mut sink, &spec);
    let Some(Some(ClipShape::Rect(clip))) = sink.layer_clips.first() else {
        panic!("expected filter layer clip, got {:?}", sink.layer_clips);
    };
    assert!((clip.x - 4.0).abs() < 1e-3);
    assert!((clip.y - 14.0).abs() < 1e-3);
    assert!((clip.width - 42.0).abs() < 1e-3);
    assert!((clip.height - 52.0).abs() < 1e-3);
    pop_effects(&mut sink, guard);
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
    let guard = push_effects(&mut sink, &spec);
    let Some(Some(ClipShape::Rect(clip))) = sink.layer_clips.first() else {
        panic!("expected filter layer clip, got {:?}", sink.layer_clips);
    };
    assert!(clip.x <= 4.0 + 1e-3);
    assert!(clip.x + clip.width >= 170.0 - 1e-3);
    pop_effects(&mut sink, guard);
}

#[test]
fn push_effects_opacity_only_layer_has_no_clip() {
    let spec = EffectLayerSpec {
        opacity: 0.5,
        border_rect: rect(10.0, 20.0, 30.0, 40.0),
        ..EffectLayerSpec::default()
    };
    let mut sink = RecordingSink::default();
    let guard = push_effects(&mut sink, &spec);
    assert_eq!(sink.layer_clips, vec![None]);
    pop_effects(&mut sink, guard);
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
