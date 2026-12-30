use super::{
    BlendModeKind, BoxShadowParams, CanvasResource, ClipShape, DisplayListBuilder, FilterOp,
    ImageResource, NullSink, PaintGlyphRun, PaintPartKind, PaintResourceProvider, PaintSink,
    ReplacedResource, Rgba8, SvgPaintCommand, SvgResource,
};
use kurbo::BezPath;
use std::collections::HashMap;
use wave_dom::element::{FormControlState, ReplacedData};
use wave_dom::{Document, NodeId};
use wave_layout::box_tree::{BoxTree, PseudoSource};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::{BoxId, LayoutEngine};
use wave_text::TextContext;

#[derive(Default)]
struct RecordingSink {
    events: Vec<String>,
    fills: Vec<(PhysicalRect, Rgba8)>,
    rounded_fills: Vec<(PhysicalRect, [f32; 4], Rgba8)>,
    paths: Vec<(BezPath, Rgba8)>,
    strokes: Vec<(BezPath, f32, Rgba8)>,
    gradients: Vec<(&'static str, PhysicalRect)>,
    shadows: Vec<BoxShadowParams>,
    glyph_colors: Vec<Rgba8>,
    parts: Vec<PaintPartKind>,
    layers: Vec<(BlendModeKind, f32)>,
    layer_filters: Vec<Vec<FilterOp>>,
    layer_clips: Vec<Option<ClipShape>>,
    backdrop_filters: Vec<Vec<FilterOp>>,
    clips: Vec<ClipShape>,
    transforms: Vec<[f64; 6]>,
    scroll: (f32, f32),
    images: Vec<(PhysicalRect, u64)>,
    hook_svg: Vec<(NodeId, PhysicalRect)>,
    hook_canvas: Vec<(NodeId, PhysicalRect)>,
    hook_iframe: Vec<(NodeId, PhysicalRect)>,
    hook_image: Vec<(NodeId, PhysicalRect, String)>,
    text_hints: Vec<String>,
    handle_svg: bool,
    handle_canvas: bool,
    handle_iframe: bool,
    handle_image: bool,
}

impl PaintSink for RecordingSink {
    fn push_transform(&mut self, matrix: [f64; 6]) {
        self.transforms.push(matrix);
        self.events.push("transform".into());
    }
    fn pop_transform(&mut self) {
        self.events.push("/transform".into());
    }
    fn push_clip(&mut self, clip: ClipShape) {
        self.clips.push(clip);
        self.events.push("clip".into());
    }
    fn pop_clip(&mut self) {
        self.events.push("/clip".into());
    }
    fn push_opacity(&mut self, alpha: f32) {
        self.layers.push((BlendModeKind::Normal, alpha));
        self.events.push(format!("opacity:{alpha}"));
    }
    fn pop_opacity(&mut self) {
        self.events.push("/opacity".into());
    }
    fn push_layer_filter(&mut self, filters: &[FilterOp]) {
        self.layer_filters.push(filters.to_vec());
        self.events.push("layer_filter".into());
    }
    fn push_layer(&mut self, blend: BlendModeKind, alpha: f32, clip: Option<ClipShape>) {
        self.layers.push((blend, alpha));
        self.layer_clips.push(clip);
        self.events.push(format!("layer:{alpha}"));
    }
    fn pop_layer(&mut self) {
        self.events.push("/layer".into());
    }
    fn push_backdrop_filter(&mut self, _clip: ClipShape, filters: &[FilterOp]) {
        self.backdrop_filters.push(filters.to_vec());
        self.events.push("backdrop".into());
    }
    fn pop_backdrop_filter(&mut self) {
        self.events.push("/backdrop".into());
    }
    fn set_viewport_scroll(&mut self, scroll_x: f32, scroll_y: f32) {
        self.scroll = (scroll_x, scroll_y);
    }
    fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8) {
        self.fills.push((rect, color));
        self.events.push(format!("fill:{:?}", color.0));
    }
    fn fill_rounded_rect(&mut self, rect: PhysicalRect, radii: [f32; 4], color: Rgba8) {
        self.rounded_fills.push((rect, radii, color));
        self.fills.push((rect, color));
        self.events.push(format!("rfill:{:?}", color.0));
    }
    fn stroke_rect(&mut self, _rect: PhysicalRect, width: f32, color: Rgba8) {
        self.events
            .push(format!("stroke_rect:{:?}:{width}", color.0));
    }
    fn fill_path(&mut self, path: &BezPath, color: Rgba8) {
        self.paths.push((path.clone(), color));
        self.events.push(format!("path:{:?}", color.0));
    }
    fn stroke_path(&mut self, path: &BezPath, width: f32, color: Rgba8) {
        self.strokes.push((path.clone(), width, color));
        self.events
            .push(format!("stroke_path:{:?}:{width}", color.0));
    }
    fn draw_box_shadow(&mut self, shadow: BoxShadowParams) {
        self.shadows.push(shadow);
        self.events.push("shadow".into());
    }
    fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) {
        self.glyph_colors.push(run.color);
        self.events.push(format!("glyph:{:?}", run.color.0));
    }
    fn draw_linear_gradient(
        &mut self,
        rect: PhysicalRect,
        _start: [f32; 2],
        _end: [f32; 2],
        _stops: &[super::GradientStop],
    ) {
        self.gradients.push(("linear", rect));
        self.events.push("linear_gradient".into());
    }
    fn draw_radial_gradient(
        &mut self,
        rect: PhysicalRect,
        _center: [f32; 2],
        _radii: [f32; 2],
        _stops: &[super::GradientStop],
    ) {
        self.gradients.push(("radial", rect));
        self.events.push("radial_gradient".into());
    }
    fn draw_conic_gradient(
        &mut self,
        rect: PhysicalRect,
        _center: [f32; 2],
        _angle_deg: f32,
        _stops: &[super::GradientStop],
    ) {
        self.gradients.push(("conic", rect));
        self.events.push("conic_gradient".into());
    }
    fn draw_image_ref(&mut self, rect: PhysicalRect, image_hash: u64) {
        self.images.push((rect, image_hash));
        self.events.push(format!("image:{image_hash}"));
    }
    fn draw_svg_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
        self.hook_svg.push((node, rect));
        self.handle_svg
    }
    fn draw_canvas_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
        self.hook_canvas.push((node, rect));
        self.handle_canvas
    }
    fn draw_iframe_node(&mut self, node: NodeId, rect: PhysicalRect) -> bool {
        self.hook_iframe.push((node, rect));
        self.handle_iframe
    }
    fn draw_image_node(&mut self, node: NodeId, rect: PhysicalRect, src: &str) -> bool {
        self.hook_image.push((node, rect, src.to_string()));
        self.handle_image
    }
    fn begin_text_run_hint(&mut self, text: &str) {
        self.text_hints.push(format!("begin:{text}"));
    }
    fn end_text_run_hint(&mut self) {
        self.text_hints.push("end".into());
    }
    fn begin_part(&mut self, _node: NodeId, part: PaintPartKind) {
        self.parts.push(part);
        self.events.push(format!("part_begin:{part:?}"));
    }
    fn end_part(&mut self) {
        self.events.push("part_end".into());
    }
}

fn layout_html(html: &str) -> (Document, LayoutEngine) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut layout = LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    (doc, layout)
}

fn paint_html(html: &str, viewport: PhysicalRect) -> RecordingSink {
    let (doc, layout) = layout_html(html);
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    builder.paint_document(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport,
        &mut sink,
    );
    sink
}

fn viewport() -> PhysicalRect {
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 200.0,
    }
}

fn index_of(sink: &RecordingSink, needle: &str) -> Option<usize> {
    sink.events.iter().position(|event| event.contains(needle))
}

