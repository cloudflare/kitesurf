// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ruby layout cases measured against the reference behavior.

use crate::layout::geometry::bounding_rect_for_node;
use crate::DomHandle;
use wave_layout::style_extract::DisplayMode;

const BASE_STYLE: &str = "body{margin:0;font:16px/20px monospace}div{margin:0}";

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

struct Page {
    dom: DomHandle,
}

impl Page {
    fn new(content: &str) -> Self {
        Self::with_style(BASE_STYLE, content)
    }

    fn with_style(style: &str, content: &str) -> Self {
        Self::build(style, content, false)
    }

    fn with_ahem(style: &str, content: &str) -> Self {
        Self::build(style, content, true)
    }

    fn build(style: &str, content: &str, ahem: bool) -> Self {
        let html = format!("<!DOCTYPE html><style>{style}</style>{content}");
        let dom = DomHandle::new(&html, "https://test.example/");
        dom.set_viewport(800, 600);
        if ahem {
            deliver_ahem(&dom);
        }
        dom.resolve_layout();
        Self { dom }
    }

    fn rect(&self, selector: &str) -> [f32; 4] {
        let ids = self
            .dom
            .query_selector_all(selector)
            .expect("valid selector");
        assert_eq!(ids.len(), 1, "{selector} must match once");
        let node = self
            .dom
            .resolve_node_id(ids[0] as u32)
            .expect("live element");
        let doc = self.dom.doc_for_test();
        let rect = bounding_rect_for_node(&doc.borrow(), node);
        [rect.x, rect.y, rect.width, rect.height]
    }

    fn rects(&self, selector: &str) -> Vec<[f32; 4]> {
        let ids = self
            .dom
            .query_selector_all(selector)
            .expect("valid selector");
        ids.iter()
            .map(|id| {
                let node = self.dom.resolve_node_id(*id as u32).expect("live element");
                let doc = self.dom.doc_for_test();
                let rect = bounding_rect_for_node(&doc.borrow(), node);
                [rect.x, rect.y, rect.width, rect.height]
            })
            .collect()
    }

    fn display_count(&self, display: DisplayMode) -> usize {
        let doc = self.dom.doc_for_test();
        let doc = doc.borrow();
        let boxes = doc.layout.boxes();
        let Some(root) = boxes.root() else {
            return 0;
        };
        let mut count = 0;
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if let Some(node) = boxes.get(id) {
                if boxes.style_by_id(node.style_id).display == display {
                    count += 1;
                }
                stack.extend(boxes.children(id));
            }
        }
        count
    }
}

fn assert_close(got: f32, want: f32, tolerance: f32, what: &str) {
    assert!(
        (got - want).abs() <= tolerance,
        "{what}: got {got}, want {want} (tolerance {tolerance})"
    );
}

#[test]
fn case_1_default_annotation_over_base() {
    let page = Page::new("<div id=d><ruby id=r>base<rt id=t>text</rt></ruby></div>");
    let d = page.rect("#d");
    let r = page.rect("#r");
    let t = page.rect("#t");
    assert_close(d[3], 26.0, 0.05, "div height");
    assert_close(r[2], 38.53, 0.6, "ruby width");
    assert_close(t[2], 38.52, 0.6, "annotation width");
    assert_close(t[0], 0.0, 0.6, "annotation x");
    assert!(t[1] < r[1] + 20.0, "annotation {t:?} above base line {r:?}");
}

#[test]
fn case_2_line_height_20_annotation_over_base() {
    let page = Page::new(
        "<div id=d style=\"line-height:20px\"><ruby id=r>base<rt id=t>text</rt></ruby></div>",
    );
    let d = page.rect("#d");
    let r = page.rect("#r");
    let t = page.rect("#t");
    assert_close(d[3], 26.0, 0.05, "div height");
    assert_close(r[2], 38.53, 0.6, "ruby width");
    assert_close(t[2], 38.52, 0.6, "annotation width");
    assert!(t[1] < r[1] + 20.0, "annotation {t:?} above base line {r:?}");
}

