use super::shadows::spread_shadow_radii;
use super::table_borders::{
    paint_collapsed_edges, snapped_collapsed_band, CollapsedCandidate, EMPTY_COLLAPSED_CANDIDATE,
};
use super::{
    build_contour_path, paint_borders, paint_box_shadows, paint_outline, BorderSpec,
    BorderStyleKind, CollapsedEdge, CornerRadius, CornerShape,
};
use crate::{rect, BoxShadowParams, ClipShape, PaintPartKind, PaintSink, Rgba8};
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};
use kurbo::{BezPath, PathEl, Point, Shape};
#[derive(Default)]
struct RecordingSink {
    rects: Vec<(PhysicalRect, Rgba8)>,
    paths: Vec<(BezPath, Rgba8)>,
    shadows: Vec<BoxShadowParams>,
    clips: Vec<ClipShape>,
    strokes: Vec<(PhysicalRect, f32, Rgba8)>,
    stroked_paths: Vec<(BezPath, f32, Rgba8)>,
}
impl PaintSink for RecordingSink {
    fn push_transform(&mut self, _: [f64; 6]) {}
    fn pop_transform(&mut self) {}
    fn push_clip(&mut self, c: ClipShape) {
        self.clips.push(c);
    }
    fn pop_clip(&mut self) {}
    fn push_opacity(&mut self, _: f32) {}
    fn pop_opacity(&mut self) {}
    fn fill_rect(&mut self, r: PhysicalRect, c: Rgba8) {
        self.rects.push((r, c));
    }
    fn fill_path(&mut self, p: &BezPath, c: Rgba8) {
        self.paths.push((p.clone(), c));
    }
    fn draw_box_shadow(&mut self, s: BoxShadowParams) {
        self.shadows.push(s);
    }
    fn stroke_rect(&mut self, r: PhysicalRect, w: f32, c: Rgba8) {
        self.strokes.push((r, w, c));
    }
    fn stroke_path(&mut self, p: &BezPath, w: f32, c: Rgba8) {
        self.stroked_paths.push((p.clone(), w, c));
    }
    fn begin_part(&mut self, _: NodeId, _: PaintPartKind) {}
    fn end_part(&mut self) {}
}
fn spec(width: f32, style: BorderStyleKind, color: Rgba8) -> BorderSpec {
    BorderSpec {
        widths: PhysicalEdges {
            top: width,
            right: width,
            bottom: width,
            left: width,
        },
        colors: [color; 4],
        styles: [style; 4],
        radii: [CornerRadius::ZERO; 4],
        corner_shapes: [CornerShape::Round; 4],
    }
}
fn borders(spec: &BorderSpec) -> RecordingSink {
    let mut sink = RecordingSink::default();
    paint_borders(&mut sink, rect(0.0, 0.0, 100.0, 50.0), spec);
    sink
}
fn moves(p: &BezPath) -> usize {
    p.elements()
        .iter()
        .filter(|el| matches!(el, PathEl::MoveTo(_)))
        .count()
}
fn assert_close(a: f32, e: f32) {
    assert!((a - e).abs() < 1e-3, "expected {e}, got {a}");
}
fn shadow(color: Rgba8, blur: f32, spread: f32, inset: bool) -> BoxShadowParams {
    BoxShadowParams {
        rect: rect(0.0, 0.0, 100.0, 50.0),
        radii: [10.0; 4],
        radii_xy: None,
        offset_x: 2.0,
        offset_y: 3.0,
        blur_radius: blur,
        spread_radius: spread,
        color,
        inset,
    }
}
fn shadows(shape: CornerShape, list: &[BoxShadowParams]) -> RecordingSink {
    let mut sink = RecordingSink::default();
    paint_box_shadows(
        &mut sink,
        rect(0.0, 0.0, 100.0, 50.0),
        [10.0; 4],
        [shape; 4],
        list,
        None,
        None,
        super::OutsetShadowClip::ToBorderShape,
    );
    sink
}
#[test]
fn corner_radii_clamp_proportionally() {
    let path = build_contour_path(
        rect(0.0, 0.0, 100.0, 100.0),
        [80.0, 80.0, 0.0, 0.0],
        CornerShape::Round,
    );
    assert_eq!(path.elements()[0], PathEl::MoveTo(Point::new(0.0, 50.0)));
    assert!(
        matches!(path.elements()[1], PathEl::CurveTo(_, _, end) if (end - Point::new(50.0, 0.0)).hypot() < 1e-4)
    );
}
#[test]
fn shaped_contour_scales_overlapping_radii() {
    let path = build_contour_path(rect(0.0, 0.0, 100.0, 100.0), [100.0; 4], CornerShape::Bevel);
    assert!(!path.contains(Point::new(5.0, 5.0)));
    for point in [
        Point::new(30.0, 30.0),
        Point::new(50.0, 50.0),
        Point::new(70.0, 30.0),
    ] {
        assert!(path.contains(point), "{point:?}");
    }
    for radius in [f32::MAX, f32::INFINITY] {
        let path = build_contour_path(
            rect(0.0, 0.0, 100.0, 100.0),
            [radius; 4],
            CornerShape::Bevel,
        );
        assert!(
            path.elements().iter().all(|el| match el {
                PathEl::MoveTo(p) | PathEl::LineTo(p) => p.x.is_finite() && p.y.is_finite(),
                PathEl::CurveTo(a, b, p) =>
                    [a, b, p].iter().all(|p| p.x.is_finite() && p.y.is_finite()),
                PathEl::QuadTo(a, p) => [a, p].iter().all(|p| p.x.is_finite() && p.y.is_finite()),
                PathEl::ClosePath => true,
            }),
            "{radius}"
        );
    }
}
#[test]
fn elliptical_radii_clamp_independently() {
    let path = super::build_contour_path_elliptical(
        rect(0.0, 0.0, 50.0, 25.0),
        [
            CornerRadius::new(80.0, 40.0),
            CornerRadius::ZERO,
            CornerRadius::ZERO,
            CornerRadius::ZERO,
        ],
        CornerShape::Round,
    );
    assert_eq!(path.elements()[0], PathEl::MoveTo(Point::new(0.0, 25.0)));
    assert!(
        matches!(path.elements()[1], PathEl::CurveTo(_, _, end) if (end - Point::new(50.0, 0.0)).hypot() < 1e-4)
    );
}
#[test]
fn contour_paths_are_closed_for_every_shape() {
    for shape in [
        CornerShape::Round,
        CornerShape::Bevel,
        CornerShape::Notch,
        CornerShape::Scoop,
        CornerShape::Square,
        CornerShape::Superellipse(2.0),
    ] {
        let path = build_contour_path(rect(5.0, 7.0, 100.0, 80.0), [20.0, 10.0, 15.0, 5.0], shape);
        assert!(
            matches!(path.elements().first(), Some(PathEl::MoveTo(_))),
            "{shape:?}"
        );
        assert_eq!(
            path.elements().last(),
            Some(&PathEl::ClosePath),
            "{shape:?}"
        );
        assert!(path.segments().count() >= 4, "{shape:?}");
    }
}
#[test]
fn uniform_solid_border_uses_edge_rects_or_one_ring_path() {
    let black = Rgba8::BLACK;
    let sink = borders(&spec(4.0, BorderStyleKind::Solid, black));
    assert_eq!(sink.rects.len(), 4);
    assert!(sink.paths.is_empty() && sink.rects.iter().all(|(_, c)| *c == black));
    let mut rounded = spec(4.0, BorderStyleKind::Solid, black);
    rounded.radii = [CornerRadius::circular(10.0); 4];
    let sink = borders(&rounded);
    assert_eq!(sink.paths.len(), 1);
    assert_eq!(moves(&sink.paths[0].0), 2);
}
#[test]
fn missing_top_edge_keeps_the_lower_corners_solid() {
    let mut border = spec(1.0, BorderStyleKind::Solid, Rgba8::BLACK);
    border.styles[0] = BorderStyleKind::None;
    border.widths.top = 0.0;
    border.colors[0] = Rgba8::WHITE;
    border.widths.left = 2.0;
    let sink = borders(&border);
    assert!(sink.paths.is_empty());
    assert_eq!(
        sink.rects,
        [
            (rect(0.0, 49.0, 100.0, 1.0), Rgba8::BLACK),
            (rect(0.0, 0.0, 2.0, 49.0), Rgba8::BLACK),
            (rect(99.0, 0.0, 1.0, 49.0), Rgba8::BLACK),
        ]
    );
}
#[test]
fn multi_color_border_emits_mitered_trapezoids_and_clips_when_rounded() {
    let mut border = spec(5.0, BorderStyleKind::Solid, Rgba8::BLACK);
    border.colors = [
        Rgba8::new(255, 0, 0, 255),
        Rgba8::new(0, 255, 0, 255),
        Rgba8::new(0, 0, 255, 255),
        Rgba8::new(255, 255, 0, 255),
    ];
    let sink = borders(&border);
    assert_eq!(sink.paths.len(), 4);
    assert!(sink.rects.is_empty());
    assert_eq!(sink.paths[0].1, border.colors[0]);
    assert_eq!(sink.paths[3].1, border.colors[3]);
    border.radii = [CornerRadius::circular(8.0); 4];
    let rounded = borders(&border);
    assert_eq!(rounded.clips.len(), 1);
    match &rounded.clips[0] {
        ClipShape::Path(path) => assert_eq!(moves(path), 2, "outer and inner rounded contours"),
        other => panic!("expected rounded ring path clip, got {other:?}"),
    }
}
#[test]
fn double_dashed_dotted_and_zero_width_borders() {
    let color = Rgba8::BLACK;
    let mut double = spec(9.0, BorderStyleKind::Double, color);
    double.colors[1] = Rgba8::WHITE;
    assert_eq!(borders(&double).paths.len(), 8);
    let mut rounded_double = spec(9.0, BorderStyleKind::Double, color);
    rounded_double.radii = [CornerRadius::circular(12.0); 4];
    let sink = borders(&rounded_double);
    assert!(matches!(&sink.clips[0], ClipShape::Path(p) if moves(p) == 2));
    let mut dashed = spec(4.0, BorderStyleKind::Dashed, color);
    dashed.styles[1] = BorderStyleKind::Dotted;
    let sink = borders(&dashed);
    assert!(sink.rects.len() > 4 && sink.paths.is_empty());
    let wide = borders(&spec(10.0, BorderStyleKind::Dashed, color));
    let top: Vec<&(PhysicalRect, Rgba8)> = wide
        .rects
        .iter()
        .filter(|(r, _)| r.y == 0.0 && r.height == 10.0)
        .collect();
    assert_eq!(top.len(), 4);
    assert_close(top[0].0.x, 0.0);
    assert_close(top[0].0.width, 20.0);
    assert_close(top[1].0.x, 30.0);
    assert_close(top[1].0.width, 20.0);
    assert_close(top[3].0.x, 90.0);
    assert_close(top[3].0.width, 10.0);
    let mut rounded_dashed = spec(4.0, BorderStyleKind::Dashed, color);
    rounded_dashed.radii = [CornerRadius::circular(10.0); 4];
    let sink = borders(&rounded_dashed);
    assert!(sink.rects.len() > 4);
    assert!(matches!(&sink.clips[0], ClipShape::Path(p) if moves(p) == 2));
    assert!(borders(&spec(0.0, BorderStyleKind::Solid, color))
        .rects
        .is_empty());
    assert!(
        borders(&spec(4.0, BorderStyleKind::Solid, Rgba8::TRANSPARENT))
            .rects
            .is_empty()
    );
}
#[test]
fn groove_ridge_emit_two_bands_and_inset_outset_one_shade_per_side() {
    let base = Rgba8::new(120, 120, 120, 255);
    for style in [BorderStyleKind::Groove, BorderStyleKind::Ridge] {
        let sink = borders(&spec(8.0, style, base));
        assert_eq!(sink.paths.len(), 8, "{style:?}");
        assert_ne!(sink.paths[0].1, sink.paths[1].1, "{style:?}");
        assert_ne!(sink.paths[0].1, sink.paths[2].1, "{style:?}");
    }
    for style in [BorderStyleKind::Inset, BorderStyleKind::Outset] {
        let sink = borders(&spec(8.0, style, base));
        assert_eq!(sink.paths.len(), 4, "{style:?}");
        assert_eq!(
            sink.paths[0].1, sink.paths[3].1,
            "top and left share a shade for {style:?}"
        );
        assert_eq!(
            sink.paths[1].1, sink.paths[2].1,
            "right and bottom share a shade for {style:?}"
        );
        assert_ne!(sink.paths[0].1, sink.paths[1].1, "{style:?}");
        let top_lighter = sink.paths[0].1 .0[0] > base.0[0];
        assert_eq!(top_lighter, style == BorderStyleKind::Outset, "{style:?}");
    }
}
#[test]
fn groove_shades_scale_the_peak_channel() {
    let groove = |rgb: [u8; 3]| {
        let color = Rgba8::new(rgb[0], rgb[1], rgb[2], 255);
        let sink = borders(&spec(10.0, BorderStyleKind::Groove, color));
        (sink.paths[0].1, sink.paths[1].1)
    };
    assert_eq!(
        groove([0x88, 0x88, 0x88]),
        (Rgba8::new(52, 52, 52, 255), Rgba8::new(220, 220, 220, 255))
    );
    assert_eq!(
        groove([0xff, 0x00, 0x00]),
        (Rgba8::new(171, 0, 0, 255), Rgba8::new(255, 0, 0, 255))
    );
    assert_eq!(
        groove([0x12, 0x34, 0x56]),
        (Rgba8::new(0, 1, 2, 255), Rgba8::new(36, 103, 170, 255))
    );
}
#[test]
fn outline_paints_outside_border_box() {
    let mut sink = RecordingSink::default();
    paint_outline(
        &mut sink,
        rect(10.0, 10.0, 40.0, 20.0),
        [CornerRadius::ZERO; 4],
        2.0,
        3.0,
        BorderStyleKind::Solid,
        Rgba8::BLACK,
    );
    assert_eq!(sink.paths.len(), 1);
    let bounds = sink.paths[0].0.bounding_box();
    assert!((bounds.x0 - 5.0).abs() < 1e-4 && (bounds.x1 - 55.0).abs() < 1e-4);
    let rounded = [CornerRadius::circular(6.0); 4];
    let mut sink = RecordingSink::default();
    paint_outline(
        &mut sink,
        rect(10.0, 10.0, 40.0, 20.0),
        rounded,
        2.0,
        3.0,
        BorderStyleKind::Solid,
        Rgba8::BLACK,
    );
    assert_eq!(sink.paths.len(), 1);
    assert_eq!(moves(&sink.paths[0].0), 2);
}