fn scope_depths_at(sink: &RecordingSink, pos: usize) -> (usize, usize, usize) {
    let (mut clips, mut layers, mut transforms) = (0usize, 0usize, 0usize);
    for event in &sink.events[..pos] {
        match event.as_str() {
            "clip" => clips += 1,
            "/clip" => clips = clips.saturating_sub(1),
            "/layer" => layers = layers.saturating_sub(1),
            "/transform" => transforms = transforms.saturating_sub(1),
            other if other.starts_with("layer:") => layers += 1,
            "transform" => transforms += 1,
            _ => {}
        }
    }
    (clips, layers, transforms)
}

fn red() -> [u8; 4] {
    [255, 0, 0, 255]
}

fn green() -> [u8; 4] {
    [0, 255, 0, 255]
}

fn blue() -> [u8; 4] {
    [0, 0, 255, 255]
}

#[test]
fn null_sink_and_builder_accept_paint_calls() {
    let mut builder = DisplayListBuilder::new();
    let mut sink = NullSink::new();
    let rect = PhysicalRect {
        x: 1.0,
        y: 2.0,
        width: 30.0,
        height: 40.0,
    };
    let node = NodeId::from_index(0).expect("zero index fits in NodeId");
    sink.push_transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    sink.push_clip(ClipShape::Rect(rect));
    sink.push_opacity(0.5);
    sink.begin_part(node, PaintPartKind::Background);
    sink.fill_rect(rect, Rgba8::WHITE.with_opacity(0.5));
    sink.end_part();
    sink.pop_opacity();
    sink.pop_clip();
    sink.pop_transform();
    builder.release_scratch();
}

#[test]
fn pseudo_contexts_paint_children_over_own_background() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:absolute;background:rgb(255,0,0);width:40px;height:40px'>\
               <div style='background:rgb(0,0,255);width:10px;height:10px'></div>\
             </div>\
             <div style='float:left;background:rgb(0,255,0);width:30px;height:30px'>\
               <div style='background:rgb(255,255,0);width:5px;height:5px'></div>\
             </div></body></html>",
        viewport(),
    );
    let red_pos = sink
        .events
        .iter()
        .position(|e| e == "fill:[255, 0, 0, 255]")
        .expect("red");
    let blue_pos = sink
        .events
        .iter()
        .position(|e| e == "fill:[0, 0, 255, 255]")
        .expect("blue");
    let green_pos = sink
        .events
        .iter()
        .position(|e| e == "fill:[0, 255, 0, 255]")
        .expect("green");
    let yellow_pos = sink
        .events
        .iter()
        .position(|e| e == "fill:[255, 255, 0, 255]")
        .expect("yellow");
    assert!(
        red_pos < blue_pos,
        "positioned child must paint over parent background"
    );
    assert!(
        green_pos < yellow_pos,
        "float child must paint over float background"
    );
    assert!(green_pos < red_pos, "floats paint before positioned auto");
}

#[test]
fn block_background_precedes_later_sibling_and_text_paints_last() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='background:rgb(255,0,0);color:rgb(0,0,0)'>Hi</div>\
             <div style='background:rgb(0,255,0);width:10px;height:10px'></div>\
             </body></html>",
        viewport(),
    );
    let red_pos = index_of(&sink, "fill:[255, 0, 0, 255]").expect("first block bg");
    let green_pos = index_of(&sink, "fill:[0, 255, 0, 255]").expect("second block bg");
    let glyph_pos = index_of(&sink, "glyph:").expect("text glyph");
    assert!(red_pos < green_pos, "first block background is Step 4");
    assert!(
        green_pos < glyph_pos,
        "text paints in Step 7 above later sibling background"
    );
}

#[test]
fn visibility_hidden_skips_self_and_paints_visible_descendants() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='visibility:hidden;background:rgb(255,0,0)'>\
               <div style='visibility:visible;background:rgb(0,0,255);width:20px;height:20px'></div>\
               <span style='visibility:visible;color:rgb(0,128,0)'>shown</span>\
             </div></body></html>",
            viewport(),
        );
    assert!(index_of(&sink, "fill:[255, 0, 0, 255]").is_none());
    assert!(index_of(&sink, "fill:[0, 0, 255, 255]").is_some());
    assert!(index_of(&sink, "glyph:[0, 128, 0, 255]").is_some());
}

#[test]
fn group_opacity_pushes_one_layer_and_zero_suppresses_subtree() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='opacity:0.5;background:rgb(255,0,0);width:40px;height:40px'>\
               <div style='background:rgb(0,0,255);width:10px;height:10px'></div>\
             </div></body></html>",
        viewport(),
    );
    assert_eq!(sink.layers, vec![(BlendModeKind::Normal, 0.5)]);
    let layer_pos = index_of(&sink, "layer:0.5").expect("layer");
    let red_pos = index_of(&sink, "fill:[255, 0, 0, 255]").expect("parent fill");
    let blue_pos = index_of(&sink, "fill:[0, 0, 255, 255]").expect("child fill");
    let pop_pos = index_of(&sink, "/layer").expect("pop layer");
    assert!(layer_pos < red_pos && red_pos < blue_pos && blue_pos < pop_pos);
    let zero = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='opacity:0;background:rgb(255,0,0)'>text\
               <div style='background:rgb(0,0,255);width:10px;height:10px'></div>\
             </div></body></html>",
        viewport(),
    );
    assert!(zero.fills.iter().all(|(_, color)| *color == Rgba8::WHITE));
    assert!(zero.glyph_colors.is_empty());
}

#[test]
fn html_and_body_canvas_backgrounds_propagate() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:20px}</style></head>\
             <body style='background:rgb(0,0,255)'><html style='background:rgb(255,0,0)'>\
             </html></body></html>",
        viewport(),
    );
    let red_fills: Vec<_> = sink
        .fills
        .iter()
        .filter(|(_, color)| color.0 == red())
        .collect();
    assert_eq!(red_fills.len(), 1, "html background paints once on canvas");
    assert_eq!(red_fills[0].0, viewport());

    let body_sink = paint_html(
        "<!doctype html><html><head><style>body{margin:20px}</style></head>\
             <body style='background:rgb(0,0,255)'></body></html>",
        viewport(),
    );
    let blue_fills: Vec<_> = body_sink
        .fills
        .iter()
        .filter(|(_, color)| color.0 == blue())
        .collect();
    assert_eq!(
        blue_fills.len(),
        1,
        "body background propagates to canvas once"
    );
    assert_eq!(blue_fills[0].0, viewport());
}

#[test]
fn inline_span_uses_own_color_and_background() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='color:rgb(0,0,0)'><span style='color:rgb(255,0,0);background:rgb(255,255,0)'>Hello</span></div>\
             </body></html>",
            viewport(),
        );
    assert!(index_of(&sink, "fill:[255, 255, 0, 255]").is_some());
    assert!(index_of(&sink, "glyph:[255, 0, 0, 255]").is_some());
    assert!(index_of(&sink, "glyph:[0, 0, 0, 255]").is_none());
}

#[test]
fn rounded_background_border_and_overflow_clip() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:100px;height:50px;border-radius:10px;border:2px solid rgb(0,0,0);\
             background:rgb(255,0,0);overflow:hidden'>\
               <div style='width:200px;height:200px;background:rgb(0,0,255)'></div>\
             </div></body></html>",
        viewport(),
    );
    assert!(sink
        .rounded_fills
        .iter()
        .any(|(_, radii, color)| color.0 == red() && radii.iter().all(|&r| r > 0.0)));
    assert!(!sink.paths.is_empty(), "rounded border ring path");
    assert!(sink.clips.iter().any(|clip| matches!(
        clip,
        ClipShape::RoundedRect { radii, .. } if radii.iter().all(|&r| r > 0.0)
    )));
}

