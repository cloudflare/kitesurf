use super::line_box::{paint_line_boxes_with_context, LineInlineCache};
use super::{linear_gradient_endpoints, paint_backgrounds, paint_form_control, paint_line_boxes};
use super::{
    BackgroundLayer, FormControlPaintSpec, InlinePieceTotals, LinePaintContext,
    TextDecorationFlags, TextDecorationSpec,
};
use crate::rect;
use crate::selected_text::SelectedTexts;
use crate::borders_shadows::CornerRadius;
use crate::{
    BlendModeKind, ClipShape, FilterOp, GradientSpace, GradientStop, PaintGlyph, PaintGlyphRun,
    PaintPartKind, PaintSink, Rgba8,
};
use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};
use wave_layout::box_tree::PseudoSource;
use wave_layout::fragment::{FragmentInit, FragmentPayload, FragmentTree, LineBox, LineItem};
use wave_layout::view::{LayoutView, Piece};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize};
use wave_layout::BoxId;
use wave_text::shape::ShapedGlyph;

type GlyphRun = (Rgba8, f32, bool, Vec<PaintGlyph>);

#[derive(Default)]
struct RecordingSink {
    fills: Vec<(PhysicalRect, Rgba8)>,
    images: Vec<(PhysicalRect, u64)>,
    transforms: Vec<[f64; 6]>,
    opacities: Vec<f32>,
    parts: Vec<PaintPartKind>,
    glyph_runs: Vec<GlyphRun>,
    gradients: Vec<(&'static str, PhysicalRect)>,
    gradient_stops: Vec<Vec<GradientStop>>,
    form_texts: Vec<(PhysicalRect, String, Rgba8)>,
    layer_filters: Vec<Vec<FilterOp>>,
    layers: Vec<(BlendModeKind, f32)>,
    events: Vec<&'static str>,
    repeat_images: bool,
    repeats: Vec<(PhysicalRect, PhysicalRect, u64)>,
    frame: Option<PhysicalRect>,
}

impl PaintSink for RecordingSink {
    fn push_transform(&mut self, m: [f64; 6]) {
        self.transforms.push(m);
    }
    fn pop_transform(&mut self) {}
    fn push_clip(&mut self, _: ClipShape) {}
    fn pop_clip(&mut self) {}
    fn push_opacity(&mut self, a: f32) {
        self.opacities.push(a);
    }
    fn pop_opacity(&mut self) {}
    fn push_layer_filter(&mut self, filters: &[FilterOp]) {
        self.layer_filters.push(filters.to_vec());
        self.events.push("layer_filter");
    }
    fn push_layer(&mut self, blend: BlendModeKind, alpha: f32, _: Option<ClipShape>) {
        self.layers.push((blend, alpha));
        self.events.push("layer");
    }
    fn pop_layer(&mut self) {
        self.events.push("/layer");
    }
    fn fill_rect(&mut self, r: PhysicalRect, c: Rgba8) {
        self.fills.push((r, c));
        self.events.push("fill");
    }
    fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) {
        self.glyph_runs.push((
            run.color,
            run.baseline_y,
            run.is_vertical,
            run.glyphs.to_vec(),
        ));
        self.events.push("glyph");
    }
    fn bounds_outside(&self, bounds: PhysicalRect) -> bool {
        let Some(f) = self.frame else { return false };
        bounds.x + bounds.width < f.x
            || bounds.x > f.x + f.width
            || bounds.y + bounds.height < f.y
            || bounds.y > f.y + f.height
    }
    fn draw_image_ref(&mut self, r: PhysicalRect, h: u64) {
        self.images.push((r, h));
    }
    fn fill_image_repeat(&mut self, area: PhysicalRect, tile: PhysicalRect, h: u64) -> bool {
        if self.repeat_images {
            self.repeats.push((area, tile, h));
        }
        self.repeat_images
    }
    fn draw_linear_gradient(
        &mut self,
        r: PhysicalRect,
        _: [f32; 2],
        _: [f32; 2],
        s: &[GradientStop],
    ) {
        self.record_gradient("linear", r, s);
    }
    fn draw_linear_gradient_repeating(
        &mut self,
        r: PhysicalRect,
        _: [f32; 2],
        _: [f32; 2],
        s: &[GradientStop],
    ) {
        self.record_gradient("linear-repeating", r, s);
    }
    fn draw_radial_gradient(
        &mut self,
        r: PhysicalRect,
        _: [f32; 2],
        _: [f32; 2],
        s: &[GradientStop],
    ) {
        self.record_gradient("radial", r, s);
    }
    fn draw_radial_gradient_repeating(
        &mut self,
        r: PhysicalRect,
        _: [f32; 2],
        _: [f32; 2],
        s: &[GradientStop],
    ) {
        self.record_gradient("radial-repeating", r, s);
    }
    fn draw_conic_gradient(&mut self, r: PhysicalRect, _: [f32; 2], _: f32, s: &[GradientStop]) {
        self.record_gradient("conic", r, s);
    }
    fn draw_conic_gradient_repeating(
        &mut self,
        r: PhysicalRect,
        _: [f32; 2],
        _: f32,
        s: &[GradientStop],
    ) {
        self.record_gradient("conic-repeating", r, s);
    }
    fn draw_form_control_text(&mut self, r: PhysicalRect, text: &str, color: Rgba8) {
        self.form_texts.push((r, text.to_owned(), color));
    }
    fn begin_part(&mut self, _: NodeId, p: PaintPartKind) {
        self.parts.push(p);
        self.events.push("part");
    }
    fn end_part(&mut self) {
        self.events.push("end");
    }
}

impl RecordingSink {
    fn record_gradient(&mut self, kind: &'static str, r: PhysicalRect, s: &[GradientStop]) {
        self.gradients.push((kind, r));
        self.gradient_stops.push(s.to_vec());
    }
}

