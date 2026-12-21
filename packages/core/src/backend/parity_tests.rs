// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Differential parity, KSC0 v19 decoder round-trip, and head-to-head benchmarks
//! comparing the raw `wave-*` crates against the core `DomHandle` integration.

use std::time::Instant;

use super::WaveEngineState;
use crate::paint::scene_decode::{
    decode as decode_ksc0, DecodedBoxShadow, DecodedCap, DecodedFillRule, DecodedJoin,
    DecodedMaskMode, DecodedPaint, DecodedPathEl, DecodedTransform, ScenePart, SceneVisitor,
};
use crate::test_support::query_selector_id;
use crate::DomHandle;

#[derive(Default)]
struct DecodeCounters {
    fills: u32,
    strokes: u32,
    clips: u32,
    layers: u32,
    pops: u32,
    glyph_runs: u32,
    shadows: u32,
    parts_began: u32,
    parts_ended: u32,
}

impl SceneVisitor for DecodeCounters {
    fn on_push_layer(
        &mut self,
        _mix: u8,
        _compose: u8,
        _alpha: f32,
        _t: DecodedTransform,
        _clip: &[DecodedPathEl],
    ) {
        self.layers += 1;
    }

    fn on_push_clip_layer(&mut self, _t: DecodedTransform, _clip: &[DecodedPathEl]) {
        self.clips += 1;
    }

    fn on_pop_layer(&mut self) {
        self.pops += 1;
    }

    fn on_fill(
        &mut self,
        _rule: DecodedFillRule,
        _t: DecodedTransform,
        _bt: Option<DecodedTransform>,
        _paint: DecodedPaint,
        _path: &[DecodedPathEl],
    ) {
        self.fills += 1;
    }

    fn on_stroke(
        &mut self,
        _width: f32,
        _miter: f32,
        _cap: DecodedCap,
        _join: DecodedJoin,
        _dash_offset: f32,
        _dashes: &[f32],
        _t: DecodedTransform,
        _bt: Option<DecodedTransform>,
        _paint: DecodedPaint,
        _path: &[DecodedPathEl],
    ) {
        self.strokes += 1;
    }

    fn on_glyph_run(
        &mut self,
        _font_id: u32,
        _size: f32,
        _coords: &[i16],
        _t: DecodedTransform,
        _paint: DecodedPaint,
        _glyphs: &[(u32, f32, f32)],
    ) {
        self.glyph_runs += 1;
    }

    fn on_box_shadow(&mut self, _t: DecodedTransform, _shadow: &DecodedBoxShadow) {
        self.shadows += 1;
    }

    fn on_push_mask_layer(
        &mut self,
        _mode: DecodedMaskMode,
        _t: DecodedTransform,
        _path: &[DecodedPathEl],
    ) {
        self.layers += 1;
    }

    fn on_part_begin(&mut self, _node_id: u64, _part: ScenePart) {
        self.parts_began += 1;
    }

    fn on_part_end(&mut self) {
        self.parts_ended += 1;
    }
}

fn assert_rect_close(label: &str, ks: (f32, f32, f32, f32), blitz: (f32, f32, f32, f32), tol: f32) {
    assert!(
        (ks.0 - blitz.0).abs() <= tol
            && (ks.1 - blitz.1).abs() <= tol
            && (ks.2 - blitz.2).abs() <= tol
            && (ks.3 - blitz.3).abs() <= tol,
        "{label}: ks={ks:?} vs blitz={blitz:?} (tol={tol})"
    );
}

fn compare_selector_rect(html: &str, selector: &str, tol: f32) {
    let mut ks = WaveEngineState::from_html(html, "https://example.test/", 800.0, 600.0);
    ks.resolve_layout();
    let ks_id = ks
        .query_selector(selector)
        .expect("ks selector valid")
        .expect("ks element found");
    let ks_rect = ks.bounding_rect(ks_id).expect("ks rect exists");

    let blitz = DomHandle::new(html, "https://example.test/");
    blitz.resolve_layout();
    let blitz_id = query_selector_id(&blitz, selector);
    let blitz_rect = blitz.test_bounding_rect(blitz_id);

    assert_rect_close(selector, ks_rect, blitz_rect, tol);
}