#[test]
fn gradients_shadows_outline_decoration_and_3d_borders() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:80px;height:40px;background:linear-gradient(to right, rgb(255,0,0), rgb(0,0,255));\
             box-shadow:2px 3px 4px rgb(0,0,0), inset 0 0 2px rgb(255,0,0);\
             outline:2px solid rgb(0,255,0);border:8px groove rgb(120,120,120);\
             text-decoration:underline;text-decoration-color:rgb(255,0,0);color:rgb(0,0,0)'>Hi</div>\
             <div style='width:40px;height:40px;background:radial-gradient(circle, rgb(255,0,0), rgb(0,0,255))'></div>\
             </body></html>",
            viewport(),
        );
    assert!(sink.gradients.iter().any(|(kind, _)| *kind == "linear"));
    assert!(sink.gradients.iter().any(|(kind, _)| *kind == "radial"));
    assert!(sink.shadows.iter().any(|s| !s.inset));
    assert!(sink.shadows.iter().any(|s| s.inset));
    assert!(sink.paths.iter().any(|(_, color)| color.0 == green()));
    assert!(sink
        .fills
        .iter()
        .any(|(_, color)| color.0 == red() && color.0[3] == 255));
    let border_colors: Vec<_> = sink
        .paths
        .iter()
        .filter(|(_, color)| {
            color.0[0] == color.0[1] && color.0[1] == color.0[2] && color.0[0] != 0
        })
        .map(|(_, color)| color.0)
        .collect();
    assert!(border_colors.len() >= 2);
}

#[test]
fn transform_filter_scroll_and_border_part() {
    let (doc, layout) = layout_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:20px;height:20px;transform:scale(2);transform-origin:50% 50%;\
             filter:blur(2px);border:1px solid rgb(0,0,0);background:rgb(255,0,0)'></div>\
             </body></html>",
    );
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    builder.paint_document(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
    );
    assert_eq!(sink.scroll, (0.0, 0.0));
    assert!(
        sink.transforms.iter().any(|m| {
            (m[0] - 2.0).abs() < 1e-5
                && (m[3] - 2.0).abs() < 1e-5
                && (m[4] + 11.0).abs() < 1e-3
                && (m[5] + 11.0).abs() < 1e-3
        }),
        "transforms: {:?}",
        sink.transforms
    );
    assert!(sink.layer_filters.iter().any(|filters| {
        matches!(filters.as_slice(), [FilterOp::GaussianBlur(v)] if (*v - 2.0).abs() < 1e-5)
    }));
    assert!(sink.parts.contains(&PaintPartKind::Border));
}

#[test]
fn a_styled_input_paints_its_computed_border_once() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head>\
             <body><input id='f'></body></html>",
    );
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut layout = LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    builder.paint_document(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
    );
    let borders = sink
        .parts
        .iter()
        .filter(|part| matches!(part, PaintPartKind::Border))
        .count();
    assert_eq!(borders, 1);
}

struct TestProvider {
    resources: HashMap<NodeId, ReplacedResource>,
}

impl PaintResourceProvider for TestProvider {
    fn replaced(&self, node: NodeId) -> Option<ReplacedResource> {
        self.resources.get(&node).cloned()
    }
}

#[test]
fn replaced_elements_use_resource_provider_and_form_controls() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <img id='pic' src='a.png' width='40' height='20'>\
             <canvas id='cv' width='30' height='30'></canvas>\
             <svg id='svg' width='20' height='20'></svg>\
             <input id='cb' type='checkbox' checked style='width:16px;height:16px'>\
             </body></html>",
    );
    let pic = doc.query_selector(doc.root(), "#pic").unwrap().unwrap();
    let cv = doc.query_selector(doc.root(), "#cv").unwrap().unwrap();
    let svg = doc.query_selector(doc.root(), "#svg").unwrap().unwrap();
    let cb = doc.query_selector(doc.root(), "#cb").unwrap().unwrap();
    doc.element_mut(cb).unwrap().ensure_rare().replaced = Some(Box::new(
        ReplacedData::FormControl(FormControlState::Checkbox {
            checked: true,
            indeterminate: false,
        }),
    ));
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut layout = LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    let mut resources = HashMap::new();
    resources.insert(
        pic,
        ReplacedResource::Image(ImageResource {
            image_hash: 111,
            natural_width: 40.0,
            natural_height: 20.0,
            object_fit: None,
        }),
    );
    resources.insert(
        cv,
        ReplacedResource::Canvas(CanvasResource { image_hash: 222 }),
    );
    resources.insert(
        svg,
        ReplacedResource::Svg(SvgResource {
            commands: vec![SvgPaintCommand::FillPath {
                path: {
                    let mut p = BezPath::new();
                    p.move_to((0.0, 0.0));
                    p.line_to((10.0, 0.0));
                    p.line_to((10.0, 10.0));
                    p.close_path();
                    p
                },
                color: Rgba8::new(10, 20, 30, 255),
            }],
            natural_width: 20.0,
            natural_height: 20.0,
        }),
    );
    let provider = TestProvider { resources };
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    builder.paint_document_with_resources(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
        Some(&provider),
    );
    assert!(sink.images.iter().any(|(_, hash)| *hash == 111));
    assert!(sink.images.iter().any(|(_, hash)| *hash == 222));
    assert!(sink.parts.contains(&PaintPartKind::Image));
    assert!(sink.parts.contains(&PaintPartKind::Canvas));
    assert!(sink.parts.contains(&PaintPartKind::Svg));
    assert!(sink
        .parts
        .contains(&PaintPartKind::Checkbox { checked: true }));
}

#[test]
fn replaced_images_svg_and_canvas_clip_to_elliptical_border_radius() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:0}
             .r{border-radius:10px / 5px;width:40px;height:20px}</style></head><body>
             <img id='pic' class='r' src='a.png'>
             <canvas id='cv' class='r' width='40' height='20'></canvas>
             <svg id='svg' class='r' width='40' height='20'></svg>
             </body></html>",
    );
    let pic = doc.query_selector(doc.root(), "#pic").unwrap().unwrap();
    let cv = doc.query_selector(doc.root(), "#cv").unwrap().unwrap();
    let svg = doc.query_selector(doc.root(), "#svg").unwrap().unwrap();
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut layout = LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    let mut resources = HashMap::new();
    resources.insert(
        pic,
        ReplacedResource::Image(ImageResource {
            image_hash: 111,
            natural_width: 40.0,
            natural_height: 20.0,
            object_fit: None,
        }),
    );
    resources.insert(
        cv,
        ReplacedResource::Canvas(CanvasResource { image_hash: 222 }),
    );
    resources.insert(
        svg,
        ReplacedResource::Svg(SvgResource {
            commands: Vec::new(),
            natural_width: 40.0,
            natural_height: 20.0,
        }),
    );
    let provider = TestProvider { resources };
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    builder.paint_document_with_resources(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
        Some(&provider),
    );
    let elliptical = sink
        .clips
        .iter()
        .filter(|clip| {
            matches!(clip, ClipShape::RoundedRectElliptical { radii, .. }
                    if (radii[0].rx - 10.0).abs() < 1e-3 && (radii[0].ry - 5.0).abs() < 1e-3)
        })
        .count();
    assert_eq!(
        elliptical, 3,
        "image, canvas and svg each get a rounded clip"
    );
}

#[test]
fn transformed_child_is_clipped_in_ancestor_space() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:50px;height:50px;overflow:hidden'>\
               <div style='width:20px;height:20px;transform:translateX(10px);background:rgb(255,0,0)'></div>\
             </div></body></html>",
            viewport(),
        );
    let clip_pos = index_of(&sink, "clip").expect("clip");
    let transform_pos = index_of(&sink, "transform").expect("transform");
    let pop_transform = index_of(&sink, "/transform").expect("pop transform");
    let pop_clip = index_of(&sink, "/clip").expect("pop clip");
    assert!(clip_pos < transform_pos);
    assert!(pop_transform < pop_clip);
}