fn node(i: u32) -> NodeId {
    NodeId::from_index(i).expect("node id")
}
fn assert_close(a: f32, e: f32) {
    assert!((a - e).abs() < 1e-3, "expected {e}, got {a}");
}
fn assert_rect_close(a: PhysicalRect, e: PhysicalRect) {
    assert_close(a.x, e.x);
    assert_close(a.y, e.y);
    assert_close(a.width, e.width);
    assert_close(a.height, e.height);
}
fn fragment(tree: &mut FragmentTree, payload: FragmentPayload) -> Piece {
    let box_id = BoxId::from_index(0).expect("box id");
    let id = tree.alloc_fragment(FragmentInit::new(box_id, None, PhysicalRect::default()));
    tree.get_mut(id).expect("fragment").set_payload(payload);
    LayoutView::for_paint(tree).piece(id)
}
fn glyph(id: u32, cluster: u32) -> ShapedGlyph {
    ShapedGlyph {
        glyph_id: id,
        cluster,
        ..Default::default()
    }
}
fn line(tree: &mut FragmentTree, baseline: f32, items: &[LineItem]) -> LineBox {
    let (item_start, item_len) = tree.push_line_items(items);
    LineBox {
        baseline,
        item_start,
        item_len,
        ..Default::default()
    }
}
fn text_run(n: u32, gs: u32, gl: u32, se: u32, vert: bool) -> LineItem {
    LineItem::TextRun {
        node_id: Some(node(n)),
        generated_by: None,
        font_id: 4,
        font_size_px: 16.0,
        glyph_start: gs,
        glyph_len: gl,
        source_start: 0,
        source_end: se,
        x: 5.0,
        y: 0.0,
        width: 15.0,
        is_rtl: false,
        is_vertical: vert,
    }
}
fn paint_control(n: u32, control: PhysicalRect, spec: &FormControlPaintSpec) -> RecordingSink {
    let mut sink = RecordingSink::default();
    paint_form_control(&mut sink, Some(node(n)), control, spec);
    sink
}

#[test]
fn tiled_background_skips_offscreen_tiles() {
    let tiled = |image_hash, size| BackgroundLayer::TiledImage {
        image_hash,
        tile_size: PhysicalSize {
            width: size,
            height: size,
        },
        tile_position: PhysicalPoint { x: 0.0, y: 0.0 },
        repeat_x: true,
        repeat_y: true,
        clip: None,
    };
    let mut sink = RecordingSink::default();
    let border = rect(0.0, 0.0, 1000.0, 1000.0);
    paint_backgrounds(
        &mut sink,
        Some(node(0)),
        border,
        [CornerRadius::ZERO; 4],
        rect(500.0, 500.0, 20.0, 20.0),
        &[tiled(7, 10.0)],
    );
    assert_eq!(sink.parts, [PaintPartKind::Background]);
    assert_eq!(sink.images.len(), 4);
    for (tile, hash) in &sink.images {
        assert_eq!(*hash, 7);
        assert!(tile.x >= 500.0 && tile.x < 520.0);
        assert!(tile.y >= 500.0 && tile.y < 520.0);
    }
    let mut capped = RecordingSink::default();
    let wide = rect(0.0, 0.0, 2048.0, 2.0);
    paint_backgrounds(
        &mut capped,
        Some(node(0)),
        wide,
        [CornerRadius::ZERO; 4],
        wide,
        &[tiled(9, 1.0)],
    );
    assert_eq!(capped.images.len(), 2048 * 2);
}

#[test]
fn capped_tiled_image_fills_its_whole_area_in_one_repeat_draw() {
    let tiled = |size: f32, position: PhysicalPoint, repeat_y: bool| BackgroundLayer::TiledImage {
        image_hash: 5,
        tile_size: PhysicalSize {
            width: size,
            height: size,
        },
        tile_position: position,
        repeat_x: true,
        repeat_y,
        clip: None,
    };
    let paint = |border: PhysicalRect, viewport: PhysicalRect, layer: BackgroundLayer| {
        let mut sink = RecordingSink {
            repeat_images: true,
            ..RecordingSink::default()
        };
        paint_backgrounds(
            &mut sink,
            Some(node(0)),
            border,
            [CornerRadius::ZERO; 4],
            viewport,
            &[layer],
        );
        sink
    };
    let origin = PhysicalPoint { x: 0.0, y: 0.0 };
    let canvas = rect(0.0, 0.0, 800.0, 600.0);
    let page = rect(0.0, 0.0, 800.0, 5000.0);
    let full = paint(page, canvas, tiled(1.0, origin, true));
    assert!(
        full.images.is_empty(),
        "a capped layer still drew {} tiles",
        full.images.len()
    );
    assert_eq!(full.repeats, [(canvas, rect(0.0, 0.0, 1.0, 1.0), 5)]);
    let row = paint(
        page,
        canvas,
        tiled(1.0, PhysicalPoint { x: 0.5, y: 40.0 }, false),
    );
    assert_eq!(
        row.repeats,
        [(rect(0.0, 40.0, 800.0, 1.0), rect(0.5, 40.0, 1.0, 1.0), 5)]
    );
    let uncapped = paint(page, canvas, tiled(10.0, origin, true));
    assert!(uncapped.repeats.is_empty());
    assert_eq!(uncapped.images.len(), 80 * 60);
}

#[test]
fn gradient_layers_emit_their_kinds() {
    let mut sink = RecordingSink::default();
    let border = rect(0.0, 0.0, 100.0, 50.0);
    let layers = [
        BackgroundLayer::LinearGradient {
            rect: border,
            angle_deg: 90.0,
            stops: Vec::new(),
            space: GradientSpace::Srgb,
            repeating: false,
            repeat: [true, true],
            clip: None,
        },
        BackgroundLayer::RadialGradient {
            rect: border,
            center: [50.0, 25.0],
            radii: [25.0, 25.0],
            stops: Vec::new(),
            space: GradientSpace::Srgb,
            repeating: false,
            repeat: [true, true],
            clip: None,
        },
        BackgroundLayer::ConicGradient {
            rect: border,
            center: [50.0, 25.0],
            angle_deg: 0.0,
            stops: Vec::new(),
            space: GradientSpace::Srgb,
            repeating: false,
            repeat: [true, true],
            clip: None,
        },
    ];
    paint_backgrounds(
        &mut sink,
        Some(node(0)),
        border,
        [CornerRadius::ZERO; 4],
        border,
        &layers,
    );
    assert_eq!(
        sink.gradients
            .iter()
            .map(|(kind, _)| *kind)
            .collect::<Vec<_>>(),
        ["linear", "radial", "conic"]
    );
}