#[test]
fn dashed_and_dotted_outlines_follow_rounded_contour() {
    for style in [BorderStyleKind::Dashed, BorderStyleKind::Dotted] {
        let mut sink = RecordingSink::default();
        paint_outline(
            &mut sink,
            rect(10.0, 10.0, 40.0, 20.0),
            [CornerRadius::circular(8.0); 4],
            2.0,
            1.0,
            style,
            Rgba8::BLACK,
        );
        assert_eq!(sink.stroked_paths.len(), 1, "{style:?}");
        let (path, width, color) = &sink.stroked_paths[0];
        assert_close(*width, 2.0);
        assert_eq!(*color, Rgba8::BLACK);
        assert!(moves(path) > 1, "dashes are separate subpaths");
        let bounds = path.bounding_box();
        assert!(
            (bounds.x0 - 8.0).abs() < 0.5 && (bounds.x1 - 52.0).abs() < 0.5,
            "{style:?}: {bounds:?}"
        );
    }
}

#[test]
fn double_and_3d_outlines_respect_rounded_border_radius() {
    for style in [
        BorderStyleKind::Double,
        BorderStyleKind::Groove,
        BorderStyleKind::Ridge,
        BorderStyleKind::Inset,
        BorderStyleKind::Outset,
    ] {
        let mut sink = RecordingSink::default();
        paint_outline(
            &mut sink,
            rect(10.0, 10.0, 40.0, 20.0),
            [CornerRadius::circular(6.0); 4],
            6.0,
            1.0,
            style,
            Rgba8::new(120, 120, 120, 255),
        );
        assert_eq!(sink.clips.len(), 1, "{style:?} clips to rounded ring");
        assert!(
            matches!(&sink.clips[0], ClipShape::Path(p) if moves(p) == 2),
            "{style:?}"
        );
        assert!(sink.paths.len() >= 4, "{style:?} paints beveled bands");
    }
}
#[test]
fn box_shadows_paint_in_reverse_order_with_spread_and_inset() {
    let top = shadow(Rgba8::new(255, 0, 0, 255), 4.0, 0.0, false);
    let bottom = shadow(Rgba8::new(0, 0, 255, 255), 0.0, 5.0, false);
    let sink = shadows(CornerShape::Bevel, &[top, bottom]);
    assert_eq!(sink.paths.len(), 1);
    assert_eq!(sink.paths[0].1, bottom.color);
    let bounds = sink.paths[0].0.bounding_box();
    assert!((bounds.x0 + 3.0).abs() < 1e-4 && (bounds.y0 + 2.0).abs() < 1e-4);
    assert!((bounds.x1 - 107.0).abs() < 1e-4 && (bounds.y1 - 58.0).abs() < 1e-4);
    assert_eq!(sink.shadows.len(), 1);
    assert_eq!(sink.shadows[0].color, top.color);
    assert!(sink.shadows[0].radii[0] > 10.0);
    let inset = shadow(Rgba8::new(0, 255, 0, 255), 0.0, 4.0, true);
    let sink = shadows(CornerShape::Bevel, &[inset]);
    assert_eq!(sink.paths.len(), 1);
    assert_eq!(moves(&sink.paths[0].0), 2);
    let rounded = shadow(Rgba8::new(0, 255, 0, 255), 0.0, 4.0, true);
    let sink = shadows(CornerShape::Round, &[rounded]);
    assert_eq!(sink.shadows.len(), 1);
    assert!(sink.shadows[0].inset);
}
#[test]
fn outset_shadow_clip_can_be_skipped_for_opaque_backgrounds() {
    let plain = shadow(Rgba8::new(0, 0, 0, 255), 0.0, 10.0, false);
    let mut clipped = RecordingSink::default();
    paint_box_shadows(
        &mut clipped,
        rect(0.0, 0.0, 100.0, 50.0),
        [10.0; 4],
        [CornerShape::Round; 4],
        &[plain],
        None,
        None,
        super::OutsetShadowClip::ToBorderShape,
    );
    assert_eq!(clipped.paths.len(), 1);
    assert_eq!(clipped.clips.len(), 1);
    let mut unclipped = RecordingSink::default();
    paint_box_shadows(
        &mut unclipped,
        rect(0.0, 0.0, 100.0, 50.0),
        [10.0; 4],
        [CornerShape::Round; 4],
        &[plain],
        None,
        None,
        super::OutsetShadowClip::Unclipped,
    );
    assert_eq!(unclipped.paths.len(), 1);
    assert!(unclipped.clips.is_empty());
}
#[test]
fn spread_radii_clamp_overlapping_border_radii_first() {
    let bounds = rect(0.0, 0.0, 100.0, 50.0);
    let spread = spread_shadow_radii([CornerRadius::new(80.0, 40.0); 4], bounds, 10.0);
    assert_close(spread[0].rx, 60.0);
    assert_close(spread[0].ry, 35.0);
}
#[test]
fn collapsed_bands_split_odd_widths_toward_the_lower_pixel() {
    assert_eq!(
        snapped_collapsed_band(8.5, 0.0, 25.0, 10.0),
        rect(8.0, 0.0, 25.0, 10.0)
    );
    assert_eq!(
        snapped_collapsed_band(9.0, 0.5, 24.0, 5.0),
        rect(9.0, 0.0, 24.0, 5.0)
    );
    assert_eq!(
        snapped_collapsed_band(19.656, 0.0, 3.0, 9.4),
        rect(20.0, 0.0, 3.0, 9.0)
    );
}
fn collapsed_edge(width: f32, color: Rgba8, side: u8) -> CollapsedCandidate {
    CollapsedCandidate {
        edge: CollapsedEdge {
            width,
            style: BorderStyleKind::Solid,
            hidden: false,
            color,
            side,
        },
        elem: 5,
        order: 0,
    }
}

