// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::LayoutEngine;
use wave_dom::Document;
use wave_text::TextContext;

fn layout(html: &str) -> (Document, LayoutEngine) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut text);
    (doc, engine)
}

fn rect(doc: &Document, engine: &LayoutEngine, id: &str) -> crate::geometry::PhysicalRect {
    let node = doc
        .query_selector(doc.root(), &format!("#{id}"))
        .expect("valid selector")
        .expect("element found");
    engine.bounding_client_rect(node).expect("node rect")
}

fn close(a: f32, b: f32) {
    assert!((a - b).abs() < 0.01, "expected {b}, got {a}");
}

fn assert_box(doc: &Document, engine: &LayoutEngine, id: &str, x: f32, y: f32, w: f32, h: f32) {
    let r = rect(doc, engine, id);
    close(r.x, x);
    close(r.y, y);
    close(r.width, w);
    close(r.height, h);
}

const BL2_C: &str = "<!DOCTYPE HTML><meta charset=utf-8><style>\
body{margin:0}\
.item{inline-size:40px;box-sizing:border-box;border:solid 5px hotpink;line-height:0;\
margin-block-start:3px;margin-block-end:5px}\
.small{width:20px;height:20px;border:solid 5px cyan}\
.last{align-self:last baseline}\
.g{display:grid;grid-template:150px 150px 150px/100px 100px 100px 100px;\
position:relative;margin-bottom:10px}\
.sg{display:grid;grid-template:subgrid/subgrid}\
span{width:20px;height:20px;box-sizing:border-box;border:solid 5px orange;display:inline-block}\
</style>\
<div class=\"g\" id=\"gC\">\
  <div class=\"sg\" id=\"sC\" style=\"gap:10px;grid-column:1/span 2;grid-row:1/span 3\">\
    <div class=\"sg\" id=\"tC\" style=\"gap:20px;grid-column:1/span 2;grid-row:1/span 2\">\
      <div class=\"item last\" id=\"aC\" style=\"grid-row:2;grid-column:2\"><span></span><br><span></span></div>\
    </div>\
  </div>\
  <div class=\"item small last\" id=\"bC\" style=\"grid-row:2;grid-column:4\"></div>\
</div>";

const BL3: &str = "<!DOCTYPE HTML><meta charset=utf-8><style>\
body{margin:0}\
.g{display:grid;grid-template:150px 150px 150px/100px 100px 100px 100px;\
position:relative;margin-bottom:10px}\
.sg{display:grid;grid-template:subgrid/subgrid}\
.it{height:20px;background:red;align-self:start;justify-self:start}\
</style>\
<div class=\"g\" id=\"gE\">\
  <div class=\"sg\" id=\"sE\" style=\"gap:10px;grid-column:1/span 2;grid-row:1/span 2\">\
    <div class=\"sg\" id=\"tE\" style=\"gap:20px;grid-column:1/span 2;grid-row:1/span 2\">\
      <div class=\"it\" id=\"aE\" style=\"grid-row:2;grid-column:2\"></div>\
    </div>\
  </div>\
</div>\
<div class=\"g\" id=\"gF\">\
  <div class=\"sg\" id=\"sF\" style=\"gap:10px;grid-column:1/span 2;grid-row:1/span 3\">\
    <div class=\"sg\" id=\"tF\" style=\"gap:20px;grid-column:1/span 2;grid-row:2/span 2\">\
      <div class=\"it\" id=\"aF\" style=\"grid-row:1;grid-column:2\"></div>\
    </div>\
  </div>\
</div>\
<div class=\"g\" id=\"gG\">\
  <div class=\"sg\" id=\"sG\" style=\"gap:10px;grid-column:1/span 2;grid-row:1/span 3\">\
    <div class=\"sg\" id=\"tG\" style=\"gap:20px;grid-column:1/span 2;grid-row:1/span 2\">\
      <div class=\"sg\" id=\"uG\" style=\"gap:30px;grid-column:1/span 2;grid-row:1/span 2\">\
        <div class=\"it\" id=\"aG\" style=\"grid-row:2;grid-column:2\"></div>\
      </div>\
    </div>\
  </div>\
</div>";

#[test]
fn nested_subgrid_gaps_reach_every_placed_item_side() {
    let (doc, engine) = layout(BL2_C);
    assert_box(&doc, &engine, "aC", 110.0, 240.0, 40.0, 50.0);
    assert_box(&doc, &engine, "bC", 300.0, 265.0, 20.0, 20.0);

    let (doc, engine) = layout(BL3);
    let rel_y = |id: &str, grid: &str| rect(&doc, &engine, id).y - rect(&doc, &engine, grid).y;
    let rel_x = |id: &str, grid: &str| rect(&doc, &engine, id).x - rect(&doc, &engine, grid).x;
    close(rel_y("aE", "gE"), 160.0);
    close(rel_y("aF", "gF"), 155.0);
    close(rel_y("aG", "gG"), 165.0);
    close(rel_x("aG", "gG"), 115.0);
}