#[test]
fn subpixel_repeated_gradient_tile_is_snapped_to_one_pixel() {
    let tile = rect(0.0, 0.0, 0.01, 0.01);
    let layer = BackgroundLayer::LinearGradient {
        rect: tile,
        angle_deg: 90.0,
        stops: Vec::new(),
        space: GradientSpace::Srgb,
        repeating: false,
        repeat: [true, true],
        clip: None,
    };
    let mut sink = RecordingSink::default();
    let box_rect = rect(0.0, 0.0, 20.0, 20.0);
    paint_backgrounds(
        &mut sink,
        Some(node(0)),
        box_rect,
        [CornerRadius::ZERO; 4],
        box_rect,
        &[layer],
    );
    assert!(
        sink.gradients.len() <= 400,
        "drew {} tiles",
        sink.gradients.len()
    );
    let (mut min_x, mut min_y) = (f32::MAX, f32::MAX);
    let (mut max_x, mut max_y) = (f32::MIN, f32::MIN);
    for (_, r) in &sink.gradients {
        min_x = min_x.min(r.x);
        min_y = min_y.min(r.y);
        max_x = max_x.max(r.x + r.width);
        max_y = max_y.max(r.y + r.height);
    }
    assert_rect_close(rect(min_x, min_y, max_x - min_x, max_y - min_y), box_rect);
}

#[test]
fn linear_gradient_endpoints_follow_css_angles() {
    let box_rect = rect(10.0, 20.0, 100.0, 50.0);
    let cases = [
        (0.0, [60.0, 70.0], [60.0, 20.0]),
        (90.0, [10.0, 45.0], [110.0, 45.0]),
        (180.0, [60.0, 20.0], [60.0, 70.0]),
    ];
    for (angle, start_expected, end_expected) in cases {
        let (start, end) = linear_gradient_endpoints(box_rect, angle);
        assert_close(start[0], start_expected[0]);
        assert_close(start[1], start_expected[1]);
        assert_close(end[0], end_expected[0]);
        assert_close(end[1], end_expected[1]);
    }
}

#[test]
fn round_half_away_matches_f32_round() {
    let values = [
        -0.0f32,
        -0.5,
        0.49999997,
        8388609.0,
        -8388609.0,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
        0.5,
        -1.5,
        2.5,
        0.25,
        -0.25,
        1.0e30,
        -1.0e-30,
    ];
    for v in values {
        let (got, want) = (super::text_run::round_half_away(v), v.round());
        assert!(
            got.to_bits() == want.to_bits() || (got.is_nan() && want.is_nan()),
            "round_half_away({v}) = {got}, f32::round = {want}"
        );
    }
}

#[test]
fn snap_glyph_x_never_returns_a_non_finite_position() {
    assert_eq!(super::text_run::snap_glyph_x(f32::NAN), 0.0);
    assert_eq!(super::text_run::snap_glyph_x(f32::INFINITY), 0.0);
    assert_eq!(super::text_run::snap_glyph_x(f32::NEG_INFINITY), 0.0);
    assert_close(super::text_run::snap_glyph_x(1.13), 1.25);
    assert_close(super::text_run::snap_glyph_x(-1.13), -1.25);
}

#[test]
fn culled_long_run_keeps_the_glyphs_of_the_uncut_run() {
    let shaped: Vec<ShapedGlyph> = (0..5000u32)
        .map(|i| ShapedGlyph {
            x_advance: 8.0,
            x_offset: (i % 3) as f32 * 0.5,
            y_offset: -0.5,
            ..glyph(1000 + i % 700, i / 2)
        })
        .collect();
    let frame = rect(0.0, 0.0, 300.0, 120.0);
    let paint_run = |scroll: f32, rtl: bool, frame: Option<PhysicalRect>| -> Vec<PaintGlyph> {
        let mut tree = FragmentTree::new();
        let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
        let item = LineItem::TextRun {
            node_id: Some(node(1)),
            generated_by: None,
            font_id: 4,
            font_size_px: 16.0,
            glyph_start,
            glyph_len,
            source_start: 0,
            source_end: 3000,
            x: 0.0,
            y: 0.0,
            width: 40_000.0,
            is_rtl: rtl,
            is_vertical: false,
        };
        let line_box = line(&mut tree, 12.0, std::slice::from_ref(&item));
        let (start, len) = tree.push_lines([line_box]);
        let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
        let view = LayoutView::for_paint(&tree);
        let ctx = LinePaintContext {
            scrolled: PhysicalPoint::default(),
            doc: None,
            frag_node: None,
            abs_origin: PhysicalPoint { x: -scroll, y: 0.0 },
            text_color: Rgba8::new(0, 0, 0, 255),
            opacity: 1.0,
            decoration: None,
            viewport_clip: frame.unwrap_or(rect(-1.0e7, -1.0e7, 2.0e7, 2.0e7)),
            provider: None,
            fragment_hidden: false,
            inline_piece_totals: InlinePieceTotals::default(),
            selection: None,
        };
        let style = super::text_run::ResolvedTextRunStyle {
            color: Rgba8::new(0, 0, 0, 255),
            opacity: 1.0,
            decorations: super::decorations::DecorationList::new(),
            shadows: Vec::new(),
            glyph_style: crate::GlyphRunStyle::default(),
            rtl_override: false,
        };
        let mut sink = RecordingSink {
            frame,
            ..Default::default()
        };
        let mut scratch = Vec::new();
        let decorations: rustc_hash::FxHashMap<NodeId, PhysicalRect> = Default::default();
        super::text_run::paint_text_run(
            &mut sink,
            view,
            frag,
            None,
            &decorations,
            &line_box,
            &item,
            &ctx,
            &style,
            None,
            None,
            &mut scratch,
            &mut Default::default(),
        );
        sink.glyph_runs.remove(0).3
    };
    let fields = |g: &PaintGlyph| {
        (
            g.glyph_id,
            g.x.to_bits(),
            g.y.to_bits(),
            g.source_start,
            g.source_end,
        )
    };
    for rtl in [false, true] {
        for scroll in [0.0, 20_000.0, 39_000.0] {
            let all = paint_run(scroll, rtl, None);
            assert_eq!(all.len(), 5000);
            let cut = paint_run(scroll, rtl, Some(frame));
            assert!(
                cut.len() < all.len(),
                "rtl {rtl} scroll {scroll} kept every glyph"
            );
            let at = all
                .iter()
                .position(|g| fields(g) == fields(&cut[0]))
                .expect("the first kept glyph is in the uncut run");
            for (i, g) in cut.iter().enumerate() {
                assert_eq!(
                    fields(g),
                    fields(&all[at + i]),
                    "rtl {rtl} scroll {scroll} glyph {i}"
                );
            }
            for g in all.iter().filter(|g| g.x >= 0.0 && g.x <= 300.0) {
                assert!(
                    cut.iter().any(|c| fields(c) == fields(g)),
                    "rtl {rtl} scroll {scroll} lost the glyph at {}",
                    g.x
                );
            }
        }
    }
}