#[test]
fn wave_paint_ksc0_v19_decodes_cleanly_in_core_scene_decoder() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; background: #ffffff; }
        .card { width: 240px; height: 90px; background: #1e90ff; border: 3px solid #112233;
                margin: 12px; padding: 8px; overflow: hidden; }
        .label { color: #111111; font-size: 16px; }
    </style></head><body>
        <div class="card"><span class="label">Hello KSC0 v19</span></div>
    </body></html>"#;
    let mut ks = WaveEngineState::from_html(html, "https://example.test/", 800.0, 600.0);
    ks.resolve_layout();
    let bytes = ks.render_ksc0_scene(true);

    let mut counters = DecodeCounters::default();
    let header = decode_ksc0(&bytes, &mut counters).expect("core scene_decode must accept ks KSC0");
    assert_eq!(header.version, 19);
    assert_eq!(header.viewport_w, 800);
    assert_eq!(header.viewport_h, 600);
    assert!(header.op_count >= 2, "op_count={}", header.op_count);
    assert!(counters.fills >= 2, "fills={}", counters.fills);
    assert_eq!(counters.parts_began, counters.parts_ended);
    assert_eq!(counters.clips + counters.layers, counters.pops);
}

#[test]
fn ks_sink_all_ops_decode_cleanly_in_core_scene_decoder() {
    use wave_dom::NodeId;
    use wave_layout::geometry::PhysicalRect;
    use wave_paint::ksc0_sink::Ksc0Sink;
    use wave_paint::{
        BlendModeKind, BoxShadowParams, ClipShape, FilterOp, GradientStop, PaintGlyph,
        PaintGlyphRun, PaintPartKind, PaintSink, Rgba8,
    };

    let mut sink = Ksc0Sink::new(800, 600, true);
    let r = PhysicalRect {
        x: 10.0,
        y: 20.0,
        width: 120.0,
        height: 60.0,
    };
    let node = NodeId::from_index(1).expect("node id");
    sink.begin_part(node, PaintPartKind::Background);
    sink.push_clip(ClipShape::Rect(r));
    sink.fill_rect(r, Rgba8::new(255, 0, 128, 255));
    sink.stroke_rect(r, 2.0, Rgba8::BLACK);
    sink.draw_linear_gradient(
        r,
        [10.0, 20.0],
        [130.0, 80.0],
        &[
            GradientStop {
                offset: 0.0,
                color: Rgba8::WHITE,
            },
            GradientStop {
                offset: 1.0,
                color: Rgba8::BLACK,
            },
        ],
    );
    sink.draw_box_shadow(BoxShadowParams {
        rect: r,
        radii: [4.0; 4],
        radii_xy: None,
        offset_x: 2.0,
        offset_y: 4.0,
        blur_radius: 6.0,
        spread_radius: 1.0,
        color: Rgba8::new(0, 0, 0, 128),
        inset: false,
    });
    let glyphs = [
        PaintGlyph {
            glyph_id: 36,
            x: 14.0,
            y: 42.0,
            source_start: 0,
            source_end: 1,
        },
        PaintGlyph {
            glyph_id: 72,
            x: 24.0,
            y: 42.0,
            source_start: 1,
            source_end: 2,
        },
    ];
    sink.draw_glyph_run(PaintGlyphRun {
        font_id: 1,
        font_size_px: 16.0,
        color: Rgba8::BLACK,
        baseline_y: 42.0,
        is_vertical: false,
        glyphs: &glyphs,
    });
    sink.push_layer(BlendModeKind::Multiply, 0.5, Some(ClipShape::Rect(r)));
    sink.push_backdrop_filter(ClipShape::Rect(r), &[FilterOp::GaussianBlur(3.0)]);
    sink.pop_backdrop_filter();
    sink.pop_layer();
    sink.pop_clip();
    sink.end_part();
    let bytes = sink.finish();

    let mut counters = DecodeCounters::default();
    let header = decode_ksc0(bytes, &mut counters).expect("all KSC0 ops must decode cleanly");
    assert_eq!(header.version, 19);
    assert_eq!(counters.fills, 2);
    assert_eq!(counters.strokes, 1);
    assert_eq!(counters.shadows, 1);
    assert_eq!(counters.glyph_runs, 1);
    assert_eq!(counters.parts_began, 1);
    assert_eq!(counters.parts_ended, 1);
    assert_eq!(counters.clips + counters.layers, counters.pops);
}