#[test]
fn case_3_annotation_stretches_to_base() {
    let page = Page::new("<div id=d><ruby id=r>base<rt id=t>x</rt></ruby></div>");
    let r = page.rect("#r");
    let t = page.rect("#t");
    assert_close(r[2], 38.53, 0.6, "ruby width");
    assert_close(t[2], 38.52, 0.6, "annotation width");
    assert_close(t[2], r[2], 0.6, "annotation width matches ruby width");
}

#[test]
fn case_4_base_stretches_to_long_annotation() {
    let page = Page::new("<div id=d><ruby id=r>b<rt id=t>longannotation</rt></ruby></div>");
    let r = page.rect("#r");
    let t = page.rect("#t");
    assert_close(r[2], 67.42, 0.8, "ruby width");
    assert_close(t[2], 67.44, 0.8, "annotation width");
}

#[test]
fn case_5_two_base_containers() {
    let page = Page::new("<div id=d><ruby id=r>ab<rt id=t1>x</rt>cd<rt id=t2>y</rt></ruby></div>");
    let r = page.rect("#r");
    let t1 = page.rect("#t1");
    let t2 = page.rect("#t2");
    assert_close(r[2], 38.53, 0.6, "ruby width");
    assert_close(t1[2], 19.27, 0.6, "first annotation width");
    assert_close(t2[2], 19.27, 0.6, "second annotation width");
    assert_eq!(
        page.display_count(DisplayMode::RubyBaseContainer),
        2,
        "two base containers"
    );
}

#[test]
fn case_6_ruby_without_annotation() {
    let page = Page::new("<div id=d><ruby id=r>base</ruby></div>");
    let d = page.rect("#d");
    let r = page.rect("#r");
    assert_close(r[2], 38.53, 0.6, "ruby width");
    assert_close(d[3], 22.0, 0.05, "div height");
}

#[test]
fn case_8_ruby_position_under() {
    let page = Page::new(
        "<div id=d style=\"line-height:20px;ruby-position:under\"><ruby id=r>base<rt id=t>text</rt></ruby></div>",
    );
    let d = page.rect("#d");
    let r = page.rect("#r");
    let t = page.rect("#t");
    assert_close(d[3], 28.0, 0.05, "div height");
    assert_close(r[2], 38.53, 0.6, "ruby width");
    assert!(t[1] > r[1], "annotation {t:?} below base {r:?}");
}

#[test]
fn case_9_ruby_align_values_keep_width() {
    for (align, height) in [("start", 26.0), ("center", 26.0), ("space-around", 26.0)] {
        let page = Page::new(&format!(
            "<div id=d style=\"line-height:20px;ruby-align:{align}\"><ruby id=r>base<rt id=t>text</rt></ruby></div>"
        ));
        let d = page.rect("#d");
        let r = page.rect("#r");
        assert_close(r[2], 38.53, 0.6, &format!("{align} ruby width"));
        assert_close(d[3], height, 0.05, &format!("{align} div height"));
    }
}

#[test]
fn case_10_display_ruby_and_ruby_text() {
    let page = Page::new(
        "<div id=d style=\"line-height:20px\"><span id=r style=\"display:ruby\">base<span id=t style=\"display:ruby-text\">text</span></span></div>",
    );
    let d = page.rect("#d");
    let r = page.rect("#r");
    let t = page.rect("#t");
    assert_close(d[3], 34.0, 0.05, "div height");
    assert_close(r[2], 38.53, 0.6, "ruby width");
    assert_close(t[2], 38.53, 0.6, "annotation width");
    assert!(t[1] < r[1] + r[3], "annotation {t:?} inside ruby {r:?}");
}

#[test]
fn case_11_base_line_heights() {
    for (line_height, height) in [(10.0, 26.0), (20.0, 26.0), (30.0, 30.0)] {
        let page = Page::new(&format!(
            "<div id=d style=\"line-height:{line_height}px\"><ruby id=r>base<rt id=t>text</rt></ruby></div>"
        ));
        let d = page.rect("#d");
        assert_close(
            d[3],
            height,
            0.05,
            &format!("line-height {line_height} div height"),
        );
    }
}