#[test]
fn run_extent_keeps_the_float_minimum_rules() {
    use wave_layout::fragment::FragmentGlyph;
    let glyph = |advance: f32, x_offset: f32, y_offset: f32| FragmentGlyph {
        glyph_id: 1,
        cluster: 0,
        advance,
        x_offset,
        y_offset,
    };
    // What f32::min and f32::max gave: a NaN operand is ignored, an infinite bound is not.
    let reference = |glyphs: &[FragmentGlyph]| -> Option<(f32, f32, f32, f32, f32)> {
        let (mut total, mut min_x, mut max_x) = (0.0_f32, f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for glyph in glyphs {
            if !glyph.advance.is_finite() || glyph.advance < 0.0 {
                return None;
            }
            total += glyph.advance;
            min_x = min_x.min(glyph.x_offset);
            max_x = max_x.max(glyph.x_offset);
            min_y = min_y.min(glyph.y_offset);
            max_y = max_y.max(glyph.y_offset);
        }
        if !total.is_finite() || !min_x.is_finite() || !min_y.is_finite() {
            return None;
        }
        Some((total, min_x, max_x, min_y, max_y))
    };
    let cases: Vec<Vec<FragmentGlyph>> = vec![
        vec![glyph(2.0, 0.0, 0.0), glyph(3.0, -1.5, 2.5)],
        vec![glyph(2.0, f32::NAN, 0.0), glyph(3.0, 1.0, f32::NAN)],
        vec![glyph(2.0, f32::NAN, f32::NAN)],
        vec![glyph(2.0, f32::INFINITY, 0.0)],
        vec![glyph(2.0, 0.0, f32::NEG_INFINITY)],
        vec![glyph(f32::NAN, 0.0, 0.0)],
        vec![glyph(-1.0, 0.0, 0.0)],
        vec![glyph(f32::INFINITY, 0.0, 0.0)],
        vec![glyph(f32::MAX, 0.0, 0.0), glyph(f32::MAX, 0.0, 0.0)],
        vec![],
    ];
    for (i, glyphs) in cases.iter().enumerate() {
        assert_eq!(
            super::line_box::run_extent(glyphs),
            reference(glyphs),
            "case {i}"
        );
    }
    let mixed = [glyph(2.0, f32::NAN, 0.0), glyph(3.0, 1.0, f32::NAN)];
    assert_eq!(
        super::line_box::run_extent(&mixed),
        Some((5.0, 1.0, 1.0, 0.0, 0.0))
    );
}

#[test]
fn paint_line_boxes_emits_glyphs_decorations_and_vertical_transform() {
    let mut tree = FragmentTree::new();
    let first = ShapedGlyph {
        x_advance: 8.0,
        x_offset: 0.5,
        y_offset: -0.5,
        ..glyph(5, 0)
    };
    let second = ShapedGlyph {
        x_advance: 7.0,
        ..glyph(6, 1)
    };
    let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&[first, second], false);
    let vertical = ShapedGlyph {
        y_advance: 10.0,
        x_offset: -3.0,
        y_offset: 8.0,
        ..glyph(9, 0)
    };
    let (vertical_start, vertical_len) = tree.push_shaped_glyphs(&[vertical], true);
    let lines = [
        line(
            &mut tree,
            12.0,
            &[
                LineItem::InlineBoxDecoration {
                    node_id: Some(node(2)),
                    generated_by: None,
                    rect: rect(2.0, 3.0, 10.0, 4.0),
                    margin_offset_x: 1.5,
                    opacity: 0.5,
                    cut_start: false,
                    cut_end: false,
                    before: 0.0,
                    stand_in: true,
                },
                text_run(3, glyph_start, glyph_len, 2, false),
            ],
        ),
        LineBox {
            rect: rect(5.0, 0.0, 16.0, 60.0),
            ..line(
                &mut tree,
                12.0,
                &[text_run(1, vertical_start, vertical_len, 4, true)],
            )
        },
    ];
    let (start, len) = tree.push_lines(lines);
    let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
    let view = LayoutView::for_paint(&tree);
    let spec = TextDecorationSpec {
        flags: TextDecorationFlags::UNDERLINE | TextDecorationFlags::LINE_THROUGH,
        color: Rgba8::new(255, 0, 0, 255),
        thickness: 2.0,
    };
    let mut sink = RecordingSink::default();
    let mut glyph_scratch = Vec::new();
    paint_line_boxes(
        &mut sink,
        view,
        frag,
        PhysicalPoint { x: 100.0, y: 200.0 },
        Rgba8::new(10, 20, 30, 255),
        0.5,
        Some(spec),
        &mut glyph_scratch,
    );
    assert_eq!(
        sink.parts,
        [
            PaintPartKind::Text,
            PaintPartKind::TextDecoration,
            PaintPartKind::Text,
            PaintPartKind::TextDecoration
        ]
    );
    assert_eq!(sink.opacities, [0.25]);
    assert_rect_close(sink.fills[0].0, rect(104.0, 203.0, 10.0, 4.0));
    assert_eq!(sink.fills[0].1, spec.color);
    let (color, baseline_y, _, glyphs) = &sink.glyph_runs[0];
    assert_eq!(*color, Rgba8::new(10, 20, 30, 128));
    assert_close(*baseline_y, 212.0);
    assert_close(glyphs[0].x, 105.5);
    assert_close(glyphs[0].y, 211.5);
    assert_eq!((glyphs[0].source_start, glyphs[0].source_end), (0, 1));
    assert_close(glyphs[1].x, 113.0);
    assert_close(glyphs[1].y, 212.0);
    assert_eq!((glyphs[1].source_start, glyphs[1].source_end), (1, 2));
    assert_rect_close(sink.fills[1].0, rect(105.0, 213.6, 15.0, 2.0));
    assert_eq!(sink.fills[1].1, spec.color.with_opacity(0.5));
    assert_rect_close(sink.fills[2].0, rect(105.0, 207.2, 15.0, 2.0));
    assert_eq!(sink.transforms, [[0.0, 1.0, -1.0, 0.0, 109.0, 200.0]]);
    assert!(sink.glyph_runs[1].2);
    let glyph = &sink.glyph_runs[1].3[0];
    assert_close(glyph.x, -3.0);
    assert_close(glyph.y, 8.0);
    assert!(
        sink.events.iter().position(|e| *e == "fill").unwrap()
            < sink.events.iter().position(|e| *e == "glyph").unwrap()
    );
}