#[test]
fn oof_child_inside_opacity_parent_stays_in_layer() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:relative;width:100px;height:100px'>\
               <div style='opacity:0.5;width:40px;height:40px'>\
                 <div style='position:absolute;left:10px;top:10px;width:20px;height:20px;background:rgb(255,0,0)'></div>\
               </div>\
             </div></body></html>",
            viewport(),
        );
    let layer = index_of(&sink, "layer:0.5").expect("opacity layer");
    let fill = index_of(&sink, "fill:[255, 0, 0, 255]").expect("red fill");
    let pop = index_of(&sink, "/layer").expect("pop layer");
    assert!(layer < fill && fill < pop);
}

#[test]
fn culled_opacity_parent_still_wraps_visible_child() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:0;height:0;opacity:0.5'>\
               <div style='width:20px;height:20px;background:rgb(255,0,0)'></div>\
             </div></body></html>",
        viewport(),
    );
    let layer = index_of(&sink, "layer:0.5").expect("opacity layer");
    let fill = index_of(&sink, "fill:[255, 0, 0, 255]").expect("red fill");
    let pop = index_of(&sink, "/layer").expect("pop layer");
    assert!(layer < fill && fill < pop);
}

#[test]
fn overflow_hidden_clips_own_text() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:40px;height:20px;overflow:hidden;white-space:nowrap;color:rgb(0,0,0)'>Long overflow text</div>\
             </body></html>",
            viewport(),
        );
    let clip = index_of(&sink, "clip").expect("own clip");
    let glyph = index_of(&sink, "glyph:").expect("glyph");
    let pop = index_of(&sink, "/clip").expect("pop clip");
    assert!(clip < glyph && glyph < pop);
}

#[test]
fn transformed_offscreen_element_is_painted() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:absolute;left:500px;top:10px;width:20px;height:20px;\
             transform:translateX(-500px);background:rgb(255,0,0)'></div>\
             </body></html>",
        viewport(),
    );
    assert!(index_of(&sink, "fill:[255, 0, 0, 255]").is_some());
}

#[test]
fn inset_box_shadow_uses_padding_box_and_radii() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='box-sizing:border-box;width:100px;height:60px;border:10px solid rgb(0,0,0);\
             padding:5px;border-radius:20px;box-shadow:inset 0 0 4px rgb(255,0,0)'></div>\
             </body></html>",
            viewport(),
        );
    let inset = sink
        .shadows
        .iter()
        .find(|shadow| shadow.inset)
        .expect("inset shadow");
    assert!((inset.rect.x - 10.0).abs() < 1e-3);
    assert!((inset.rect.y - 10.0).abs() < 1e-3);
    assert!((inset.rect.width - 80.0).abs() < 1e-3);
    assert!((inset.rect.height - 40.0).abs() < 1e-3);
    assert!(inset
        .radii
        .iter()
        .all(|radius| (*radius - 10.0).abs() < 1e-3));
}

#[test]
fn elliptical_overflow_clip_emits_elliptical_shape() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:60px;height:40px;border-radius:10px / 5px;overflow:hidden'>\
               <div style='width:20px;height:20px;background:rgb(255,0,0)'></div>\
             </div></body></html>",
        viewport(),
    );
    assert!(sink.clips.iter().any(|clip| matches!(
        clip,
        ClipShape::RoundedRectElliptical { radii, .. }
            if (radii[0].rx - 10.0).abs() < 1e-3 && (radii[0].ry - 5.0).abs() < 1e-3
    )));
}

#[test]
fn canvas_background_uses_root_rects_and_attachment_scroll() {
    let paint_with_scroll = |attachment: &str| -> PhysicalRect {
        let html = format!(
            "<!doctype html><html><head><style>\
                 body{{margin:0;padding:10px;width:80px;height:40px;\
                 background-image:linear-gradient(rgb(255,0,0), rgb(0,0,255));\
                 background-attachment:{attachment}}}\
                 </style></head><body></body></html>"
        );
        let (doc, mut layout) = layout_html(&html);
        let root = layout.fragments().root().expect("root");
        layout
            .scroll_mut()
            .set(root, PhysicalPoint { x: 0.0, y: 20.0 });
        let mut builder = DisplayListBuilder::new();
        let mut sink = RecordingSink::default();
        builder.paint_document(
            &doc,
            layout.fragments(),
            layout.scroll(),
            viewport(),
            &mut sink,
        );
        sink.gradients
            .iter()
            .find(|(kind, _)| *kind == "linear")
            .map(|(_, rect)| *rect)
            .expect("canvas gradient")
    };
    let scroll = paint_with_scroll("scroll");
    let fixed = paint_with_scroll("fixed");
    assert!((scroll.y - (fixed.y - 20.0)).abs() < 1e-3);
    assert!((scroll.x - fixed.x).abs() < 1e-3);
}

fn paint_scrolled(css: &str, content: &str) -> RecordingSink {
    let html = format!(
        "<!doctype html><style>body{{margin:0}}#s{{height:20px;overflow:auto;\
             font:10px/20px serif;{css}}}span{{background:rgb(255,0,0)}}</style>\
             <div id=s>{content}</div>"
    );
    let (doc, mut layout) = layout_html(&html);
    let node = doc
        .query_selector(doc.root(), "#s")
        .expect("selector")
        .expect("node");
    let piece = layout.fragments().fragments_for_node(node)[0];
    layout
        .scroll_mut()
        .set(piece, PhysicalPoint { x: 0.0, y: 20.0 });
    let mut sink = RecordingSink::default();
    DisplayListBuilder::new().paint_document(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
    );
    sink
}

#[test]
fn text_directly_in_a_scroller_scrolls_with_it() {
    let highest_fill = |content: &str| {
        let sink = paint_scrolled("", content);
        let red = Rgba8([255, 0, 0, 255]);
        let fill = sink.fills.iter().find(|(_, color)| *color == red);
        fill.expect("the span's background").0.y
    };
    let direct = highest_fill("A<br><span>B</span><br>C");
    assert_eq!(direct, highest_fill("<div>A<br><span>B</span><br>C</div>"));
    assert!((0.0..20.0).contains(&direct), "{direct}");
}

#[test]
fn a_background_clipped_to_text_stays_when_the_text_scrolls() {
    let css = "background:linear-gradient(red,blue);background-clip:text;color:transparent";
    let sink = paint_scrolled(css, "A<br>B<br>C");
    assert!(!sink.gradients.is_empty());
    for (_, rect) in &sink.gradients {
        assert!(rect.y.abs() < 1e-3, "{rect:?}");
        assert!((rect.height - 20.0).abs() < 1e-3, "{rect:?}");
    }
}

#[test]
fn canvas_position_box_follows_html_border_box() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:20px;height:40px;\
             background:rgb(255,0,0)}</style></head><body></body></html>",
    );
    doc.resolve_styles();
    let html = doc
        .query_selector(doc.root(), "html")
        .expect("html selector")
        .expect("html node");
    let viewport = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 800.0,
        height: 600.0,
    };
    let mut tree = wave_layout::fragment::FragmentTree::new();
    let root_box = wave_layout::BoxId::from_index(0).expect("root box id");
    let html_box = wave_layout::BoxId::from_index(1).expect("html box id");
    let root = tree.alloc_fragment(wave_layout::fragment::FragmentInit::new(
        root_box, None, viewport,
    ));
    let html_rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 800.0,
        height: 80.0,
    };
    let html_frag = tree.alloc_fragment(wave_layout::fragment::FragmentInit::new(
        html_box,
        Some(html),
        html_rect,
    ));
    tree.append_child(root, html_frag);
    tree.set_root(root);
    let view = wave_layout::view::LayoutView::for_paint(&tree);
    let position = crate::canvas::canvas_position_box(
        &doc,
        view,
        html,
        viewport,
        PhysicalPoint { x: 0.0, y: 0.0 },
    );
    assert_eq!(position.border_rect, html_rect);
}