#[allow(clippy::type_complexity)]
fn assert_painted_paths(sink: &RecordingSink, expected: &[(Rgba8, (f32, f32, f32, f32))]) {
    assert_eq!(sink.paths.len(), expected.len());
    for (index, (color, bounds)) in expected.iter().enumerate() {
        let (path, got_color) = &sink.paths[index];
        assert_eq!(got_color, color, "path {index} color");
        let b = path.bounding_box();
        assert_close(b.x0 as f32, bounds.0);
        assert_close(b.y0 as f32, bounds.1);
        assert_close((b.x1 - b.x0) as f32, bounds.2);
        assert_close((b.y1 - b.y0) as f32, bounds.3);
    }
}
#[test]
fn collapsed_band_uses_local_row_indices() {
    let blue = Rgba8::new(0, 0, 255, 255);
    let green = Rgba8::new(0, 128, 0, 255);
    let red = Rgba8::new(255, 0, 0, 255);
    let black = Rgba8::BLACK;
    let white = Rgba8::new(255, 255, 255, 255);
    let mut h = vec![EMPTY_COLLAPSED_CANDIDATE; 4];
    let mut v = vec![EMPTY_COLLAPSED_CANDIDATE; 3];
    h[0] = collapsed_edge(10.0, blue, 0);
    h[1] = collapsed_edge(10.0, blue, 0);
    h[2] = collapsed_edge(10.0, red, 2);
    h[3] = collapsed_edge(10.0, red, 2);
    v[0] = collapsed_edge(10.0, green, 3);
    v[1] = collapsed_edge(10.0, black, 1);
    v[2] = collapsed_edge(10.0, white, 1);
    let xs = [0.0, 10.0, 20.0];
    let ys = [0.0, 10.0, 20.0, 30.0];
    let origin = PhysicalPoint { x: 0.0, y: 0.0 };
    let mut sink = RecordingSink::default();
    paint_collapsed_edges(&mut sink, &h, &v, &xs, &ys, origin, 2, 3, false, 1, 2);
    assert_painted_paths(
        &sink,
        &[
            (green, (-5.0, 5.0, 10.0, 20.0)),
            (blue, (-5.0, 5.0, 20.0, 10.0)),
            (blue, (15.0, 5.0, 10.0, 10.0)),
            (black, (5.0, 5.0, 10.0, 20.0)),
            (white, (15.0, 5.0, 10.0, 20.0)),
            (red, (-5.0, 15.0, 20.0, 10.0)),
            (red, (15.0, 15.0, 10.0, 10.0)),
        ],
    );
}