#[test]
fn form_controls_mark_parts_and_emit_expected_rects() {
    let accent = Rgba8::new(1, 2, 3, 255);
    let range_spec = FormControlPaintSpec::Range {
        fraction: 0.5,
        accent,
    };
    let range = paint_control(0, rect(0.0, 0.0, 100.0, 20.0), &range_spec);
    assert_eq!(range.parts, [PaintPartKind::FormControl]);
    assert_rect_close(range.fills[0].0, rect(0.0, 7.5, 100.0, 5.0));
    assert_rect_close(range.fills[1].0, rect(40.0, 0.0, 20.0, 20.0));
    assert_eq!(range.fills[1].1, accent);
    let check_spec = FormControlPaintSpec::Checkbox {
        checked: true,
        accent,
    };
    let checkbox = paint_control(1, rect(10.0, 10.0, 16.0, 16.0), &check_spec);
    assert_eq!(checkbox.parts, [PaintPartKind::Checkbox { checked: true }]);
    assert_rect_close(checkbox.fills[1].0, rect(14.0, 14.0, 8.0, 8.0));
    assert_eq!(checkbox.fills[1].1, accent);
    let unchecked = paint_control(
        3,
        rect(10.0, 10.0, 16.0, 16.0),
        &FormControlPaintSpec::Checkbox {
            checked: false,
            accent,
        },
    );
    assert_eq!(
        unchecked.parts,
        [PaintPartKind::Checkbox { checked: false }]
    );
    let radio = paint_control(
        4,
        rect(0.0, 0.0, 16.0, 16.0),
        &FormControlPaintSpec::Radio {
            checked: true,
            accent,
        },
    );
    assert_eq!(radio.parts, [PaintPartKind::Radio { checked: true }]);
    let text_color = Rgba8::new(9, 8, 7, 255);
    let select_spec = |draw_box| FormControlPaintSpec::Select {
        label: "Choice".to_owned(),
        text_color,
        font_size: 12.0,
        draw_box,
        appearance_none: false,
    };
    let select = paint_control(2, rect(0.0, 0.0, 120.0, 21.0), &select_spec(true));
    assert_eq!(select.parts, [PaintPartKind::FormControl]);
    assert_eq!(select.fills[0].0, rect(0.0, 0.0, 120.0, 21.0));
    assert_eq!(select.form_texts.len(), 1);
    assert_eq!(select.form_texts[0].1, "Choice");
    assert_rect_close(select.form_texts[0].0, rect(5.0, 3.06, 98.0, 12.0));
    assert_eq!(select.form_texts[0].2, text_color);
    let author_box = paint_control(2, rect(0.0, 0.0, 120.0, 21.0), &select_spec(false));
    assert!(!author_box.fills.iter().any(|(fill, _)| fill.width == 120.0));
    assert_eq!(author_box.form_texts.len(), 1);
}

fn styled_doc(html: &str, selector: &str) -> (Document, NodeId) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let node = doc.query_selector(doc.root(), selector).unwrap().unwrap();
    (doc, node)
}

#[test]
fn inline_decoration_with_doc_paints_nothing_without_background_or_border() {
    let (doc, span) = styled_doc(
        "<!doctype html><html><body><span id='s'>x</span></body></html>",
        "#s",
    );
    let mut tree = FragmentTree::new();
    let lines = [line(
        &mut tree,
        12.0,
        &[LineItem::InlineBoxDecoration {
            node_id: Some(span),
            generated_by: None,
            rect: rect(0.0, 0.0, 10.0, 10.0),
            margin_offset_x: 0.0,
            opacity: 1.0,
            cut_start: false,
            cut_end: false,
            before: 0.0,
            stand_in: true,
        }],
    )];
    let (start, len) = tree.push_lines(lines);
    let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
    let view = LayoutView::for_paint(&tree);
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: None,
        abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
        text_color: Rgba8::new(255, 0, 0, 255),
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 100.0, 100.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut sink = RecordingSink::default();
    paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut Vec::new());
    assert!(sink.fills.is_empty());
}

struct PseudoProvider(PseudoSource, BoxId);
impl crate::PaintResourceProvider for PseudoProvider {
    fn generating_pseudo(&self, box_id: BoxId) -> Option<PseudoSource> {
        (box_id == self.1).then_some(self.0)
    }
}

#[test]
fn generated_text_inherits_the_line_owners_glyph_style() {
    let (doc, heading) = styled_doc(
        "<!doctype html><h3 style='font-weight:700;font-style:italic;text-decoration:underline;\
             color:red;-webkit-text-fill-color:rgb(0,128,0)'>Title</h3>",
        "h3",
    );
    let mut run = text_run(0, 0, 1, 1, false);
    if let LineItem::TextRun { node_id, .. } = &mut run {
        *node_id = None;
    }
    let mut ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: Some(heading),
        abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 200.0, 200.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut cache = LineInlineCache::default();
    let style = super::stylo::resolve_text_run_style(&ctx, None, &run, &mut cache)
        .expect("visible generated text");
    assert_close(style.glyph_style.weight, 700.0);
    assert!(style.glyph_style.italic);
    ctx.fragment_hidden = true;
    assert!(super::stylo::resolve_text_run_style(&ctx, None, &run, &mut cache).is_none());
    ctx.fragment_hidden = false;
    let own_box = BoxId::from_index(0).expect("box id");
    let provider = PseudoProvider(
        PseudoSource {
            origin: heading,
            pseudo: PseudoElement::Marker,
            parent: None,
        },
        own_box,
    );
    ctx.provider = Some(&provider);
    ctx.frag_node = None;
    let mut last = None;
    let marker = super::stylo::generated_text_for(&ctx, Some(own_box), &run, &mut last);
    let mut cache = LineInlineCache::default();
    let style = super::stylo::resolve_text_run_style(&ctx, marker, &run, &mut cache)
        .expect("visible marker");
    assert_close(style.glyph_style.weight, 700.0);
    assert_eq!(style.color, Rgba8::new(0, 128, 0, 255));
    assert!(style.decorations.is_empty());
}