#[test]
fn propagated_body_gradient_fills_viewport_without_body_clip() {
    let sink = paint_html(
        "<!doctype html><html><head><style>html{width:200px;height:200px}\
             body{margin:0;padding:20px;width:50px;height:40px;\
             background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255))}</style></head>\
             <body></body></html>",
        viewport(),
    );
    let (_, rect) = sink
        .gradients
        .iter()
        .find(|(kind, _)| *kind == "linear")
        .expect("propagated body gradient");
    assert!((rect.x - 0.0).abs() < 1e-3 && (rect.y - 0.0).abs() < 1e-3);
    assert!((rect.width - 200.0).abs() < 1e-3 && (rect.height - 200.0).abs() < 1e-3);
    assert!(
        sink.clips.is_empty(),
        "propagated body gradient must not be clipped: {:?}",
        sink.clips
    );
}

#[test]
fn empty_body_propagated_gradient_paints_nothing() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0;\
             background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255));\
             background-repeat:no-repeat}</style></head><body></body></html>",
        viewport(),
    );
    assert!(
        sink.gradients.is_empty(),
        "empty body propagated gradient must paint nothing: {:?}",
        sink.gradients
    );
}

#[test]
fn background_attachment_fixed_is_per_layer_on_element_and_canvas() {
    let element_sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:50px;height:50px;\
             background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255)),linear-gradient(rgb(0,255,0),rgb(255,255,0));\
             background-attachment:fixed,scroll;background-repeat:no-repeat'></div>\
             </body></html>",
            viewport(),
        );
    let rects: Vec<PhysicalRect> = element_sink
        .gradients
        .iter()
        .map(|(_, rect)| *rect)
        .collect();
    assert_eq!(rects.len(), 2, "two background layers: {rects:?}");
    assert!(
        rects
            .iter()
            .any(|r| (r.width - 200.0).abs() < 1e-3 && (r.height - 200.0).abs() < 1e-3),
        "fixed layer sizes to viewport: {rects:?}"
    );
    assert!(
        rects
            .iter()
            .any(|r| (r.width - 50.0).abs() < 1e-3 && (r.height - 50.0).abs() < 1e-3),
        "scroll layer sizes to element: {rects:?}"
    );

    let html = "<!doctype html><html><head><style>html{width:200px;height:200px}\
            body{margin:0;padding:10px;width:80px;height:40px;\
            background-image:linear-gradient(rgb(255,0,0),rgb(0,0,255)),linear-gradient(rgb(0,255,0),rgb(255,255,0));\
            background-attachment:fixed,scroll;background-repeat:no-repeat}</style></head>\
            <body></body></html>";
    let (doc, mut layout) = layout_html(html);
    let root = layout.fragments().root().expect("root");
    layout
        .scroll_mut()
        .set(root, PhysicalPoint { x: 0.0, y: 20.0 });
    let mut builder = DisplayListBuilder::new();
    let mut canvas_sink = RecordingSink::default();
    builder.paint_document(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut canvas_sink,
    );
    let canvas_rects: Vec<PhysicalRect> = canvas_sink
        .gradients
        .iter()
        .filter(|(kind, _)| *kind == "linear")
        .map(|(_, rect)| *rect)
        .collect();
    assert_eq!(canvas_rects.len(), 2, "two canvas layers: {canvas_rects:?}");
    assert!(
        canvas_rects
            .iter()
            .any(|r| (r.y - 0.0).abs() < 1e-3 && (r.width - 200.0).abs() < 1e-3),
        "fixed canvas layer does not scroll: {canvas_rects:?}"
    );
    assert!(
        canvas_rects
            .iter()
            .any(|r| (r.y + 20.0).abs() < 1e-3 && (r.width - 200.0).abs() < 1e-3),
        "scroll canvas layer scrolls: {canvas_rects:?}"
    );
}

#[test]
fn inline_span_opacity_wraps_inline_block_and_abspos_descendants() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:relative;width:100px;height:100px'>\
               <span style='opacity:0.5'>\
                 <span style='display:inline-block;width:20px;height:20px;background:rgb(255,0,0)'></span>\
                 <div style='position:absolute;left:0;top:20px;width:10px;height:10px;background:rgb(0,0,255)'></div>\
               </span>\
             </div></body></html>",
            viewport(),
        );
    for (name, needle) in [
        ("inline-block", "fill:[255, 0, 0, 255]"),
        ("abspos", "fill:[0, 0, 255, 255]"),
    ] {
        let pos = index_of(&sink, needle).unwrap_or_else(|| panic!("{name} fill"));
        let opened = sink.events[..pos].iter().any(|event| event == "layer:0.5");
        let closed = sink.events[pos..].iter().any(|event| event == "/layer");
        assert!(opened, "{name} must sit inside span opacity layer");
        assert!(closed, "{name} must sit inside span opacity layer");
    }
}

#[test]
fn outline_paints_after_child_background() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:80px;height:80px;outline:10px solid rgb(0,255,0);outline-offset:-10px'>\
               <div style='width:40px;height:40px;background:rgb(255,0,0)'></div>\
             </div></body></html>",
            viewport(),
        );
    let child = index_of(&sink, "fill:[255, 0, 0, 255]").expect("child background");
    let outline = index_of(&sink, "path:[0, 255, 0, 255]").expect("green outline");
    assert!(child < outline, "outline must paint after child background");
    assert!(sink.parts.contains(&PaintPartKind::Outline));
}

#[test]
fn nested_inline_backgrounds_paint_outer_before_inner() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <span style='background:rgb(255,0,0)'><span style='background:rgb(0,0,255)'>X</span></span>\
             </body></html>",
            viewport(),
        );
    let red = index_of(&sink, "fill:[255, 0, 0, 255]").expect("outer red background");
    let blue = index_of(&sink, "fill:[0, 0, 255, 255]").expect("inner blue background");
    assert!(red < blue, "outer span background must paint before inner");
}

#[test]
fn outline_is_not_clipped_by_own_overflow() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:40px;height:20px;overflow:hidden;\
             outline:2px solid rgb(0,255,0)'></div>\
             </body></html>",
        viewport(),
    );
    let pos = index_of(&sink, "path:[0, 255, 0, 255]").expect("outline path");
    let (clips, _, _) = scope_depths_at(&sink, pos);
    assert_eq!(
        clips, 0,
        "outline must not be clipped by own overflow: {:?}",
        sink.events
    );
}

#[test]
fn outline_not_affected_by_sibling_opacity_or_child_transform() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:80px;height:40px;outline:4px solid rgb(0,255,0)'>\
               <div style='width:20px;height:20px;transform:translateX(10px);background:rgb(255,0,0)'></div>\
             </div>\
             <div style='opacity:0.5;width:10px;height:10px;background:rgb(0,0,255)'></div>\
             </body></html>",
            viewport(),
        );
    let pos = index_of(&sink, "path:[0, 255, 0, 255]").expect("outline path");
    let (_, layers, transforms) = scope_depths_at(&sink, pos);
    assert_eq!(
        (layers, transforms),
        (0, 0),
        "outline must not sit in sibling or child scope: {:?}",
        sink.events
    );
}

#[test]
fn filter_layer_clip_covers_overflowing_child() {
    for filter in ["blur(2px)", "grayscale(1)"] {
        let html = format!(
            "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>\
                 <div style='width:40px;height:20px;filter:{filter}'>\
                   <div style='width:120px;height:20px;background:rgb(255,0,0)'></div>\
                 </div></body></html>"
        );
        let sink = paint_html(&html, viewport());
        assert!(
            sink.layer_filters.iter().any(|filters| !filters.is_empty()),
            "filter {filter} must push a filter layer"
        );
        for clip in sink.layer_clips.iter().flatten() {
            if let ClipShape::Rect(rect) = clip {
                assert!(
                    rect.x + rect.width >= 120.0 - 1e-3,
                    "filter {filter} clip must cover overflowing child: {rect:?}"
                );
            }
        }
    }
}