#[test]
fn parity_block_box_model_and_margin_collapse() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #a { width: 200px; height: 40px; margin-bottom: 20px; }
        #b { width: 150px; height: 50px; margin-top: 30px; padding: 10px;
             border: 5px solid black; box-sizing: border-box; }
    </style></head><body><div id="a"></div><div id="b"></div></body></html>"#;
    compare_selector_rect(html, "#a", 0.5);
    compare_selector_rect(html, "#b", 0.5);
}

#[test]
fn parity_flexbox_row_grow_and_gap() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #row { display: flex; width: 320px; height: 60px; gap: 20px; }
        #c1 { flex-grow: 1; height: 60px; }
        #c2 { flex-grow: 2; height: 60px; }
    </style></head><body><div id="row"><div id="c1"></div><div id="c2"></div></div></body></html>"#;
    compare_selector_rect(html, "#row", 0.5);
    compare_selector_rect(html, "#c1", 0.5);
    compare_selector_rect(html, "#c2", 0.5);
}

#[test]
fn parity_css_grid_tracks_and_gap() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #g { display: grid; width: 420px; grid-template-columns: 100px 1fr 2fr;
             grid-template-rows: 40px 60px; column-gap: 10px; row-gap: 10px; }
        #g1, #g2, #g3, #g4 { width: auto; height: auto; }
    </style></head><body><div id="g">
        <div id="g1"></div><div id="g2"></div><div id="g3"></div><div id="g4"></div>
    </div></body></html>"#;
    compare_selector_rect(html, "#g1", 0.5);
    compare_selector_rect(html, "#g2", 0.5);
    compare_selector_rect(html, "#g3", 0.5);
    compare_selector_rect(html, "#g4", 0.5);
}

#[test]
fn parity_absolute_positioning_insets_and_centering() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #cb { position: relative; width: 300px; height: 200px; }
        #abs { position: absolute; left: 20px; right: 30px; top: 15px; height: 50px; }
        #ctr { position: absolute; left: 0; right: 0; top: 80px; width: 100px;
               height: 40px; margin: 0 auto; }
    </style></head><body><div id="cb"><div id="abs"></div><div id="ctr"></div></div></body></html>"#;
    compare_selector_rect(html, "#abs", 0.5);
    compare_selector_rect(html, "#ctr", 0.5);
}

#[test]
fn parity_display_none_and_contents() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #gone { display: none; width: 99px; height: 99px; }
        #wrap { display: contents; }
        #inner { width: 180px; height: 45px; }
    </style></head><body><div id="gone"></div><div id="wrap"><div id="inner"></div></div></body></html>"#;
    compare_selector_rect(html, "#inner", 0.5);
    let mut ks = WaveEngineState::from_html(html, "https://example.test/", 800.0, 600.0);
    ks.resolve_layout();
    let gone = ks.query_selector("#gone").unwrap().unwrap();
    assert!(ks.bounding_rect(gone).is_none());
}

#[test]
fn parity_nested_flex_child_not_double_translated() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #row { display: flex; width: 400px; }
        #a { width: 50px; height: 40px; }
        #b { width: 50px; height: 40px; }
        #inner { width: 30px; height: 10px; }
    </style></head><body><div id="row"><div id="a"></div><div id="b"><div id="inner"></div></div></div></body></html>"#;
    compare_selector_rect(html, "#b", 0.5);
    compare_selector_rect(html, "#inner", 0.5);
}

#[test]
fn security_deep_dom_and_giant_grid_repeat_stay_bounded() {
    let deep = format!("{}{}", "<div>".repeat(1200), "</div>".repeat(1200));
    let mut ks = WaveEngineState::from_html(&deep, "https://sec.test/", 800.0, 600.0);
    ks.resolve_layout();

    let decl = "1px ".repeat(200);
    let grid = format!(
        "<style>.g{{display:grid;grid-template-columns:repeat(10000,{decl})}}</style><div class=g><div></div></div>"
    );
    let mut ks_grid = WaveEngineState::from_html(&grid, "https://sec.test/", 800.0, 600.0);
    ks_grid.resolve_layout();
}