fn generated_style(
    css: &str,
    pseudo: PseudoElement,
    in_line_of_owner: bool,
) -> Option<super::text_run::ResolvedTextRunStyle> {
    let html = format!("<!doctype html><style>p{{color:blue;font-weight:400;text-decoration:underline}}{css}</style><p>x</p>");
    let (doc, owner) = styled_doc(&html, "p");
    let mut run = text_run(0, 0, 1, 1, false);
    let own_box = BoxId::from_index(u32::from(in_line_of_owner)).expect("box id");
    if let LineItem::TextRun {
        node_id,
        generated_by,
        ..
    } = &mut run
    {
        *node_id = None;
        *generated_by = Some(own_box);
    }
    let provider = PseudoProvider(
        PseudoSource {
            origin: owner,
            pseudo,
            parent: None,
        },
        own_box,
    );
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: in_line_of_owner.then_some(owner),
        abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 200.0, 200.0),
        provider: Some(&provider),
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut last = None;
    let line_box = BoxId::from_index(0).expect("box id");
    let generated = super::stylo::generated_text_for(&ctx, Some(line_box), &run, &mut last);
    let mut cache = LineInlineCache::default();
    super::stylo::resolve_text_run_style(&ctx, generated, &run, &mut cache)
}

#[test]
fn generated_text_paints_with_its_pseudo_elements_style() {
    let css = "p::before{content:'x';color:red;font:italic 700 16px serif;opacity:.5;\
            text-decoration:line-through;text-shadow:1px 2px 0 lime} p::after{content:'x';\
            -webkit-text-fill-color:lime}";
    let before = generated_style(css, PseudoElement::Before, true).expect("visible");
    assert_eq!(before.color, Rgba8::new(255, 0, 0, 255));
    assert_close(before.glyph_style.weight, 700.0);
    assert!(before.glyph_style.italic);
    assert_close(before.opacity, 0.5);
    let block = generated_style(css, PseudoElement::Before, false).expect("visible");
    assert_close(block.opacity, 1.0);
    assert_eq!(
        before.shadows.iter().map(|s| s.color).collect::<Vec<_>>(),
        [Rgba8::new(0, 255, 0, 255)]
    );
    let lines: Vec<_> = before
        .decorations
        .iter()
        .map(|run| (run.spec.flags, run.spec.color))
        .collect();
    assert_eq!(
        lines,
        [
            (
                TextDecorationFlags::LINE_THROUGH,
                Rgba8::new(255, 0, 0, 255)
            ),
            (TextDecorationFlags::UNDERLINE, Rgba8::new(0, 0, 255, 255)),
        ]
    );
    let after = generated_style(css, PseudoElement::After, true).expect("visible");
    assert_eq!(after.color, Rgba8::new(0, 255, 0, 255));
    assert_close(after.glyph_style.weight, 400.0);
    assert!(after.shadows.is_empty());
}

#[test]
fn generated_text_visibility_and_decoration_reach_follow_the_pseudo() {
    let hidden = "p{visibility:hidden} p::before{content:'x';visibility:visible}";
    assert!(generated_style(hidden, PseudoElement::Before, true).is_some());
    assert!(generated_style(
        "p::before{content:'x';visibility:hidden}",
        PseudoElement::Before,
        true
    )
    .is_none());
    let floated = "p::before{content:'x';float:left}";
    let style = generated_style(floated, PseudoElement::Before, false).expect("visible");
    assert!(
        style.decorations.is_empty(),
        "a float stops its element's underline"
    );
    let marker = "p{display:list-item} p::marker{color:lime}";
    let outside = generated_style(marker, PseudoElement::Marker, false).expect("visible");
    assert_eq!(outside.color, Rgba8::new(0, 255, 0, 255));
    assert!(outside.decorations.is_empty());
}

#[test]
fn nested_inline_chain_folds_once_for_a_paragraph_of_runs() {
    let mut html = String::from(
        "<!doctype html><html><head><style>#outer{color:rgb(1,2,3);opacity:.5;\
         text-decoration:underline}</style></head><body><div id='outer'><span id='inline'>",
    );
    for index in 0..50 {
        html.push_str(&format!("r{index}<i></i>"));
    }
    html.push_str("</span><span id='other'>x</span></div></body></html>");
    let (doc, inline) = styled_doc(&html, "#inline");
    let text_nodes: Vec<NodeId> = doc
        .children(inline)
        .into_iter()
        .filter(|&id| doc.element(id).is_none())
        .collect();
    assert_eq!(text_nodes.len(), 50);
    let other = doc.query_selector(doc.root(), "#other").unwrap().unwrap();
    let other_text = doc
        .children(other)
        .into_iter()
        .find(|&id| doc.element(id).is_none())
        .expect("other text node");
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: None,
        abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 200.0, 200.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut run = text_run(0, 0, 1, 1, false);
    if let LineItem::TextRun { node_id, .. } = &mut run {
        *node_id = Some(text_nodes[0]);
    }
    let mut single_cache = LineInlineCache::default();
    super::stylo::reset_fold_steps();
    let single = super::stylo::resolve_text_run_style(&ctx, None, &run, &mut single_cache)
        .expect("visible run");
    let single_steps = super::stylo::fold_steps();
    assert!(single_steps >= 3, "nested inline chain has ancestors");
    assert_eq!(single.color, Rgba8::new(1, 2, 3, 255));
    assert_close(single.opacity, 0.5);
    let mut cache = LineInlineCache::default();
    super::stylo::reset_fold_steps();
    for &text in &text_nodes {
        if let LineItem::TextRun { node_id, .. } = &mut run {
            *node_id = Some(text);
        }
        let style = super::stylo::resolve_text_run_style(&ctx, None, &run, &mut cache)
            .expect("visible run");
        assert_eq!(style.color, Rgba8::new(1, 2, 3, 255));
    }
    assert_eq!(
        super::stylo::fold_steps(),
        single_steps,
        "fifty runs share one folded ancestor chain"
    );
    if let LineItem::TextRun { node_id, .. } = &mut run {
        *node_id = Some(other_text);
    }
    super::stylo::resolve_text_run_style(&ctx, None, &run, &mut cache).expect("visible run");
    assert_eq!(
        super::stylo::fold_steps(),
        single_steps + 1,
        "a second inline folds its own step and reuses the shared ancestors"
    );
}