#[test]
fn filter_layer_clip_does_not_clip_transformed_child() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:40px;height:20px;filter:grayscale(1)'>\
               <div style='width:120px;height:20px;background:rgb(255,0,0)'></div>\
               <div style='width:40px;height:20px;transform:translateX(200px);background:rgb(0,255,0)'></div>\
             </div></body></html>",
            viewport(),
        );
    assert!(
        sink.layer_filters.iter().any(|filters| !filters.is_empty()),
        "filtered container must push a filter layer"
    );
    let clips_transformed = sink.layer_clips.iter().flatten().any(|clip| match clip {
        ClipShape::Rect(rect) => rect.x > 200.0 + 1e-3 || rect.x + rect.width < 240.0 - 1e-3,
        _ => false,
    });
    assert!(
        !clips_transformed,
        "filter layer clip must not clip transformed child x=200..240: {:?}",
        sink.layer_clips
    );
    assert!(index_of(&sink, "fill:[0, 255, 0, 255]").is_some());
}

#[test]
fn inline_nested_filters_compose() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <span style='filter:blur(1px)'><span style='filter:blur(2px)'>hello</span></span>\
             </body></html>",
        viewport(),
    );
    let has_pair = sink.layer_filters.windows(2).any(|pair| {
        matches!(pair[0].as_slice(), [FilterOp::GaussianBlur(v)] if (*v - 1.0).abs() < 1e-5)
            && matches!(pair[1].as_slice(), [FilterOp::GaussianBlur(v)] if (*v - 2.0).abs() < 1e-5)
    });
    assert!(
        has_pair,
        "outer and inner inline filters must compose: {:?}",
        sink.layer_filters
    );
}

#[test]
fn root_backdrop_filter_is_ignored() {
    let sink = paint_html(
        "<!doctype html><html style='background:rgb(0,128,0);backdrop-filter:invert(1)'>\
             <body><div style='width:10px;height:10px;backdrop-filter:blur(2px)'></div>\
             </body></html>",
        viewport(),
    );
    assert_eq!(
        sink.backdrop_filters,
        vec![vec![FilterOp::GaussianBlur(2.0)]]
    );
}

#[test]
fn inline_reference_filter_blurs_like_blur_function() {
    let paint = |filter: &str| {
        let html = format!(
            "<!doctype html><html><body><span style=\"filter:{filter}\">hello</span>\
                 </body></html>"
        );
        paint_html(&html, viewport()).layer_filters
    };
    let svg = "url(&quot;data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg'>\
                   <filter id='b'><feGaussianBlur stdDeviation='4'/></filter></svg>#b&quot;)";
    let reference = paint(svg);
    assert!(!reference.is_empty());
    assert_eq!(reference, paint("blur(4px)"));
}

#[test]
fn inline_ancestor_opacity_applies_to_inner_span_background() {
    let sink = paint_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <span style='opacity:0.5'><span style='background:rgb(255,0,0)'>text</span></span>\
             </body></html>",
        viewport(),
    );
    let fill = index_of(&sink, "fill:[255, 0, 0, 255]").expect("inner span background");
    let mut opacities = Vec::new();
    for event in &sink.events[..fill] {
        if let Some(alpha) = event.strip_prefix("opacity:") {
            opacities.push(alpha.parse::<f32>().expect("opacity alpha"));
        } else if event == "/opacity" {
            opacities.pop();
        }
    }
    assert_eq!(
        opacities.last().copied(),
        Some(0.5),
        "inner background must inherit ancestor opacity: {:?}",
        sink.events
    );
    assert!(
        sink.glyph_colors.iter().any(|color| color.0[3] == 128),
        "text must not double-apply ancestor opacity: {:?}",
        sink.glyph_colors
    );
}

struct BoxTreeProvider<'a>(&'a BoxTree);
impl PaintResourceProvider for BoxTreeProvider<'_> {
    fn generating_pseudo(&self, box_id: BoxId) -> Option<PseudoSource> {
        self.0.generating_pseudo(box_id)
    }
    fn pseudo_box(&self, box_id: BoxId) -> Option<PseudoSource> {
        self.0.pseudo_box(box_id)
    }
}

#[test]
fn each_generated_run_takes_the_color_of_its_own_pseudo() {
    let (doc, layout) = layout_html(
        "<!doctype html><html><head><style>body{margin:0;color:#000}\
             b::before{content:'x';color:rgb(255,0,0)} b::after{content:'y';color:rgb(0,255,0)}\
             li::marker{color:rgb(0,0,255)} ul{list-style-position:inside}\
             i{display:contents} i::after{display:contents;content:'z';color:rgb(255,0,0)}\
             </style></head><body><p><b>-</b></p><ol><li>-</li></ol><ul><li>-</li></ul>\
             <p><i>-</i></p></body></html>",
    );
    let mut sink = RecordingSink::default();
    DisplayListBuilder::new().paint_document_with_resources(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
        Some(&BoxTreeProvider(layout.boxes())),
    );
    let colors = &sink.glyph_colors;
    let count = |color| colors.iter().filter(|c| c.0 == color).count();
    assert!(count(red()) >= 2, "::before, contents: {colors:?}");
    assert!(count(green()) >= 1, "::after: {colors:?}");
    assert!(count(blue()) >= 2, "both markers: {colors:?}");
    assert_eq!(count(Rgba8::BLACK.0), 4, "DOM text only: {colors:?}");
}

#[test]
fn generated_text_paints_with_the_inherited_text_fill() {
    let (doc, layout) = layout_html(
        "<!doctype html><html><head><style>body{margin:0}\
             :root{color:rgb(255,0,0);-webkit-text-fill-color:rgb(0,255,0)}\
             #gen::before{content:'x'} li span{visibility:hidden}</style></head><body>\
             <div id='gen'></div><ol><li id='item'><span>a</span></li></ol></body></html>",
    );
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    builder.paint_document_with_resources(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
        Some(&BoxTreeProvider(layout.boxes())),
    );
    assert!(
        sink.glyph_colors.len() >= 2,
        "::before and marker runs: {:?}",
        sink.glyph_colors
    );
    assert!(
        sink.glyph_colors.iter().all(|color| color.0 == green()),
        "node-less text must take the fill, not color or black: {:?}",
        sink.glyph_colors
    );
}

#[test]
fn inline_span_clip_path_clips_its_own_background_and_text() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}\n             #clip{clip-path:inset(0px);background:rgb(255,0,0);color:rgb(0,0,255)}\n             </style></head><body><div style='width:200px'>hello <span id='clip'>world</span></div></body></html>",
            viewport(),
        );
    let span_clip = sink.clips.iter().any(
        |clip| matches!(clip, ClipShape::Rect(rect) if rect.width > 0.0 && rect.width < 200.0),
    );
    assert!(
        span_clip,
        "span clip-path must clip to span bounds: {:?}",
        sink.clips
    );
    let fill = index_of(&sink, "fill:[255, 0, 0, 255]").expect("span background");
    let glyph = index_of(&sink, "glyph:[0, 0, 255, 255]").expect("span text");
    let (fill_clips, _, _) = scope_depths_at(&sink, fill);
    let (glyph_clips, _, _) = scope_depths_at(&sink, glyph);
    assert!(
        fill_clips > 0,
        "span background must be clipped: {:?}",
        sink.events
    );
    assert!(
        glyph_clips > 0,
        "span text must be clipped: {:?}",
        sink.events
    );
}