#[test]
fn viewport_resize_recomputes_media_queries() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #m { width: 200px; height: 40px; }
        @media (max-width: 500px) { #m { width: 100px; } }
    </style></head><body><div id="m"></div></body></html>"#;
    let mut ks = WaveEngineState::from_html(html, "https://vp.test/", 800.0, 600.0);
    ks.resolve_layout();
    let m = ks.query_selector("#m").unwrap().unwrap();
    assert!((ks.bounding_rect(m).unwrap().2 - 200.0).abs() < 0.5);
    ks.dom.set_viewport(wave_dom::Viewport {
        width: 400.0,
        height: 600.0,
        hidpi_scale: 1.0,
    });
    ks.resolve_layout();
    assert!((ks.bounding_rect(m).unwrap().2 - 100.0).abs() < 0.5);
}

#[test]
fn security_tiny_crafted_woff1_rejected_before_alloc() {
    let mut woff = Vec::new();
    woff.extend_from_slice(b"wOFF");
    woff.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    woff.extend_from_slice(&65u32.to_be_bytes());
    woff.extend_from_slice(&1u16.to_be_bytes());
    woff.extend_from_slice(&0u16.to_be_bytes());
    woff.extend_from_slice(&100u32.to_be_bytes());
    woff.extend_from_slice(&1u16.to_be_bytes());
    woff.extend_from_slice(&0u16.to_be_bytes());
    woff.extend_from_slice(&[0u8; 20]);
    woff.extend_from_slice(b"glyf");
    woff.extend_from_slice(&64u32.to_be_bytes());
    woff.extend_from_slice(&1u32.to_be_bytes());
    woff.extend_from_slice(&0xFFFF_FFF0u32.to_be_bytes());
    woff.extend_from_slice(&0u32.to_be_bytes());
    woff.push(0);
    let mut reg = wave_text::fonts::FontRegistry::new();
    assert!(reg
        .register_font_bytes(woff, Some("x"), Vec::new())
        .is_err());
}

#[test]
fn parity_relative_positioning_and_floats() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #box { width: 300px; }
        #f1 { float: left; width: 80px; height: 40px; }
        #f2 { float: left; width: 90px; height: 40px; }
        #rel { clear: both; position: relative; left: 15px; top: 10px; width: 100px; height: 30px; }
    </style></head><body><div id="box"><div id="f1"></div><div id="f2"></div><div id="rel"></div></div></body></html>"#;
    compare_selector_rect(html, "#f1", 0.5);
    compare_selector_rect(html, "#f2", 0.5);
    compare_selector_rect(html, "#rel", 0.5);
}