const BASELINE_007F: &str = "<!DOCTYPE HTML><meta charset=utf-8><style>\
body{margin:0}\
.item{inline-size:40px;box-sizing:border-box;border:solid 5px hotpink;line-height:0;\
margin-block-start:3px;margin-block-end:5px}\
.small{width:20px;height:20px;border:solid 5px cyan}\
.first{align-self:baseline}\
.last{align-self:last baseline}\
.item.small.first{block-size:50px}\
span{width:20px;height:20px;box-sizing:border-box;border:solid 5px orange;display:inline-block}\
.g{display:grid;grid-template:auto auto/100px 100px 100px 100px;position:relative;margin-bottom:10px}\
.sg{display:grid;grid-template:subgrid/subgrid;grid-column:1/span 2;grid-row:1/span 2;gap:20px;\
margin-block-start:11px;margin-block-end:9px;border:solid 2px black;\
padding-block-start:7px;padding-block-end:4px}\
</style>\
<div class=\"g\" id=\"g2\">\
  <div class=\"sg\" id=\"s2\"><div class=\"item first\" id=\"a2\"><span></span><br><span></span></div></div>\
  <div class=\"item small first\" id=\"c2\" style=\"grid-row:1;grid-column:3\"></div>\
  <div class=\"item small first\" id=\"e2\" style=\"grid-row:2;grid-column:3\"></div>\
</div>\
<div class=\"g\" id=\"g3\">\
  <div class=\"sg\" id=\"s3\"><div class=\"item last\" id=\"b3\"><span></span><br><span></span></div></div>\
  <div class=\"item small first\" id=\"c3\" style=\"grid-row:1;grid-column:3\"></div>\
  <div class=\"item small first\" id=\"e3\" style=\"grid-row:2;grid-column:3\"></div>\
</div>";

#[test]
fn subgrid_inset_is_not_added_to_auto_row_baseline_descent() {
    let (doc, engine) = layout(BASELINE_007F);
    close(rect(&doc, &engine, "e2").y, 96.0);
    close(rect(&doc, &engine, "a2").y, 28.0);
    let g3 = rect(&doc, &engine, "g3").y;
    close(rect(&doc, &engine, "e3").y - g3, 91.0);
}

const ASPECT_RATIO_GRID3: &str = "<!DOCTYPE HTML><meta charset=utf-8><style>\
body{margin:0}\
.grid{display:grid;grid-template-columns:auto;grid-template-rows:100px;justify-content:start}\
.subgrid{display:grid;grid-template-columns:subgrid;grid-template-rows:subgrid}\
.stretched{aspect-ratio:1/1;align-self:stretch}\
.two-columns{grid-template-columns:auto auto;grid-template-rows:auto}\
.row-sizer{grid-column:2;width:10px;height:100px}\
</style>\
<div class=\"grid two-columns\" id=\"g3\">\
  <div class=\"subgrid\" id=\"s3\"><div class=\"stretched\" id=\"c3\"></div></div>\
  <div class=\"row-sizer\" id=\"r3\"></div>\
</div>";

const ROW_TRANSFER: &str = "<!DOCTYPE HTML><meta charset=utf-8><style>\
body{margin:0}\
.grid{display:inline-grid;grid-template-rows:auto;grid-template-columns:auto}\
.subgrid{display:grid;grid-template-rows:subgrid;grid-template-columns:auto}\
.subgrid>div{grid-area:1/1;background:green}\
.item{aspect-ratio:1;height:100%}\
.tall{height:100px}\
</style>\
<div class=\"grid\" id=\"g\"><div class=\"subgrid\" id=\"s\">\
<div class=\"item\" id=\"i\"></div><div class=\"tall\" id=\"t\"></div></div></div>";

#[test]
fn subgrid_items_reresolve_inline_contribution_after_row_sizing() {
    let (doc, engine) = layout(ASPECT_RATIO_GRID3);
    assert_box(&doc, &engine, "s3", 0.0, 0.0, 100.0, 100.0);
    assert_box(&doc, &engine, "c3", 0.0, 0.0, 100.0, 100.0);

    let (doc, engine) = layout(ROW_TRANSFER);
    assert_box(&doc, &engine, "g", 0.0, 0.0, 100.0, 100.0);
    assert_box(&doc, &engine, "s", 0.0, 0.0, 100.0, 100.0);
}