#[test]
fn text_shadow_paints_offset_glyph_run_before_main_run() {
    let (doc, div) = styled_doc(
            "<!doctype html><html><head><style>#t{color:rgb(0,0,0);text-shadow:2px 3px rgb(255,0,0)}</style></head><body><div id='t'>Hi</div></body></html>",
            "#t",
        );
    let mut tree = FragmentTree::new();
    let shaped = [ShapedGlyph {
        x_advance: 8.0,
        ..glyph(5, 0)
    }];
    let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
    let mut run = text_run(0, glyph_start, glyph_len, 1, false);
    if let LineItem::TextRun { node_id, .. } = &mut run {
        *node_id = Some(div);
    }
    let lines = [line(&mut tree, 12.0, &[run])];
    let (start, len) = tree.push_lines(lines);
    let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
    let view = LayoutView::for_paint(&tree);
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: Some(div),
        abs_origin: PhysicalPoint { x: 10.0, y: 20.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 200.0, 200.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut sink = RecordingSink::default();
    paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut Vec::new());
    assert_eq!(sink.glyph_runs.len(), 2);
    assert_eq!(sink.glyph_runs[0].0, Rgba8::new(255, 0, 0, 255));
    assert_close(sink.glyph_runs[0].1, 35.0);
    assert_close(sink.glyph_runs[0].3[0].x, 17.0);
    assert_eq!(sink.glyph_runs[1].0, Rgba8::BLACK);
    assert_eq!(sink.events, ["glyph", "part", "glyph", "end"]);
}

#[test]
fn text_decoration_propagates_through_in_flow_blocks_but_stops_at_boundaries() {
    let (doc, inner) = styled_doc(
            "<!doctype html><html><head><style>#outer{text-decoration:underline;color:rgb(0,0,0)}</style></head><body><div id='outer'><div id='inner'>Hello</div></div></body></html>",
            "#inner",
        );
    let mut tree = FragmentTree::new();
    let shaped = [ShapedGlyph {
        x_advance: 8.0,
        ..glyph(5, 0)
    }];
    let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
    let mut run = text_run(0, glyph_start, glyph_len, 1, false);
    if let LineItem::TextRun { node_id, .. } = &mut run {
        *node_id = Some(inner);
    }
    let lines = [line(&mut tree, 12.0, &[run])];
    let (start, len) = tree.push_lines(lines);
    let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
    let view = LayoutView::for_paint(&tree);
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: Some(inner),
        abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 200.0, 200.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut sink = RecordingSink::default();
    paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut Vec::new());
    assert!(sink.parts.contains(&PaintPartKind::TextDecoration));
    assert!(!sink.fills.is_empty());
    let (doc_boundary, abs_inner) = styled_doc(
            "<!doctype html><html><head><style>#outer{text-decoration:underline;color:rgb(0,0,0)}#inner{position:absolute}</style></head><body><div id='outer'><div id='inner'>Hello</div></div></body></html>",
            "#inner",
        );
    let mut tree = FragmentTree::new();
    let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
    let mut run = text_run(0, glyph_start, glyph_len, 1, false);
    if let LineItem::TextRun { node_id, .. } = &mut run {
        *node_id = Some(abs_inner);
    }
    let lines = [line(&mut tree, 12.0, &[run])];
    let (start, len) = tree.push_lines(lines);
    let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
    let view = LayoutView::for_paint(&tree);
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc_boundary),
        frag_node: Some(abs_inner),
        abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 200.0, 200.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut sink = RecordingSink::default();
    paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut Vec::new());
    assert!(sink.fills.is_empty());
    assert!(!sink.parts.contains(&PaintPartKind::TextDecoration));
}

#[test]
fn gradient_repeat_tiles_and_repeating_layers_keep_original_stops() {
    let border = rect(0.0, 0.0, 100.0, 100.0);
    let tile = rect(0.0, 0.0, 20.0, 20.0);
    let layer = BackgroundLayer::LinearGradient {
        rect: tile,
        angle_deg: 90.0,
        stops: vec![
            GradientStop {
                offset: 0.0,
                color: Rgba8::BLACK,
            },
            GradientStop {
                offset: 0.25,
                color: Rgba8::WHITE,
            },
        ],
        space: GradientSpace::Srgb,
        repeating: true,
        repeat: [true, true],
        clip: None,
    };
    let mut sink = RecordingSink::default();
    paint_backgrounds(
        &mut sink,
        Some(node(0)),
        border,
        [CornerRadius::ZERO; 4],
        border,
        &[layer],
    );
    assert_eq!(sink.gradients.len(), 25);
    assert!(sink
        .gradients
        .iter()
        .all(|(kind, r)| *kind == "linear-repeating"
            && (r.width - 20.0).abs() < 1e-3
            && (r.height - 20.0).abs() < 1e-3));
    let stops = &sink.gradient_stops[0];
    assert_eq!(stops.len(), 2);
    assert_close(stops[0].offset, 0.0);
    assert_close(stops[1].offset, 0.25);
    let no_repeat = BackgroundLayer::LinearGradient {
        rect: tile,
        angle_deg: 90.0,
        stops: Vec::new(),
        space: GradientSpace::Srgb,
        repeating: false,
        repeat: [false, false],
        clip: None,
    };
    let mut single = RecordingSink::default();
    paint_backgrounds(
        &mut single,
        Some(node(0)),
        border,
        [CornerRadius::ZERO; 4],
        border,
        &[no_repeat],
    );
    assert_eq!(single.gradients.len(), 1);
    assert_eq!(single.gradients[0].0, "linear");
}

#[test]
fn inline_decoration_fixed_background_sizes_against_viewport() {
    let (doc, span) = styled_doc(
            "<!doctype html><html><head><style>#s{background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255));background-attachment:fixed;background-repeat:no-repeat}</style></head><body><span id='s'>x</span></body></html>",
            "#s",
        );
    let mut tree = FragmentTree::new();
    let lines = [line(
        &mut tree,
        12.0,
        &[LineItem::InlineBoxDecoration {
            node_id: Some(span),
            generated_by: None,
            rect: rect(0.0, 0.0, 20.0, 20.0),
            margin_offset_x: 0.0,
            opacity: 1.0,
            cut_start: false,
            cut_end: false,
            before: 0.0,
            stand_in: true,
        }],
    )];
    let (start, len) = tree.push_lines(lines);
    let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
    let view = LayoutView::for_paint(&tree);
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: None,
        abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 100.0, 100.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut sink = RecordingSink::default();
    paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut Vec::new());
    let (_, gradient_rect) = sink
        .gradients
        .iter()
        .find(|(kind, _)| *kind == "linear")
        .expect("fixed gradient");
    assert_close(gradient_rect.width, 100.0);
    assert_close(gradient_rect.height, 100.0);
}