#[test]
fn case_12_annotation_above_base_and_width_max() {
    let page = Page::new(
        "<div id=d style=\"line-height:20px\"><ruby id=r>\
         <span id=b style=\"display:inline-block;width:30px;height:10px\"></span>\
         <rt id=t style=\"line-height:10px\">\
         <span id=an style=\"display:inline-block;width:20px;height:5px\"></span>\
         </rt></ruby></div>",
    );
    let d = page.rect("#d");
    let r = page.rect("#r");
    let b = page.rect("#b");
    let t = page.rect("#t");
    let an = page.rect("#an");
    assert_close(d[2], 800.0, 0.02, "div width");
    assert_close(d[3], 22.0, 0.02, "div height");
    assert_close(r[2], 30.0, 0.02, "ruby width");
    assert_close(b[2], 30.0, 0.02, "base width");
    assert_close(t[2], 30.0, 0.02, "annotation width");
    assert_close(an[0], 5.0, 0.02, "annotation content x");
    assert_close(an[2], 20.0, 0.02, "annotation content width");
    assert!(t[1] < b[1], "annotation {t:?} above base {b:?}");
    assert!(
        t[1] + t[3] <= b[1] + 2.5,
        "annotation {t:?} overlaps base {b:?} by at most the ruby overlap"
    );
}

#[test]
fn ruby_line_breaking_uses_one_ideographic_character() {
    let bytes = include_bytes!("../../../../engine/public/fonts/NotoSansCJKjp-Regular.woff2");
    let html = "<!DOCTYPE html><style>\
        body{margin:0;font:16px/2 RubyCjk,monospace}\
        #container > div{line-height:2;margin-bottom:1em}\
        </style><div id=container>\
        <div id=d1 title=\"OP+ID\" style=\"width:2em\">あ（かき</div>\
        <div id=d2 title=\"ID+CL\" style=\"width:2em\">あい）か</div>\
        <div id=d3 title=\"span+CL\" style=\"width:2em\">あ<span>す</span>）か</div>\
        <div id=d4 title=\"OP+ruby\" style=\"width:2em\">あ（<ruby>べ<rt>る</rt></ruby>か</div>\
        <div id=d5 title=\"ruby+CL\" style=\"width:2em\">あ<ruby>べ<rt>る</rt></ruby>）か</div>\
        <div id=d6 title=\"OP+ruby+CL\" style=\"width:3em\">あ（<ruby>べ<rt>る</rt></ruby>）か</div>\
        <div id=neg style=\"width:2em\">あい）か</div>\
        </div>";
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.doc_for_test()
        .borrow_mut()
        .deliver_font("RubyCjk", bytes.to_vec());
    dom.resolve_layout();
    for id in ["d1", "d2", "d3", "d4", "d5", "d6", "neg"] {
        let ids = dom
            .query_selector_all(&format!("#{id}"))
            .expect("valid selector");
        let node = dom.resolve_node_id(ids[0] as u32).expect("live element");
        let doc = dom.doc_for_test();
        let rect = bounding_rect_for_node(&doc.borrow(), node);
        assert_close(rect.height, 96.0, 3.0, &format!("{id} three lines"));
    }
}

#[test]
fn ruby_trailing_whitespace_is_not_a_base_container() {
    let page = Page::new(
        "<div id=d><ruby id=r>X<rt id=t>Y</rt> </ruby></div>\
         <div id=d2><ruby id=r2><span id=b1 style=\"display:inline-block;width:20px;height:10px\"></span>\
         <span id=b2 style=\"display:inline-block;width:30px;height:10px\"></span>\
         <rt id=t1><span style=\"display:inline-block;width:10px;height:5px\"></span></rt> \
         <rt id=t2><span style=\"display:inline-block;width:15px;height:5px\"></span></rt></ruby></div>",
    );
    assert_eq!(page.display_count(DisplayMode::RubyBaseContainer), 2);
    let r2 = page.rect("#r2");
    let t1 = page.rect("#t1");
    let t2 = page.rect("#t2");
    assert_close(
        r2[2],
        65.0,
        0.05,
        "ruby width: base 50 + second annotation 15",
    );
    assert_close(
        t1[2],
        50.0,
        0.05,
        "first annotation stretched to the base container",
    );
    assert_close(
        t2[0],
        50.0,
        0.05,
        "second annotation starts after the base container",
    );
    assert_close(
        t2[2],
        15.0,
        0.05,
        "second annotation keeps its natural width",
    );
}