#[test]
fn collapsed_border_corners_follow_width_then_side_order() {
    let blue = Rgba8::new(0, 0, 255, 255);
    let green = Rgba8::new(0, 128, 0, 255);
    let purple = Rgba8::new(128, 0, 128, 255);
    let orange = Rgba8::new(255, 165, 0, 255);
    let yellow = Rgba8::new(255, 255, 0, 255);
    let cyan = Rgba8::new(0, 255, 255, 255);
    let pink = Rgba8::new(255, 192, 203, 255);
    let fuchsia = Rgba8::new(255, 0, 255, 255);
    let black = Rgba8::new(0, 0, 0, 255);
    let gray = Rgba8::new(128, 128, 128, 255);
    let olive = Rgba8::new(128, 128, 0, 255);
    let maroon = Rgba8::new(128, 0, 0, 255);
    let mut h = vec![EMPTY_COLLAPSED_CANDIDATE; 6];
    let mut v = vec![EMPTY_COLLAPSED_CANDIDATE; 6];
    h[0] = collapsed_edge(20.0, blue, 0);
    h[1] = collapsed_edge(20.0, yellow, 0);
    h[2] = collapsed_edge(20.0, purple, 2);
    h[3] = collapsed_edge(20.0, pink, 2);
    h[4] = collapsed_edge(20.0, black, 2);
    h[5] = collapsed_edge(20.0, maroon, 2);
    v[0] = collapsed_edge(20.0, orange, 3);
    v[1] = collapsed_edge(20.0, green, 1);
    v[2] = collapsed_edge(20.0, cyan, 1);
    v[3] = collapsed_edge(20.0, gray, 3);
    v[4] = collapsed_edge(20.0, fuchsia, 1);
    v[5] = collapsed_edge(20.0, olive, 1);
    let xs = [10.0, 50.0, 90.0];
    let ys = [10.0, 50.0, 90.0];
    let origin = PhysicalPoint { x: 0.0, y: 0.0 };
    let mut ltr = RecordingSink::default();
    paint_collapsed_edges(&mut ltr, &h, &v, &xs, &ys, origin, 2, 2, false, 0, 2);
    assert_painted_paths(
        &ltr,
        &[
            (orange, (0.0, 0.0, 20.0, 60.0)),
            (gray, (0.0, 40.0, 20.0, 60.0)),
            (blue, (0.0, 0.0, 60.0, 20.0)),
            (yellow, (60.0, 0.0, 40.0, 20.0)),
            (green, (40.0, 0.0, 20.0, 60.0)),
            (cyan, (80.0, 0.0, 20.0, 60.0)),
            (fuchsia, (40.0, 40.0, 20.0, 60.0)),
            (olive, (80.0, 40.0, 20.0, 60.0)),
            (purple, (0.0, 40.0, 60.0, 20.0)),
            (pink, (60.0, 40.0, 40.0, 20.0)),
            (black, (0.0, 80.0, 60.0, 20.0)),
            (maroon, (60.0, 80.0, 40.0, 20.0)),
        ],
    );
    let mut rtl = RecordingSink::default();
    paint_collapsed_edges(&mut rtl, &h, &v, &xs, &ys, origin, 2, 2, true, 0, 2);
    assert_painted_paths(
        &rtl,
        &[
            (green, (40.0, 0.0, 20.0, 60.0)),
            (cyan, (80.0, 0.0, 20.0, 60.0)),
            (fuchsia, (40.0, 40.0, 20.0, 60.0)),
            (olive, (80.0, 40.0, 20.0, 60.0)),
            (blue, (0.0, 0.0, 40.0, 20.0)),
            (yellow, (40.0, 0.0, 60.0, 20.0)),
            (orange, (0.0, 0.0, 20.0, 60.0)),
            (gray, (0.0, 40.0, 20.0, 60.0)),
            (purple, (0.0, 40.0, 40.0, 20.0)),
            (pink, (40.0, 40.0, 60.0, 20.0)),
            (black, (0.0, 80.0, 40.0, 20.0)),
            (maroon, (40.0, 80.0, 60.0, 20.0)),
        ],
    );
}