#[test]
fn evenodd_polygon_clip_reaches_the_sink_with_its_fill_rule() {
    let star = "50% 0, 100% 100%, 0 100%, 61% 35%, 39% 35%";
    let clip = |rule: &str| {
        paint_html(
            &format!("<p style='height:50px;clip-path:polygon({rule}{star})'></p>"),
            viewport(),
        )
    };
    assert!(clip("evenodd, ")
        .clips
        .iter()
        .any(|c| matches!(c, ClipShape::EvenOddPath(_))));
    assert!(clip("")
        .clips
        .iter()
        .any(|c| matches!(c, ClipShape::Path(_))));
}

#[test]
fn captioned_table_paints_grid_rect_below_caption() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}\n             table{border-collapse:separate;border-spacing:0;width:100px;\n             background:rgb(255,0,0);border:2px solid rgb(0,0,0);\n             outline:2px solid rgb(0,255,0)}\n             caption{height:20px}td{height:30px}</style></head><body>\n             <table><caption>cap</caption><tr><td>cell</td></tr></table>\n             </body></html>",
            viewport(),
        );
    let (rect, _) = sink
        .fills
        .iter()
        .find(|(_, color)| color.0 == red())
        .expect("table background");
    assert!(
        rect.y >= 17.0,
        "table background must start at the grid box below the caption: {rect:?}"
    );
    assert!(
        rect.height < 50.0,
        "table background must exclude the caption height: {rect:?}"
    );
    let black_fills: Vec<_> = sink
        .fills
        .iter()
        .filter(|(_, color)| color.0 == [0, 0, 0, 255])
        .collect();
    assert!(!black_fills.is_empty(), "table border fills");
    assert!(
        black_fills.iter().all(|(rect, _)| rect.y >= 17.0),
        "table border must start at the grid box below the caption: {black_fills:?}"
    );
    let outline = sink
        .paths
        .iter()
        .find(|(_, color)| color.0 == green())
        .map(|(path, _)| kurbo::Shape::bounding_box(path))
        .expect("table outline");
    assert!(
        outline.y0 <= 0.0,
        "table outline must start at the wrapper top including captions: {outline:?}"
    );
}

#[test]
fn inset_box_shadow_carries_elliptical_padding_radii() {
    let sink = paint_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='box-sizing:border-box;width:100px;height:60px;border:10px solid rgb(0,0,0);\
             border-radius:30px / 20px;box-shadow:inset 0 0 4px rgb(255,0,0)'></div>\
             </body></html>",
            viewport(),
        );
    let inset = sink
        .shadows
        .iter()
        .find(|shadow| shadow.inset)
        .expect("inset shadow");
    let xy = inset.radii_xy.expect("elliptical radii pairs");
    assert!(
        (xy[0] - 20.0).abs() < 1e-3 && (xy[1] - 10.0).abs() < 1e-3,
        "padding radii_xy: {xy:?}"
    );
    assert!((xy[2] - 20.0).abs() < 1e-3 && (xy[3] - 10.0).abs() < 1e-3);
}

#[test]
fn default_replaced_hooks_and_text_hints_are_noop() {
    let node = NodeId::from_index(1).expect("node id");
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 10.0,
        height: 10.0,
    };
    let mut null = NullSink::new();
    assert!(!null.draw_svg_node(node, rect));
    assert!(!null.draw_canvas_node(node, rect));
    assert!(!null.draw_iframe_node(node, rect));
    assert!(!null.draw_image_node(node, rect, "a.png"));
    null.begin_text_run_hint("hi");
    null.end_text_run_hint();

    let mut sink = RecordingSink::default();
    sink.begin_text_run_hint("hello");
    sink.end_text_run_hint();
    assert_eq!(sink.text_hints.len(), 2);
    assert_eq!(sink.text_hints[0], "begin:hello");
    assert_eq!(sink.text_hints[1], "end");
}

#[test]
fn replaced_hooks_run_ahead_of_provider_and_fallback_painting() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:0}iframe{border:0}</style></head><body>\
             <img id='pic' src='a.png' width='40' height='20'>\
             <canvas id='cv' width='30' height='30'></canvas>\
             <svg id='svg' width='20' height='20'></svg>\
             <iframe id='fr' width='40' height='20'></iframe>\
             </body></html>",
    );
    let pic = doc.query_selector(doc.root(), "#pic").unwrap().unwrap();
    let cv = doc.query_selector(doc.root(), "#cv").unwrap().unwrap();
    let svg = doc.query_selector(doc.root(), "#svg").unwrap().unwrap();
    let fr = doc.query_selector(doc.root(), "#fr").unwrap().unwrap();
    doc.element_mut(pic).unwrap().ensure_rare().replaced = Some(Box::new(ReplacedData::Image(
        wave_dom::element::ImageResourceState {
            src: "a.png".into(),
            natural_width: 40.0,
            natural_height: 20.0,
            loaded: true,
            dims_only: false,
            request_id: 0,
            failed: false,
        },
    )));
    doc.element_mut(fr).unwrap().ensure_rare().replaced = Some(Box::new(ReplacedData::Iframe {
        width: 40,
        height: 20,
    }));
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut layout = LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    let mut resources = HashMap::new();
    resources.insert(
        pic,
        ReplacedResource::Image(ImageResource {
            image_hash: 111,
            natural_width: 40.0,
            natural_height: 20.0,
            object_fit: None,
        }),
    );
    resources.insert(
        cv,
        ReplacedResource::Canvas(CanvasResource { image_hash: 222 }),
    );
    resources.insert(
        svg,
        ReplacedResource::Svg(SvgResource {
            commands: Vec::new(),
            natural_width: 20.0,
            natural_height: 20.0,
        }),
    );
    resources.insert(fr, ReplacedResource::Iframe { image_hash: 333 });
    let provider = TestProvider { resources };
    let mut sink = RecordingSink {
        handle_svg: true,
        handle_canvas: true,
        handle_iframe: true,
        handle_image: true,
        ..RecordingSink::default()
    };
    let mut builder = DisplayListBuilder::new();
    builder.paint_document_with_resources(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
        Some(&provider),
    );
    assert_eq!(sink.hook_svg.len(), 1);
    assert_eq!(sink.hook_svg[0].0, svg);
    assert_eq!(sink.hook_canvas.len(), 1);
    assert_eq!(sink.hook_canvas[0].0, cv);
    assert_eq!(sink.hook_iframe.len(), 1);
    assert_eq!(sink.hook_iframe[0].0, fr);
    assert_eq!(sink.hook_image.len(), 1);
    assert_eq!(sink.hook_image[0].0, pic);
    assert_eq!(sink.hook_image[0].2, "a.png");
    assert!(sink.images.is_empty(), "provider fallback must be skipped");
    assert!(sink.paths.is_empty(), "svg fallback must be skipped");
    assert!(!sink.parts.contains(&PaintPartKind::Image));
    assert!(!sink.parts.contains(&PaintPartKind::Svg));
    assert!(!sink.parts.contains(&PaintPartKind::Canvas));
    assert!(sink.parts.contains(&PaintPartKind::Iframe));
}

#[test]
fn replaced_image_hook_declines_to_hash_str_fallback() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <img id='pic' src='a.png' width='40' height='20'>\
             </body></html>",
    );
    let pic = doc.query_selector(doc.root(), "#pic").unwrap().unwrap();
    doc.element_mut(pic).unwrap().ensure_rare().replaced = Some(Box::new(ReplacedData::Image(
        wave_dom::element::ImageResourceState {
            src: "a.png".into(),
            natural_width: 40.0,
            natural_height: 20.0,
            loaded: true,
            dims_only: false,
            request_id: 0,
            failed: false,
        },
    )));
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut layout = LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    builder.paint_document(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
    );
    assert_eq!(sink.hook_image.len(), 1);
    assert_eq!(sink.hook_image[0].2, "a.png");
    assert!(sink
        .images
        .iter()
        .any(|(_, hash)| *hash == super::hash_str("a.png")));
    assert!(sink.parts.contains(&PaintPartKind::Image));
}