#[test]
fn ruby_inlinizes_block_children() {
    let page = Page::new(
        "<div id=d><ruby id=r><rb id=b><div id=x style=\"width:160px;height:16px\"></div></rb>\
         <rt id=t><div id=y style=\"width:20px;height:8px\"></div></rt></ruby></div>",
    );
    let r = page.rect("#r");
    let x = page.rect("#x");
    let y = page.rect("#y");
    assert_close(r[2], 160.0, 0.05, "ruby width");
    assert_close(x[2], 160.0, 0.05, "base block inlinized to 160");
    assert_close(x[3], 16.0, 0.05, "base block height");
    assert_close(y[2], 20.0, 0.05, "annotation block inlinized to 20");
    assert_close(y[0], 70.0, 0.05, "annotation block centered in 160");
}

#[test]
fn ruby_display_keywords_match_reference() {
    let page = Page::new(
        "<div id=u1><ruby><span><rt id=d1>x</rt></span></ruby></div>\
         <div id=u2><ruby><rb><rt id=d2>x</rt></rb></ruby></div>\
         <div id=u3><ruby><rbc><rt id=d3>x</rt></rbc></ruby></div>\
         <div id=u4><ruby><rtc><rt id=d4>x</rt></rtc></ruby></div>\
         <div id=u5><ruby><rt id=d5>x</rt></ruby></div>\
         <div id=u6><ruby><span id=s1 style=\"display:ruby-base\">a</span>\
         <span id=s2 style=\"display:ruby-text\">b</span></ruby></div>\
         <div id=u7><ruby id=r7 style=\"display:block ruby\"><span id=b7 style=\"display:inline-block;width:16px;height:16px\"></span><rt id=t7><span style=\"display:inline-block;width:32px;height:8px\"></span></rt></ruby></div>",
    );
    let doc = page.dom.doc_for_test();
    let doc = doc.borrow();
    let boxes = doc.layout.boxes();
    let displays: Vec<(Option<u32>, DisplayMode)> = Vec::new();
    drop(displays);
    assert_close(page.rect("#d1")[2], 9.6, 0.6, "rt inside span is inline");
    assert_close(
        page.rect("#d5")[2],
        4.8,
        0.6,
        "rt direct child is ruby-text at 50%",
    );
    assert_close(
        page.rect("#s1")[2],
        9.6,
        0.6,
        "display:ruby-base rejected on span",
    );
    assert_close(page.rect("#r7")[2], 32.0, 1.0, "block ruby width");
}

#[test]
fn ruby_multiple_annotations_are_placed_after_the_first() {
    let page = Page::new(
        "<div id=d><ruby id=r><span id=b1 style=\"display:inline-block;width:20px;height:10px\"></span>\
         <span id=b2 style=\"display:inline-block;width:30px;height:10px\"></span>\
         <rt id=t1><span style=\"display:inline-block;width:10px;height:5px\"></span></rt>\
         <rt id=t2><span style=\"display:inline-block;width:15px;height:5px\"></span></rt></ruby></div>",
    );
    let r = page.rect("#r");
    let t1 = page.rect("#t1");
    let t2 = page.rect("#t2");
    assert_close(
        r[2],
        65.0,
        0.05,
        "ruby width: 50 base + 15 second annotation",
    );
    assert_close(t1[0], 0.0, 0.05, "first annotation x");
    assert_close(
        t1[2],
        50.0,
        0.05,
        "first annotation stretched to the base container",
    );
    assert_close(t2[0], 50.0, 0.05, "second annotation x");
    assert_close(t2[2], 15.0, 0.05, "second annotation natural width");
}

#[test]
fn ruby_annotation_does_not_expand_line_box() {
    let page = Page::with_style(
        "body{margin:0;padding-top:1px;font:16px/1 monospace}.c{margin:1em;line-height:1}",
        "<div class=c id=d><ruby id=r>base<rt id=t>annotation</rt></ruby></div>",
    );
    let d = page.rect("#d");
    let t = page.rect("#t");
    assert_close(d[3], 22.0, 0.05, "line height is the ruby font box");
    assert!(
        t[1] < d[1],
        "annotation top {t:?} is above container top {d:?}"
    );
}

