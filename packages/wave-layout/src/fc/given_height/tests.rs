use super::*;
use crate::geometry::PhysicalRect;
use crate::LayoutEngine;
use wave_dom::Document;
use wave_text::TextContext;

fn layout_html(html: &str) -> (Document, LayoutEngine) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut TextContext::new());
    (doc, engine)
}

fn rect_of(doc: &Document, engine: &LayoutEngine, id: &str) -> PhysicalRect {
    let selector = format!("#{id}");
    let node = doc
        .query_selector(doc.root(), &selector)
        .expect("selector")
        .expect("node");
    engine.bounding_client_rect(node).expect("rect")
}

fn rect_in(html: &str, id: &str) -> PhysicalRect {
    let (doc, engine) = layout_html(html);
    rect_of(&doc, &engine, id)
}

fn close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.01,
        "expected {expected}, got {actual}"
    );
}

const GRID: &str = "<!doctype html><style>body{margin:0}</style>\
        <div style=\"display:grid;grid-template-columns:100px 100px\">";

#[test]
fn stretched_item_relays_absolute_descendant() {
    let html = format!("{GRID}<div style=\"height:100px\"></div><div style=\"position:relative\"><div style=\"height:20px\"></div><div id=a style=\"position:absolute;bottom:0;height:10px;width:5px\"></div></div></div>");
    close(rect_in(&html, "a").y, 90.0);
}

#[test]
fn stretched_item_relays_align_content_center() {
    let html = format!("{GRID}<div style=\"height:100px\"></div><div style=\"align-content:center\"><div id=child style=\"height:20px\"></div></div></div>");
    close(rect_in(&html, "child").y, 40.0);
}

#[test]
fn stretched_item_relays_percentage_transform() {
    let html = format!("{GRID}<div style=\"height:200px\"></div><div id=item style=\"transform:translateY(50%)\"></div></div>");
    let rect = rect_in(&html, "item");
    close(rect.y, 100.0);
    close(rect.height, 200.0);
}

#[test]
fn plain_stretched_item_keeps_its_row() {
    let html = format!("{GRID}<div style=\"height:100px\"></div><div id=item></div></div>");
    let rect = rect_in(&html, "item");
    close(rect.y, 0.0);
    close(rect.height, 100.0);
}

#[test]
fn nested_flex_uses_the_height_memo() {
    let mut body = String::new();
    for level in 0..40 {
        body.push_str("<div style=\"display:flex\">");
        for leaf in 0..10 {
            let id = if level == 0 && leaf == 0 {
                " id=leaf"
            } else {
                ""
            };
            body.push_str(&format!("<div{id} style=\"width:10px;height:10px\"></div>"));
        }
    }
    body.push_str(&"</div>".repeat(40));
    let html = format!("<!doctype html><style>body{{margin:0}}</style><body>{body}</body>");
    MEMO_MISSES.set(0);
    let (doc, engine) = layout_html(&html);
    let misses = MEMO_MISSES.get();
    let leaf = rect_of(&doc, &engine, "leaf");
    close(leaf.y, 0.0);
    close(leaf.height, 10.0);
    assert!(misses <= 4_000, "memo misses: {misses}");
}