fn median_us(iters: usize, mut f: impl FnMut()) -> f64 {
    for _ in 0..3 {
        f();
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        samples.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    samples[samples.len() / 2]
}

fn build_block_page(n: usize) -> String {
    let mut html = String::from(
        "<!doctype html><html><head><style>\
         body{margin:0;font-size:14px}\
         .card{width:320px;padding:8px;margin:4px 0;border:1px solid #ccc;background:#f8f9fa}\
         .title{color:#222;font-weight:bold}\
         </style></head><body>",
    );
    for i in 0..n {
        html.push_str(&format!(
            "<div class='card' id='c{i}' data-i='{i}'><span class='title'>Item {i}</span></div>"
        ));
    }
    html.push_str("</body></html>");
    html
}

fn build_flex_page(n: usize) -> String {
    let mut html = String::from(
        "<!doctype html><html><head><style>\
         body{margin:0}.wrap{display:flex;flex-wrap:wrap;gap:8px;width:800px}\
         .item{flex:1 1 90px;height:36px;background:#eef;border:1px solid #99c}\
         </style></head><body><div class='wrap'>",
    );
    for i in 0..n {
        html.push_str(&format!("<div class='item' id='f{i}'></div>"));
    }
    html.push_str("</div></body></html>");
    html
}

fn build_grid_page(n: usize) -> String {
    let mut html = String::from(
        "<!doctype html><html><head><style>\
         body{margin:0}.grid{display:grid;grid-template-columns:repeat(5,1fr);gap:6px;width:800px}\
         .cell{height:32px;background:#efe;border:1px solid #8c8}\
         </style></head><body><div class='grid'>",
    );
    for i in 0..n {
        html.push_str(&format!("<div class='cell' id='g{i}'></div>"));
    }
    html.push_str("</div></body></html>");
    html
}

fn build_text_page(paragraphs: usize) -> String {
    let mut html = String::from(
        "<!doctype html><html><head><style>\
         body{margin:16px;width:640px;font-size:15px;line-height:1.4;color:#111}\
         </style></head><body>",
    );
    for i in 0..paragraphs {
        html.push_str(&format!(
            "<p>Paragraph {i}: Kitesurf runs clean-room CSS layout and text shaping directly \
             inside Cloudflare Workers with bounded slab arenas and zero anyrender overhead.</p>"
        ));
    }
    html.push_str("</body></html>");
    html
}

#[test]
#[ignore = "head-to-head release benchmark: run with --release --features engine-wave -- --ignored --nocapture"]
fn ks_vs_blitz_bench() {
    let block_html = build_block_page(200);
    let flex_html = build_flex_page(100);
    let grid_html = build_grid_page(100);
    let text_html = build_text_page(40);

    let rows: Vec<(&str, f64, f64)> = vec![
        (
            "dom.parse (200 el)",
            median_us(25, || {
                let _ = WaveEngineState::from_html(&block_html, "https://b.test/", 800.0, 600.0);
            }),
            median_us(25, || {
                let _ = DomHandle::new(&block_html, "https://b.test/");
            }),
        ),
        (
            "parse+style+layout block (200 el)",
            median_us(20, || {
                let mut ks =
                    WaveEngineState::from_html(&block_html, "https://b.test/", 800.0, 600.0);
                ks.resolve_layout();
            }),
            median_us(20, || {
                let b = DomHandle::new(&block_html, "https://b.test/");
                b.resolve_layout();
            }),
        ),
        (
            "parse+style+layout flex (100 items)",
            median_us(20, || {
                let mut ks =
                    WaveEngineState::from_html(&flex_html, "https://b.test/", 800.0, 600.0);
                ks.resolve_layout();
            }),
            median_us(20, || {
                let b = DomHandle::new(&flex_html, "https://b.test/");
                b.resolve_layout();
            }),
        ),
        (
            "parse+style+layout grid (100 cells)",
            median_us(20, || {
                let mut ks =
                    WaveEngineState::from_html(&grid_html, "https://b.test/", 800.0, 600.0);
                ks.resolve_layout();
            }),
            median_us(20, || {
                let b = DomHandle::new(&grid_html, "https://b.test/");
                b.resolve_layout();
            }),
        ),
        (
            "parse+style+layout text (40 paras)",
            median_us(15, || {
                let mut ks =
                    WaveEngineState::from_html(&text_html, "https://b.test/", 800.0, 600.0);
                ks.resolve_layout();
            }),
            median_us(15, || {
                let b = DomHandle::new(&text_html, "https://b.test/");
                b.resolve_layout();
            }),
        ),
        {
            let mut ks = WaveEngineState::from_html(&block_html, "https://b.test/", 800.0, 600.0);
            ks.resolve_layout();
            let blitz = DomHandle::new(&block_html, "https://b.test/");
            blitz.resolve_layout();
            (
                "dom.query_selector_all (.card)",
                median_us(50, || {
                    let v = ks.query_selector_all(".card").unwrap();
                    assert_eq!(v.len(), 200);
                }),
                median_us(50, || {
                    let v = blitz.query_selector_all(".card").unwrap();
                    assert_eq!(v.len(), 200);
                }),
            )
        },
        {
            let mut ks = WaveEngineState::from_html(&block_html, "https://b.test/", 800.0, 600.0);
            ks.resolve_layout();
            let blitz = DomHandle::new(&block_html, "https://b.test/");
            blitz.resolve_layout();
            (
                "paint.ksc0 (200 cards)",
                median_us(50, || {
                    let bytes = ks.render_ksc0_scene(false);
                    assert!(bytes.len() > 40);
                }),
                median_us(50, || {
                    let bytes = blitz.render_scene_raw(0, 0, 0, 0, false, false);
                    assert!(bytes.len() > 40);
                }),
            )
        },
    ];

    eprintln!(
        "\n{:<36} {:>10} {:>10} {:>10}",
        "Benchmark", "ks (µs)", "blitz (µs)", "speedup"
    );
    eprintln!("{}", "-".repeat(70));
    for (name, ks_us, blitz_us) in rows {
        let speedup = blitz_us / ks_us.max(0.001);
        eprintln!("{name:<36} {ks_us:>10.1} {blitz_us:>10.1} {speedup:>9.2}x");
    }
}

#[test]
#[ignore = "real-page comparison: run with --release --features engine-wave real_pages_compare -- --ignored --nocapture"]
fn real_pages_compare() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let pages: Vec<(&str, std::path::PathBuf)> = vec![
        (
            "radar-page.html (243 KB)",
            root.join("tests_data/radar-page.html"),
        ),
        (
            "angular_snapshot.html (10 KB)",
            root.join("tests_data/angular_snapshot.html"),
        ),
        (
            "grid-abspos.html",
            root.join("../engine/test/e2e/html/grid-abspos.html"),
        ),
        (
            "grid-auto-row.html",
            root.join("../engine/test/e2e/html/grid-auto-row.html"),
        ),
        (
            "fixed-position.html",
            root.join("../engine/test/e2e/html/fixed-position.html"),
        ),
        (
            "sticky.html",
            root.join("../engine/test/e2e/html/sticky.html"),
        ),
        (
            "offset-geometry.html",
            root.join("../engine/test/e2e/html/offset-geometry.html"),
        ),
        (
            "percent-margin.html",
            root.join("../engine/test/e2e/html/percent-margin.html"),
        ),
    ];

    eprintln!(
        "\n{:<32} {:>9} {:>9} {:>7} {:>8} {:>9} {:>14}",
        "Real page", "ks (ms)", "blitz(ms)", "speed", "ks KSC0", "decode", "rect parity"
    );
    eprintln!("{}", "-".repeat(96));
    for (label, path) in pages {
        let Ok(html) = std::fs::read_to_string(&path) else {
            eprintln!("{label:<32} MISSING ({})", path.display());
            continue;
        };
        let t0 = Instant::now();
        let mut ks = WaveEngineState::from_html(&html, "https://real.test/", 800.0, 600.0);
        ks.resolve_layout();
        let ks_scene = ks.render_ksc0_scene(false);
        let ks_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let mut counters = DecodeCounters::default();
        let decode_ok = decode_ksc0(&ks_scene, &mut counters).is_ok();

        let t1 = Instant::now();
        let blitz = DomHandle::new(&html, "https://real.test/");
        blitz.resolve_layout();
        let _blitz_scene = blitz.render_scene_raw(0, 0, 0, 0, false, false);
        let blitz_ms = t1.elapsed().as_secs_f64() * 1000.0;

        // Compare bounding rects on all elements with an `id` attribute.
        let ids_el = ks.query_selector_all("[id]").unwrap_or_default();
        let mut checked = 0usize;
        let mut exact_2px = 0usize;
        let mut size_2px = 0usize;
        for nid in ids_el.iter().take(60) {
            let Some(id_val) = ks.dom.element(*nid).and_then(|e| {
                e.id_str(ks.dom.attr_pool(), ks.dom.strings())
                    .map(str::to_string)
            }) else {
                continue;
            };
            if id_val.is_empty()
                || !id_val
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                continue;
            }
            let sel = format!("#{id_val}");
            let Ok(b_id) = blitz.query_selector(&sel) else {
                continue;
            };
            if b_id < 0 {
                continue;
            }
            let Some(kr) = ks.bounding_rect(*nid) else {
                continue;
            };
            let br = blitz.test_bounding_rect(b_id as u32);
            checked += 1;
            if (kr.2 - br.2).abs() <= 2.0 && (kr.3 - br.3).abs() <= 2.0 {
                size_2px += 1;
                if (kr.0 - br.0).abs() <= 2.0 && (kr.1 - br.1).abs() <= 2.0 {
                    exact_2px += 1;
                }
            }
        }
        let speed = blitz_ms / ks_ms.max(0.001);
        let parity = if checked == 0 {
            "n/a (0 #ids)".to_string()
        } else {
            format!("{exact_2px}/{checked} pos ({size_2px}/{checked} sz)")
        };
        eprintln!(
            "{:<32} {:>9.2} {:>9.2} {:>6.2}x {:>7}B {:>9} {:>14}",
            label,
            ks_ms,
            blitz_ms,
            speed,
            ks_scene.len(),
            if decode_ok { "OK v19" } else { "ERR" },
            parity
        );
    }
}