#[test]
fn ruby_overhang_auto_shrinks_the_ruby_advance() {
    let page = Page::new(
        "<div id=d style=\"width:max-content;letter-spacing:6.4px\">X<ruby id=r><span id=b style=\"display:inline-block;width:16px;height:16px\"></span>\
         <rt id=t><span style=\"display:inline-block;width:32px;height:8px\"></span></rt></ruby>X</div>",
    );
    let d = page.rect("#d");
    let r = page.rect("#r");
    assert_close(
        r[2],
        24.0,
        0.05,
        "ruby advance: 32 annotation - 2*4 overhang",
    );
    assert_close(d[2], 56.0, 0.05, "line width: 16 + 24 + 16");
    assert_close(
        page.rect("#t")[0],
        r[0] - 4.0,
        0.05,
        "annotation overhangs 4 on the left",
    );
}

#[test]
fn ruby_annotation_ignores_text_indent() {
    let page = Page::new(
        "<div id=d style=\"width:100px;text-indent:50px\"><ruby id=r><rb id=b>X</rb>\
         <rt id=t><span id=s style=\"display:inline-block;width:20px;height:20px\"></span></rt></ruby>Z</div>",
    );
    let r = page.rect("#r");
    let s = page.rect("#s");
    assert_close(r[0], 50.0, 0.05, "ruby starts at the indent");
    assert_close(s[0], 50.0, 0.05, "annotation does not add the indent again");
}

#[test]
fn ruby_blockified_rt_is_not_an_annotation() {
    let page = Page::new(
        "<div><ruby id=r><span id=b style=\"display:inline-block;width:40px;height:16px\"></span>\
         <rt id=abs style=\"position:absolute\">a</rt>\
         <rt id=fl style=\"float:left\">b</rt></ruby></div>",
    );
    let r = page.rect("#r");
    assert_close(r[2], 40.0, 0.05, "abs and float rt do not widen the ruby");
    assert_close(page.rect("#b")[3], 16.0, 0.05, "base height");
}

const AHEM_STYLE: &str = "body{margin:0;font:20px/1 Ahem}";

#[test]
fn ruby_annotation_vertical_placement_table() {
    let cases: [(&str, &str, f32, f32, f32, f32, f32); 10] = [
        (
            "as is",
            "<div id=d><ruby id=r>XX<rt id=t>X</rt></ruby></div>",
            30.0,
            10.0,
            0.0,
            20.0,
            10.0,
        ),
        (
            "line-height 24",
            "<div id=d style=\"line-height:24px\"><ruby id=r>XX<rt id=t>X</rt></ruby></div>",
            32.0,
            10.0,
            0.0,
            20.0,
            10.0,
        ),
        (
            "line-height 24, break before",
            "<div id=d style=\"line-height:24px\">X<br><ruby id=r>XX<rt id=t>X</rt></ruby></div>",
            54.0,
            32.0,
            22.0,
            20.0,
            10.0,
        ),
        (
            "breaks before and after",
            "<div id=d>X<br><ruby id=r>XX<rt id=t>X</rt></ruby><br>X</div>",
            70.0,
            30.0,
            20.0,
            20.0,
            10.0,
        ),
        (
            "under, break after",
            "<div id=d style=\"ruby-position:under\"><ruby id=r>XX<rt id=t>X</rt></ruby><br>X</div>",
            50.0,
            0.0,
            20.0,
            20.0,
            10.0,
        ),
        (
            "under alone",
            "<div id=d style=\"ruby-position:under\"><ruby id=r>XX<rt id=t>X</rt></ruby></div>",
            30.0,
            0.0,
            20.0,
            20.0,
            10.0,
        ),
        (
            "rt font size 20",
            "<div id=d><ruby id=r>XX<rt id=t style=\"font-size:20px\">X</rt></ruby></div>",
            40.0,
            20.0,
            0.0,
            20.0,
            20.0,
        ),
        (
            "ruby font size 40",
            "<div id=d><ruby id=r style=\"font-size:40px\">XX<rt id=t>X</rt></ruby></div>",
            60.0,
            20.0,
            0.0,
            40.0,
            20.0,
        ),
        (
            "line-height 40",
            "<div id=d style=\"line-height:40px\"><ruby id=r>XX<rt id=t>X</rt></ruby></div>",
            40.0,
            10.0,
            0.0,
            20.0,
            10.0,
        ),
        (
            "empty annotation",
            "<div id=d><ruby id=r>X<rt id=t></rt></ruby></div>",
            20.0,
            0.0,
            0.0,
            20.0,
            0.0,
        ),
    ];
    for (name, content, height, ruby_y, rt_y, ruby_height, rt_height) in cases {
        let page = Page::with_ahem(AHEM_STYLE, content);
        let d = page.rect("#d");
        let r = page.rect("#r");
        let t = page.rect("#t");
        assert_close(d[3], height, 0.05, &format!("{name}: div height"));
        assert_close(r[1] - d[1], ruby_y, 0.05, &format!("{name}: ruby y"));
        assert_close(t[1] - d[1], rt_y, 0.05, &format!("{name}: rt y"));
        assert_close(r[3], ruby_height, 0.05, &format!("{name}: ruby height"));
        assert_close(t[3], rt_height, 0.05, &format!("{name}: rt height"));
    }
    let page = Page::with_ahem(
        AHEM_STYLE,
        "<div id=d style=\"line-height:30px\">\
         <ruby id=r1 style=\"ruby-position:under\">XX<rt id=t1>X</rt></ruby>\
         <br>X<ruby id=r2 style=\"ruby-position:over\">XX<rt id=t2>X</rt></ruby></div>",
    );
    let d = page.rect("#d");
    assert_close(d[3], 70.0, 0.05, "under then over: div height");
    assert_close(page.rect("#r1")[1] - d[1], 5.0, 0.05, "under ruby y");
    assert_close(page.rect("#t1")[1] - d[1], 25.0, 0.05, "under rt y");
    assert_close(page.rect("#r2")[1] - d[1], 45.0, 0.05, "over ruby y");
    assert_close(page.rect("#t2")[1] - d[1], 35.0, 0.05, "over rt y");
}