#[test]
fn replaced_iframe_paints_under_iframe_part() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <iframe id='fr' width='40' height='20'></iframe>\
             </body></html>",
    );
    let fr = doc.query_selector(doc.root(), "#fr").unwrap().unwrap();
    doc.element_mut(fr).unwrap().ensure_rare().replaced = Some(Box::new(ReplacedData::Iframe {
        width: 40,
        height: 20,
    }));
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut layout = LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    let mut resources = HashMap::new();
    resources.insert(fr, ReplacedResource::Iframe { image_hash: 333 });
    let provider = TestProvider { resources };
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    builder.paint_document_with_resources(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
        Some(&provider),
    );
    let part_pos = index_of(&sink, "part_begin:Iframe").expect("iframe part");
    let image_pos = index_of(&sink, "image:333").expect("iframe image");
    let end_pos = sink.events[image_pos..]
        .iter()
        .position(|event| event == "part_end")
        .map(|offset| image_pos + offset)
        .expect("iframe part end");
    assert!(part_pos < image_pos && image_pos < end_pos);

    let mut fallback = RecordingSink::default();
    builder.paint_document(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut fallback,
    );
    assert!(fallback.parts.contains(&PaintPartKind::Iframe));
    assert!(fallback.images.is_empty());
}

#[test]
fn omit_background_controls_fallback_white_viewport_fill() {
    let (doc, layout) = layout_html(
        "<!doctype html><html><head><style>html{background:rgb(255,0,0)}</style></head>\
             <body></body></html>",
    );
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    builder.paint_document(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
    );
    let white_pos = sink
        .fills
        .iter()
        .position(|(_, color)| *color == Rgba8::WHITE)
        .expect("white fallback fill");
    let red_pos = sink
        .fills
        .iter()
        .position(|(_, color)| *color == Rgba8::new(255, 0, 0, 255))
        .expect("red canvas background");
    assert_eq!(sink.fills[white_pos].0, viewport());
    assert!(
        white_pos < red_pos,
        "white fallback paints before canvas bg"
    );

    let mut builder = DisplayListBuilder::new();
    builder.set_omit_background(true);
    let mut omitted = RecordingSink::default();
    builder.paint_document(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut omitted,
    );
    assert!(!omitted
        .fills
        .iter()
        .any(|(_, color)| *color == Rgba8::WHITE));
    assert!(omitted
        .fills
        .iter()
        .any(|(_, color)| *color == Rgba8::new(255, 0, 0, 255)));
}

#[test]
fn empty_cells_hide_suppresses_empty_cell_and_preserves_visible_content() {
    let red = Rgba8::new(255, 0, 0, 255);
    let green = Rgba8::new(0, 128, 0, 255);
    let sink = paint_html(
        "<!doctype html><html><head><style>\
             table{border-collapse:separate;empty-cells:hide}\
             td{width:20px;height:20px}\
             .e{background:rgb(255,0,0);border:2px solid rgb(255,0,0)}\
             .v{background:rgb(0,128,0);border:2px solid rgb(0,128,0)}\
             </style></head><body><table><tr>\
             <td class='e'> </td>\
             <td class='e'><span style='visibility:hidden'>x</span></td>\
             <td class='v'>&nbsp;</td>\
             </tr></table></body></html>",
        viewport(),
    );
    let indented = paint_html(
        "<!doctype html><style>table{border-collapse:separate;empty-cells:hide}\
             td{background:rgb(0,128,0)}</style><table><tr><td>\n        x</td></tr></table>",
        viewport(),
    );
    assert!(
        indented.fills.iter().any(|(_, c)| *c == green),
        "a cell with indented text is not empty"
    );
    assert!(
        !sink.fills.iter().any(|(_, c)| *c == red),
        "empty cells must suppress background and border: {:?}",
        sink.fills
    );
    assert!(
        sink.fills.iter().any(|(_, c)| *c == green),
        "cell with &nbsp; must still paint background"
    );
}

#[test]
fn range_input_uses_accent_color_without_explicit_form_state() {
    let pink = Rgba8::new(255, 0, 128, 255);
    let sink = paint_html(
            "<!doctype html><html><body style='margin:0'>\
             <input type='range' value='50' style='accent-color:rgb(255,0,128);width:200px;height:24px'>\
             </body></html>",
            viewport(),
        );
    assert!(
        sink.fills.iter().any(|(_, c)| *c == pink),
        "range input must paint track/thumb with accent-color: {:?}",
        sink.fills
    );
}

#[test]
fn svg_overflow_clips_hidden_and_img_but_not_visible_inline_svg() {
    struct SvgProvider([NodeId; 3]);
    impl PaintResourceProvider for SvgProvider {
        fn replaced(&self, node: NodeId) -> Option<ReplacedResource> {
            self.0.contains(&node).then(|| {
                ReplacedResource::Svg(SvgResource {
                    commands: Vec::new(),
                    natural_width: 40.0,
                    natural_height: 40.0,
                })
            })
        }
    }
    let (doc, layout) = layout_html(
        "<!doctype html><html><body style='margin:0'>\
             <img id='i' width='40' height='40' src='a.svg'>\
             <svg id='h' width='40' height='40' style='overflow:hidden'></svg>\
             <svg id='v' width='40' height='40' style='overflow:visible'></svg>\
             </body></html>",
    );
    let nodes = [
        doc.query_selector(doc.root(), "#i").unwrap().unwrap(),
        doc.query_selector(doc.root(), "#h").unwrap().unwrap(),
        doc.query_selector(doc.root(), "#v").unwrap().unwrap(),
    ];
    let mut builder = DisplayListBuilder::new();
    let mut sink = RecordingSink::default();
    let provider = SvgProvider(nodes);
    builder.paint_document_with_resources(
        &doc,
        layout.fragments(),
        layout.scroll(),
        viewport(),
        &mut sink,
        Some(&provider),
    );
    let rect_clips: Vec<PhysicalRect> = sink
        .clips
        .iter()
        .filter_map(|c| match c {
            ClipShape::Rect(r) if (r.width - 40.0).abs() < 0.5 && (r.height - 40.0).abs() < 0.5 => {
                Some(*r)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        rect_clips.len(),
        2,
        "img SVG and overflow:hidden SVG clip to 40x40; overflow:visible SVG does not: {:?}",
        sink.clips
    );
}

#[test]
fn column_rule_geometry() {
    let sink = paint_html(
        "<!doctype html><html><body style='margin:0'>\
             <div style='width:300px;height:50px;column-count:3;column-gap:10px;\
             column-rule:4px solid red'>\
             <div style='height:20px;break-inside:avoid'></div>\
             <div style='height:20px;break-inside:avoid'></div>\
             <div style='height:20px;break-inside:avoid'></div>\
             </div></body></html>",
        PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 200.0,
        },
    );
    let red = Rgba8::new(255, 0, 0, 255);
    let rules: Vec<PhysicalRect> = sink
        .fills
        .iter()
        .filter(|(_, color)| *color == red)
        .map(|(rect, _)| *rect)
        .collect();
    assert_eq!(
        rules.len(),
        2,
        "expected two column rules: {:?}",
        sink.fills
    );
    for (rule, expected_x) in rules.iter().zip([96.0_f32, 200.0_f32]) {
        assert!((rule.x - expected_x).abs() < 0.02, "rule x: {rule:?}");
        assert!((rule.width - 4.0).abs() < 0.01, "rule width: {rule:?}");
        assert!((rule.height - 50.0).abs() < 0.01, "rule height: {rule:?}");
        assert!(rule.y.abs() < 0.01, "rule y: {rule:?}");
    }
}