#[test]
#[ignore = "WHATWG HTML Living Standard (16 MB) torture test"]
fn whatwg_html_spec_torture() {
    let path = std::env::var("WHATWG_HTML_PATH")
        .unwrap_or_else(|_| "/tmp/whatwg-html-spec.html".to_string());
    let html =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {path}: {e}"));
    let mode = std::env::var("ENGINE_MODE").unwrap_or_else(|_| "both".to_string());
    eprintln!(
        "\n=== WHATWG HTML Spec ({:.2} MiB, {} bytes) [mode={mode}] ===",
        html.len() as f64 / 1_048_576.0,
        html.len()
    );

    if mode == "both" || mode == "ks" {
        let t0 = Instant::now();
        let mut ks =
            WaveEngineState::from_html(&html, "https://html.spec.whatwg.org/", 1280.0, 800.0);
        let parse_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let nodes = ks.dom.live_node_count();

        let t1 = Instant::now();
        ks.dom.resolve_styles();
        let style_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let t2 = Instant::now();
        ks.layout.layout_document(&ks.dom, &mut ks.text);
        let layout_ms = t2.elapsed().as_secs_f64() * 1000.0;
        let boxes = ks.layout.boxes().len();
        let frags = ks.layout.fragments().len();

        let t3 = Instant::now();
        let scene = ks.render_ksc0_scene(false);
        let paint_ms = t3.elapsed().as_secs_f64() * 1000.0;
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let mut counters = DecodeCounters::default();
        let decode_res = decode_ksc0(&scene, &mut counters);
        let decode_ok = decode_res.is_ok();

        let t4 = Instant::now();
        let headings = ks.query_selector_all("h2").map(|v| v.len()).unwrap_or(0);
        let query_ms = t4.elapsed().as_secs_f64() * 1000.0;

        eprintln!(
            "[ks]    parse={parse_ms:.1}ms  style={style_ms:.1}ms  layout={layout_ms:.1}ms  \
             paint={paint_ms:.1}ms  TOTAL={total_ms:.1}ms | nodes={nodes} boxes={boxes} \
             frags={frags} | ksc0={}B (decode={decode_ok}, fills={}, glyphs={}) | \
             qsa(h2)={headings} in {query_ms:.2}ms",
            scene.len(),
            counters.fills,
            counters.glyph_runs
        );
    }

    if mode == "both" || mode == "blitz" {
        let t0 = Instant::now();
        let blitz = DomHandle::new(&html, "https://html.spec.whatwg.org/");
        let parse_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        blitz.resolve_layout();
        let resolve_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let t2 = Instant::now();
        let scene = blitz.render_scene_raw(0, 0, 0, 0, false, false);
        let paint_ms = t2.elapsed().as_secs_f64() * 1000.0;
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t3 = Instant::now();
        let headings = blitz.query_selector_all("h2").map(|v| v.len()).unwrap_or(0);
        let query_ms = t3.elapsed().as_secs_f64() * 1000.0;

        eprintln!(
            "[blitz] parse={parse_ms:.1}ms  style+layout={resolve_ms:.1}ms  \
             paint={paint_ms:.1}ms  TOTAL={total_ms:.1}ms | ksc0={}B | \
             qsa(h2)={headings} in {query_ms:.2}ms",
            scene.len()
        );
    }
}