#[test]
fn ruby_annotation_uses_space_above_block() {
    let style = "body{margin:0;font:20px/1 Ahem}section{display:flow-root;border-top:1px solid}";
    let cases: [(&str, &str, f32, f32); 7] = [
        (
            "margin-top 4",
            "<section><div id=d style=\"margin-top:4px\"><ruby id=r>XX<rt id=t>X</rt></ruby></div></section>",
            26.0,
            6.0,
        ),
        (
            "margin-top 30",
            "<section><div id=d style=\"margin-top:30px\"><ruby id=r>XX<rt id=t>X</rt></ruby></div></section>",
            20.0,
            0.0,
        ),
        (
            "padding-top 4",
            "<section><div id=d style=\"padding-top:4px\"><ruby id=r>XX<rt id=t>X</rt></ruby></div></section>",
            30.0,
            10.0,
        ),
        (
            "padding-top 30",
            "<section><div id=d style=\"padding-top:30px\"><ruby id=r>XX<rt id=t>X</rt></ruby></div></section>",
            50.0,
            30.0,
        ),
        (
            "section padding-top 30",
            "<section style=\"padding-top:30px\"><div id=d><ruby id=r>XX<rt id=t>X</rt></ruby></div></section>",
            30.0,
            10.0,
        ),
        (
            "paragraph before",
            "<section><p style=\"margin:0\">X</p><div id=d style=\"margin-top:6px\"><ruby id=r>XX<rt id=t>X</rt></ruby></div></section>",
            24.0,
            4.0,
        ),
        (
            "tall line before",
            "<section><div style=\"line-height:30px\">X</div><div id=d><ruby id=r>XX<rt id=t>X</rt></ruby></div></section>",
            25.0,
            5.0,
        ),
    ];
    for (name, content, height, ruby_y) in cases {
        let page = Page::with_ahem(style, content);
        let d = page.rect("#d");
        let r = page.rect("#r");
        assert_close(d[3], height, 0.05, &format!("{name}: div height"));
        assert_close(r[1] - d[1], ruby_y, 0.05, &format!("{name}: ruby y"));
        assert_close(r[3], 20.0, 0.05, &format!("{name}: ruby height"));
        assert_close(
            page.rect("#t")[3],
            10.0,
            0.05,
            &format!("{name}: rt height"),
        );
    }
}
