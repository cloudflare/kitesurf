// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A one-line text input sits on the baseline of its inner text, not on its bottom edge.

use crate::DomHandle;

/// A font with the Ahem test font's metrics: 0.8em ascent, 0.2em descent, 1em advances.
fn ahem_bytes() -> Vec<u8> {
    let mut bytes = std::fs::read(crate::test_assets::engine_dir().join("public/fonts/Arimo.ttf"))
        .expect("Arimo.ttf");
    let head = table_offset(&bytes, b"head");
    let upem = u16::from_be_bytes([bytes[head + 18], bytes[head + 19]]);
    let ascent = (f32::from(upem) * 0.8).round() as i16;
    let descent = -((f32::from(upem) * 0.2).round() as i16);
    let hhea = table_offset(&bytes, b"hhea");
    bytes[hhea + 4..hhea + 6].copy_from_slice(&ascent.to_be_bytes());
    bytes[hhea + 6..hhea + 8].copy_from_slice(&descent.to_be_bytes());
    bytes[hhea + 8..hhea + 10].copy_from_slice(&0i16.to_be_bytes());
    let os2 = table_offset(&bytes, b"OS/2");
    bytes[os2 + 68..os2 + 70].copy_from_slice(&ascent.to_be_bytes());
    bytes[os2 + 70..os2 + 72].copy_from_slice(&descent.to_be_bytes());
    bytes[os2 + 72..os2 + 74].copy_from_slice(&0i16.to_be_bytes());
    bytes[os2 + 74..os2 + 76].copy_from_slice(&ascent.to_be_bytes());
    bytes[os2 + 76..os2 + 78].copy_from_slice(&descent.to_be_bytes());
    let metrics = usize::from(u16::from_be_bytes([bytes[hhea + 34], bytes[hhea + 35]]));
    let hmtx = table_offset(&bytes, b"hmtx");
    for index in 0..metrics {
        let entry = hmtx + index * 4;
        bytes[entry..entry + 2].copy_from_slice(&upem.to_be_bytes());
    }
    bytes
}

fn table_offset(bytes: &[u8], tag: &[u8; 4]) -> usize {
    let count = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
    for index in 0..count {
        let record = 12 + index * 16;
        if &bytes[record..record + 4] == tag {
            return u32::from_be_bytes([
                bytes[record + 8],
                bytes[record + 9],
                bytes[record + 10],
                bytes[record + 11],
            ]) as usize;
        }
    }
    panic!("missing font table {tag:?}");
}

/// Register the Ahem metrics under the `Ahem` family the tests ask for.
pub(super) fn deliver_ahem(dom: &DomHandle) {
    dom.doc_for_test()
        .borrow_mut()
        .deliver_font("Ahem", ahem_bytes());
    dom.layout_dirty.set(true);
}

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    deliver_ahem(&dom);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> [f32; 4] {
    let id = dom.query_selector(selector).expect("valid selector");
    assert!(id > 0, "{selector} must match");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test();
    let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
    [rect.x, rect.y, rect.width, rect.height]
}

fn page(input: &str) -> String {
    format!(
        concat!(
            "<!DOCTYPE html><style>",
            "html,body{{margin:0}}p{{margin:0;font:16px/20px Ahem}}",
            "input{{margin:0;padding:0;border:0;vertical-align:baseline;font-family:Ahem}}",
            "textarea{{font-family:Ahem}}",
            "</style>{input}"
        ),
        input = input
    )
}

fn row(id: &str, style: &str) -> String {
    format!(
        "<p id={id}><input id=i{id} style=\"{style}\"><span id=z{id} style=\"display:inline-block;width:0;height:0\"></span></p>"
    )
}

fn baseline_offset(dom: &DomHandle, id: &str) -> f32 {
    let row = rect(dom, &format!("#{id}"));
    let zero = rect(dom, &format!("#z{id}"));
    zero[1] - row[1]
}

#[test]
fn text_input_baseline_is_its_inner_text_baseline() {
    let html = page(&format!(
        "{}{}{}{}{}",
        row("a", "height:40px;font-size:20px"),
        row("b", "height:20px;font-size:20px"),
        row("c", "height:40px;padding:5px;border:2px solid;font-size:20px"),
        "<p id=cb><input id=icb type=checkbox style=\"width:13px;height:13px\"><span id=zcb style=\"display:inline-block;width:0;height:0\"></span></p>",
        "<p id=ta><textarea id=ita style=\"height:40px;font-size:20px\">X</textarea><span id=zta style=\"display:inline-block;width:0;height:0\"></span></p>",
    ));
    let dom = laid_out(&html);
    assert_eq!(rect(&dom, "#a")[3], 40.0, "tall input row height");
    assert!(
        (baseline_offset(&dom, "a") - 26.0).abs() < 0.1,
        "tall input baseline"
    );
    assert_eq!(rect(&dom, "#b")[3], 21.0, "short input row height");
    assert!(
        (baseline_offset(&dom, "b") - 16.0).abs() < 0.1,
        "short input baseline"
    );
    assert!(
        (baseline_offset(&dom, "c") - 33.0).abs() < 0.1,
        "padded input baseline"
    );
    assert!(
        (baseline_offset(&dom, "cb") - 15.0).abs() < 0.1,
        "checkbox keeps its bottom edge baseline"
    );
    assert!(
        (baseline_offset(&dom, "ta") - 46.0).abs() < 0.1,
        "textarea keeps its bottom edge baseline"
    );
}

#[test]
fn empty_grid_button_sits_on_its_content_box_bottom() {
    let html = concat!(
        "<!DOCTYPE html><style>",
        "html,body{margin:0;font:0/0 Ahem}",
        "button{display:inline-grid;margin:0;padding:1px;border:2px solid;font-family:Ahem;font-size:16px}",
        "</style>",
        "<div id=row style=\"display:flow-root\">",
        "<span id=mark style=\"display:inline-block;width:0;height:0\"></span>",
        "<button id=b></button></div>",
        "<div id=tall style=\"display:flow-root\">",
        "<span id=tmark style=\"display:inline-block;width:0;height:0\"></span>",
        "<button id=tb style=\"height:60px\"></button></div>",
    );
    let dom = laid_out(html);
    assert_eq!(rect(&dom, "#b")[3], 6.0, "empty grid button height");
    assert!(
        (rect(&dom, "#mark")[1] - 3.0).abs() < 0.1,
        "empty grid button baseline"
    );
    assert_eq!(rect(&dom, "#tall")[3], 60.0, "tall grid button row height");
    assert!(
        (rect(&dom, "#tmark")[1] - rect(&dom, "#tall")[1] - 57.0).abs() < 0.1,
        "tall grid button baseline"
    );
}