#[test]
fn ancestor_and_span_text_decorations_keep_distinct_colors() {
    let (doc, inner) = styled_doc(
            "<!doctype html><html><head><style>#outer{color:rgb(255,0,0);text-decoration:underline}#inner{color:rgb(0,0,255);text-decoration:overline;text-decoration-style:double}</style></head><body><div id='outer'><span id='inner'>Hi</span></div></body></html>",
            "#inner",
        );
    let mut tree = FragmentTree::new();
    let shaped = [ShapedGlyph {
        x_advance: 8.0,
        ..glyph(5, 0)
    }];
    let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
    let mut run = text_run(0, glyph_start, glyph_len, 1, false);
    if let LineItem::TextRun { node_id, .. } = &mut run {
        *node_id = Some(inner);
    }
    let lines = [line(&mut tree, 12.0, &[run])];
    let (start, len) = tree.push_lines(lines);
    let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
    let view = LayoutView::for_paint(&tree);
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: None,
        abs_origin: PhysicalPoint { x: 0.0, y: 0.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 200.0, 200.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut sink = RecordingSink::default();
    paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut Vec::new());
    let red = Rgba8::new(255, 0, 0, 255);
    let blue = Rgba8::new(0, 0, 255, 255);
    let red_fills: Vec<_> = sink
        .fills
        .iter()
        .filter(|(_, color)| *color == red)
        .collect();
    let blue_fills: Vec<_> = sink
        .fills
        .iter()
        .filter(|(_, color)| *color == blue)
        .collect();
    assert_eq!(red_fills.len(), 1, "one red underline");
    assert_eq!(
        blue_fills.len(),
        2,
        "double blue overline draws two strokes"
    );
    assert!(
        red_fills[0].0.y > blue_fills[0].0.y,
        "underline sits below overline"
    );
}

#[test]
fn text_shadow_paints_reverse_order_with_blur_layer() {
    let (doc, div) = styled_doc(
            "<!doctype html><html><head><style>#t{color:rgb(0,0,0);text-shadow:2px 0 2px rgb(255,0,0),4px 0 rgb(0,255,0)}</style></head><body><div id='t'>Hi</div></body></html>",
            "#t",
        );
    let mut tree = FragmentTree::new();
    let shaped = [ShapedGlyph {
        x_advance: 8.0,
        ..glyph(5, 0)
    }];
    let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
    let mut run = text_run(0, glyph_start, glyph_len, 1, false);
    if let LineItem::TextRun { node_id, .. } = &mut run {
        *node_id = Some(div);
    }
    let lines = [line(&mut tree, 12.0, &[run])];
    let (start, len) = tree.push_lines(lines);
    let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
    let view = LayoutView::for_paint(&tree);
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: Some(div),
        abs_origin: PhysicalPoint { x: 10.0, y: 20.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 200.0, 200.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: None,
    };
    let mut sink = RecordingSink::default();
    paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut Vec::new());
    assert_eq!(sink.glyph_runs.len(), 3);
    assert_eq!(
        sink.glyph_runs[0].0,
        Rgba8::new(0, 255, 0, 255),
        "last listed shadow paints first"
    );
    assert_eq!(
        sink.glyph_runs[1].0,
        Rgba8::new(255, 0, 0, 255),
        "first listed shadow paints last"
    );
    assert_eq!(sink.glyph_runs[2].0, Rgba8::BLACK);
    assert_eq!(sink.layer_filters, vec![vec![FilterOp::GaussianBlur(1.0)]]);
    assert_eq!(sink.layers, vec![(BlendModeKind::Normal, 1.0)]);
    assert_eq!(
        sink.events,
        [
            "glyph",
            "layer_filter",
            "layer",
            "glyph",
            "/layer",
            "part",
            "glyph",
            "end"
        ]
    );
}

#[test]
fn dom_text_selection_paints_highlight_rect_before_glyphs() {
    let (mut doc, p) = styled_doc(
        "<!doctype html><html><body><p id='p'>hello world</p></body></html>",
        "#p",
    );
    let text_node = doc.children(p).into_iter().next().expect("text node");
    assert!(doc.set_dom_selection(text_node, 2, text_node, 5));
    let mut tree = FragmentTree::new();
    let shaped = [
        ShapedGlyph {
            x_advance: 10.0,
            ..glyph(1, 0)
        },
        ShapedGlyph {
            x_advance: 10.0,
            ..glyph(2, 1)
        },
        ShapedGlyph {
            x_advance: 10.0,
            ..glyph(3, 2)
        },
        ShapedGlyph {
            x_advance: 10.0,
            ..glyph(4, 3)
        },
        ShapedGlyph {
            x_advance: 10.0,
            ..glyph(5, 4)
        },
        ShapedGlyph {
            x_advance: 10.0,
            ..glyph(6, 5)
        },
    ];
    let (glyph_start, glyph_len) = tree.push_shaped_glyphs(&shaped, false);
    let mut run = text_run(0, glyph_start, glyph_len, 11, false);
    if let LineItem::TextRun { node_id, .. } = &mut run {
        *node_id = Some(text_node);
    }
    let lines = [line(&mut tree, 16.0, &[run])];
    let (start, len) = tree.push_lines(lines);
    let frag = fragment(&mut tree, FragmentPayload::LineRange { start, len });
    let view = LayoutView::for_paint(&tree);
    let selection = SelectedTexts::of(&doc);
    let ctx = LinePaintContext {
        scrolled: PhysicalPoint::default(),
        doc: Some(&doc),
        frag_node: Some(p),
        abs_origin: PhysicalPoint { x: 10.0, y: 20.0 },
        text_color: Rgba8::BLACK,
        opacity: 1.0,
        decoration: None,
        viewport_clip: rect(0.0, 0.0, 200.0, 200.0),
        provider: None,
        fragment_hidden: false,
        inline_piece_totals: InlinePieceTotals::default(),
        selection: selection.as_ref(),
    };
    let mut sink = RecordingSink::default();
    paint_line_boxes_with_context(&mut sink, view, frag, &ctx, &mut Vec::new());
    let color = crate::selected_text::Highlight::DEFAULT.background;
    let highlight = sink
        .fills
        .iter()
        .find(|(_, c)| *c == color)
        .expect("highlight rect");
    assert_rect_close(highlight.0, rect(35.0, 20.0, 30.0, 16.0));
    assert!(
        sink.events.iter().position(|e| *e == "fill").unwrap()
            < sink.events.iter().position(|e| *e == "glyph").unwrap()
    );
}
