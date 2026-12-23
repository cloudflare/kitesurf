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

    fn text_range_rects(&self, selector: &str, start: usize, end: usize) -> Vec<[f32; 4]> {
        let ids = self
            .dom
            .query_selector_all(selector)
            .expect("valid selector");
        assert_eq!(ids.len(), 1, "{selector} must match once");
        let el = self
            .dom
            .resolve_node_id(ids[0] as u32)
            .expect("live element");
        let doc = self.dom.doc_for_test();
        let mut doc = doc.borrow_mut();
        let text = doc
            .children(el)
            .into_iter()
            .find(|&node| {
                doc.links(node)
                    .is_some_and(|links| links.kind == wave_dom::NodeKind::Text)
            })
            .expect("text child");
        crate::layout::client_rects::range_rects(&mut doc, (text, start), (text, end))
            .into_iter()
            .map(|rect| [rect.x, rect.y, rect.width, rect.height])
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
    assert_close(d[3], 20.0, 0.05, "div height");
}

#[test]
fn case_8_ruby_position_under() {
    let page = Page::new(
        "<div id=d style=\"line-height:20px;ruby-position:under\"><ruby id=r>base<rt id=t>text</rt></ruby></div>",
    );
    let d = page.rect("#d");
    let r = page.rect("#r");
    let t = page.rect("#t");
    assert_close(d[3], 29.0, 0.05, "div height");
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
    for (line_height, height) in [(10.0, 21.0), (20.0, 26.0), (30.0, 31.0)] {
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
    assert_close(d[3], 20.0, 0.02, "div height");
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
    // The second annotation of the second ruby has an empty base of its own.
    assert_eq!(page.display_count(DisplayMode::RubyBaseContainer), 3);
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
    assert_close(page.rect("#r7")[2], 800.0, 1.0, "block ruby width");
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
    assert_close(d[3], 16.0, 0.05, "the line keeps its line height");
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
         <rt id=fl style=\"float:left\"><span style=\"display:inline-block;width:20px;height:9px\"></span></rt></ruby></div>",
    );
    let r = page.rect("#r");
    assert_close(r[2], 60.0, 0.05, "only the float rt stands beside the base");
    assert_close(page.rect("#fl")[0], 40.0, 0.05, "float rt follows the base");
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

#[test]
fn ruby_annotations_of_one_level_share_a_bottom_edge() {
    let page = Page::with_ahem(
        "body{margin:0;font:20px/20px Ahem}",
        "<div id=d><ruby id=r><rb id=c style=\"font-size:32px\">X</rb>\
         <rt id=a>x</rt><rt id=b>x</rt></ruby></div>",
    );
    let a = page.rect("#a");
    let b = page.rect("#b");
    let c = page.rect("#c");
    assert_close(a[1], b[1], 0.05, "annotation tops match");
    assert!(a[1] < c[1], "annotation {a:?} sits above base {c:?}");
}

#[test]
fn ruby_empty_base_has_the_font_em_box_height() {
    let page = Page::with_ahem(
        "body{margin:0;font:50px/3 Ahem}",
        "X<ruby><rbc><rb id=b><span style=\"position:absolute\">X</span></rb></rbc></ruby>",
    );
    assert_close(page.rect("#b")[3], 50.0, 0.05, "empty base height");
}

#[test]
fn ruby_line_includes_the_base_inline_box() {
    let page = Page::with_ahem(
        "body{margin:0}",
        "<div id=d style=\"line-height:16px;font-family:Ahem\"><ruby style=\"font-size:16px\">\
         <rb id=b style=\"font-size:32px\">X</rb></ruby></div>",
    );
    assert_close(page.rect("#d")[3], 21.0, 0.6, "line height");
    assert_close(page.rect("#b")[3], 32.0, 0.05, "base height");
}

#[test]
fn ruby_align_space_between_justifies_the_base() {
    let page = Page::with_ahem(
        "body{margin:0;font:16px/16px Ahem}",
        "<div id=d><ruby id=r style=\"ruby-align:space-between\">X X X\
         <rt id=t><div style=\"width:160px;height:16px\"></div></rt></ruby></div>",
    );
    let first = page.text_range_rects("#r", 0, 1);
    let second = page.text_range_rects("#r", 2, 3);
    let third = page.text_range_rects("#r", 4, 5);
    assert_eq!(first.len(), 1, "first glyph rect");
    assert_eq!(second.len(), 1, "second glyph rect");
    assert_eq!(third.len(), 1, "third glyph rect");
    assert_close(first[0][0], 0.0, 0.05, "first X");
    assert_close(second[0][0], 72.0, 0.05, "second X");
    assert_close(third[0][0], 144.0, 0.05, "third X");
}

#[test]
fn ruby_tab_in_base_uses_the_line_origin() {
    let page = Page::with_ahem(
        "body{margin:0;font:25px/1 Ahem;white-space:pre;tab-size:100px}",
        "<div id=d>X<ruby id=r>&#9;Y<rt>z</rt></ruby></div>",
    );
    assert_close(page.rect("#r")[2], 100.0, 0.05, "ruby width");
}

#[test]
fn ruby_br_child_is_a_space() {
    let page = Page::with_ahem(
        "body{margin:0;font:16px/20px Ahem}",
        "<div style=\"width:max-content\"><ruby id=r1>a<br>b</ruby></div>\
         <div style=\"width:max-content\"><ruby id=r2>a b</ruby></div>",
    );
    assert_close(
        page.rect("#r1")[2],
        page.rect("#r2")[2],
        0.05,
        "br ruby width matches space ruby width",
    );
}

/// Compare the horizontal position and width of each element with the browser's.
fn assert_columns(page: &Page, expected: &[(&str, f32, f32)]) {
    for &(selector, x, width) in expected {
        let rect = page.rect(selector);
        assert_close(rect[0], x, 0.05, &format!("{selector} x"));
        assert_close(rect[2], width, 0.05, &format!("{selector} width"));
    }
}

#[test]
fn annotation_with_an_empty_box_keeps_its_font_box() {
    let page = Page::with_ahem(
        "body{margin:0;font:16px/3 Ahem}ruby{line-height:0}section{display:flow-root}",
        "<section id=a><ruby id=r><rb>X X X</rb><rt id=t><div></div></rt></ruby></section>\
         <section id=b><ruby><rb>X X X</rb><rt id=u></rt></ruby></section>",
    );
    assert_close(page.rect("#a")[3], 48.0, 0.05, "line does not grow");
    assert_close(page.rect("#r")[1], 16.0, 0.05, "ruby y");
    assert_close(page.rect("#t")[1], 10.0, 0.05, "annotation y");
    assert_close(page.rect("#t")[3], 8.0, 0.05, "annotation height");
    assert_close(page.rect("#u")[3], 0.0, 0.05, "empty annotation height");
}

#[test]
fn annotation_over_an_empty_base_stands_clear_of_the_line() {
    let page = Page::with_ahem(
        "body{margin:0;font:16px/3 Ahem}ruby{line-height:0}rt{font-size:100%}rb{font-size:0}section{display:flow-root}",
        "<section id=a><ruby id=r><rb id=b><div style=\"width:160px\"></div></rb><rt id=t>X X X</rt></ruby></section>\
         <section id=c><ruby><rb style=\"font-size:16px\">a</rb><rt>X X X</rt></ruby></section>",
    );
    assert_close(
        page.rect("#a")[3],
        64.0,
        0.05,
        "line grows by the annotation",
    );
    let boxes = [
        ("#r", [0.0, 32.0, 160.0, 16.0]),
        ("#b", [0.0, 45.0, 160.0, 0.0]),
        ("#t", [0.0, 0.0, 160.0, 16.0]),
    ];
    for (selector, expected) in boxes {
        for (actual, expected) in page.rect(selector).into_iter().zip(expected) {
            assert_close(actual, expected, 0.05, selector);
        }
    }
    assert_close(page.rect("#c")[3], 48.0, 0.05, "line with a base");
}

#[test]
fn empty_base_is_as_tall_as_its_font() {
    for (name, ruby, base, content, x, width) in [
        (
            "line-height 3",
            "line-height:3",
            "",
            "<div></div>",
            0.0,
            16.0,
        ),
        (
            "line-height 0",
            "line-height:0",
            "",
            "<div></div>",
            0.0,
            16.0,
        ),
        (
            "tall base",
            "line-height:0",
            "line-height:3",
            "<div></div>",
            0.0,
            16.0,
        ),
        ("no content", "line-height:0", "", "", 8.0, 0.0),
    ] {
        let page = Page::with_ahem(
            "body{margin:0;font:16px/3 Ahem}rt{font-size:16px}section{display:flow-root}",
            &format!(
                "<section id=a><ruby style=\"{ruby}\"><rb id=b style=\"{base}\">{content}</rb>\
                 <rt>X</rt></ruby></section>"
            ),
        );
        assert_close(
            page.rect("#a")[3],
            64.0,
            0.05,
            &format!("{name}: line height"),
        );
        let b = page.rect("#b");
        assert_close(b[1], 32.0, 0.05, &format!("{name}: base y"));
        assert_close(b[3], 16.0, 0.05, &format!("{name}: base height"));
        assert_close(b[0], x, 0.05, &format!("{name}: base x"));
        assert_close(b[2], width, 0.05, &format!("{name}: base width"));
    }
}

#[test]
fn base_loses_its_last_space_where_the_line_wraps() {
    let page = Page::with_ahem(
        "body{margin:0}p{font:20px/1 Ahem;width:240px;margin:0}",
        "<p>nihongo | <ruby id=a>n <rt>n</rt></ruby><ruby id=b>hon<rt>hon</rt></ruby>\
         <ruby id=c>go <rt>go</rt></ruby>|</p>\
         <p>aaaa <ruby id=d>a <rt>x</rt></ruby><ruby id=e>bbbb<rt>y</rt></ruby></p>",
    );
    let expected = [
        ("#a", 200.0, 20.0),
        ("#b", 0.0, 60.0),
        ("#c", 60.0, 60.0),
        ("#d", 100.0, 40.0),
        ("#e", 140.0, 80.0),
    ];
    assert_columns(&page, &expected);
}

const BOXES_STYLE: &str = "body{margin:0;font:16px/20px monospace}div{width:200px}i{display:inline-block;width:20px;height:10px}i.s{width:8px;height:5px}";

#[test]
fn justified_line_spreads_the_bases() {
    let page = Page::with_style(
        BOXES_STYLE,
        "<div style=\"text-align-last:justify\"><ruby id=a><i></i> <i id=a2></i><rt id=at><i class=s></i></rt></ruby></div>\
         <div style=\"text-align-last:justify\"><i></i> <ruby id=b><i id=b1></i> <i id=b2></i><rt><i class=s></i></rt></ruby> <i id=b3></i></div>\
         <div style=\"text-align-last:justify\"><ruby id=c><i></i><rt id=ct><i class=s></i></rt> <i id=c2></i><rt id=cu><i class=s></i></rt></ruby></div>\
         <div style=\"text-align:right\"><ruby id=d><i></i><i></i><rt><i id=d2 class=s></i></rt></ruby></div>",
    );
    let expected = [
        ("#a", 0.0, 200.0),
        ("#a2", 180.0, 20.0),
        ("#at", 0.0, 200.0),
        ("#b", 60.0, 80.0),
        ("#b1", 60.0, 20.0),
        ("#b2", 120.0, 20.0),
        ("#b3", 180.0, 20.0),
        ("#c", 0.0, 200.0),
        ("#ct", 0.0, 20.0),
        ("#c2", 180.0, 20.0),
        ("#cu", 20.0, 180.0),
        ("#d", 160.0, 40.0),
        ("#d2", 176.0, 8.0),
    ];
    assert_columns(&page, &expected);
}

#[test]
fn annotation_container_is_ordinary_inline_content() {
    let page = Page::with_style(
        BOXES_STYLE,
        "<div><ruby id=a><rb id=a1><i></i></rb><rb id=a2><i></i></rb><rtc id=ac><rt id=at><i class=s></i></rt><rt id=au><i class=s></i></rt></rtc></ruby></div>\
         <div><ruby id=d><rb><i></i></rb><rt id=dt><i class=s></i></rt><rtc id=dc><rt id=du><i class=s></i></rt></rtc></ruby></div>\
         <div><ruby id=e><rb><i></i></rb><rtc id=ec><i class=s></i></rtc><rt id=et><i class=s></i></rt></ruby></div>",
    );
    let expected = [
        ("#a", 0.0, 56.0),
        ("#a2", 20.0, 20.0),
        ("#ac", 40.0, 16.0),
        ("#at", 40.0, 8.0),
        ("#au", 48.0, 8.0),
        ("#d", 0.0, 28.0),
        ("#dt", 0.0, 20.0),
        ("#dc", 20.0, 8.0),
        ("#du", 20.0, 8.0),
        ("#e", 0.0, 28.0),
        ("#ec", 20.0, 8.0),
        ("#et", 0.0, 28.0),
    ];
    assert_columns(&page, &expected);
    assert_close(
        page.rect("#at")[1],
        page.rect("#a1")[1],
        0.05,
        "rt in an rtc is on the line",
    );
}

#[test]
fn floats_in_a_ruby_stay_in_its_line() {
    let page = Page::with_style(
        BOXES_STYLE,
        "<style>b{float:left;width:10px;height:10px}</style>\
         <div><ruby id=a><i></i><b id=af></b><i id=a2></i><rt><i class=s></i></rt></ruby></div>\
         <div><ruby id=b><i></i><rt><b id=bf></b><i class=s></i></rt></ruby></div>\
         <div><i></i><ruby id=d><i></i><rt id=dt style=\"float:left;width:30px;height:5px\"></rt></ruby><i id=d2></i></div>\
         <div><i id=g></i><span><i></i><b id=gf></b></span></div>",
    );
    let expected = [
        ("#a", 0.0, 50.0),
        ("#af", 20.0, 10.0),
        ("#a2", 30.0, 20.0),
        ("#b", 0.0, 20.0),
        ("#bf", 1.0, 10.0),
        ("#d", 20.0, 50.0),
        ("#dt", 40.0, 30.0),
        ("#d2", 70.0, 20.0),
        ("#gf", 0.0, 10.0),
        ("#g", 10.0, 20.0),
    ];
    assert_columns(&page, &expected);
}

const RUBY_FONT_STYLE: &str =
    "body{margin:0;font:20px/20px monospace}rt{font:10px/10px monospace}div{margin:0}";

#[test]
fn vertical_annotations_do_not_use_the_space_before_the_block() {
    let p = "<p id=p style=\"margin:0;writing-mode:vertical-rl;width:fit-content\"><ruby>X<rt>x</rt></ruby></p>";
    let after = Page::with_style(
        RUBY_FONT_STYLE,
        &format!("<div style=\"height:40px\"></div>{p}"),
    );
    let alone = Page::with_style(RUBY_FONT_STYLE, p);
    assert_close(
        after.rect("#p")[2],
        alone.rect("#p")[2],
        0.05,
        "paragraph width",
    );
}

#[test]
fn space_between_widens_the_spaces() {
    let page = Page::with_style(
        RUBY_FONT_STYLE,
        "<ruby id=r style=\"ruby-align:space-between\">X X X\
         <rt><i style=\"display:inline-block;width:160px;height:5px\"></i></rt></ruby>",
    );
    assert_close(page.rect("#r")[2], 160.0, 0.6, "ruby width");
}

#[test]
fn annotations_in_columns_make_their_line_taller() {
    let page = Page::with_style(
        RUBY_FONT_STYLE,
        "<div style=\"columns:2;width:400px\">\
         <p style=\"margin:0;line-height:24px\">a</p>\
         <p class=k style=\"margin:0;line-height:24px\"><ruby>b<rt>x</rt></ruby></p>\
         <p style=\"margin:0;line-height:24px\">c</p>\
         <p style=\"margin:0;line-height:24px\">d</p></div>",
    );
    let k = page.rect(".k");
    assert!(
        k[3] > 24.0,
        ".k height {} is taller than the 24px line",
        k[3]
    );
}

#[test]
fn a_right_to_left_base_is_centred_under_its_annotation() {
    let page = Page::new(
        "<div style=\"width:200px;text-align:center\"><ruby id=a><i id=a1 style=\"display:inline-block;width:20px;height:10px\"></i>\
         <rt id=at><i style=\"display:inline-block;width:80px;height:5px\"></i></rt></ruby></div>\
         <div dir=rtl style=\"width:200px\"><ruby id=e><i id=e1 style=\"display:inline-block;width:20px;height:10px\"></i>\
         <rt id=et><i style=\"display:inline-block;width:80px;height:5px\"></i></rt></ruby></div>",
    );
    assert_close(page.rect("#a")[0], 60.0, 0.05, "left-to-right ruby x");
    assert_close(page.rect("#a1")[0], 90.0, 0.05, "left-to-right base x");
    assert_close(page.rect("#e")[0], 120.0, 0.05, "right-to-left ruby x");
    assert_close(page.rect("#e1")[0], 150.0, 0.05, "right-to-left base x");
}

#[test]
fn deep_blocks_inside_ruby_are_inline_level() {
    let page = Page::with_style(
        BASE_STYLE,
        "<div id=d1 style=\"width:200px\"><ruby id=r1><rb><span><b>\
         <div id=block style=\"display:block;width:20px;height:10px\"></div>\
         <div id=flex style=\"display:flex;width:30px;height:10px\"></div>\
         <div id=table style=\"display:table;width:40px;height:10px\"></div>\
         <li id=list style=\"display:inline flow list-item;list-style-type:none\"><i id=li style=\"display:inline-block;width:50px;height:10px\"></i></li>\
         </b></span></rb></ruby></div>\
         <div id=d2 style=\"width:200px\"><ruby id=r2><rb>base</rb><rt id=t><span><b>\
         <div id=rtblock style=\"display:block;width:20px;height:10px\"></div>\
         <div id=rtflex style=\"display:flex;width:30px;height:10px\"></div>\
         </b></span></rt></ruby></div>\
         <div id=d3 style=\"width:200px\"><rt id=t3 style=\"display:ruby-text\"><span>\
         <div id=a3 style=\"display:block;width:20px;height:10px\"></div>\
         <div id=b3 style=\"display:block;width:20px;height:10px\"></div>\
         </span></rt></div>",
    );
    assert_close(page.rect("#r1")[2], 140.0, 0.05, "base ruby width");
    for (id, x, width) in [
        ("#block", 0.0, 20.0),
        ("#flex", 20.0, 30.0),
        ("#table", 50.0, 40.0),
        ("#li", 90.0, 50.0),
    ] {
        let rect = page.rect(id);
        assert_close(rect[0], x, 0.05, &format!("{id} x"));
        assert_close(rect[2], width, 0.05, &format!("{id} width"));
        assert_close(rect[1], 6.0, 0.05, &format!("{id} y"));
    }
    let list = page.rect("#list");
    assert_close(list[0], 90.0, 0.05, "list x");
    assert_close(list[2], 50.0, 0.05, "list width");
    let rtblock = page.rect("#rtblock");
    let rtflex = page.rect("#rtflex");
    assert_close(rtblock[0], 0.0, 0.05, "annotation block x");
    assert_close(rtflex[0], 20.0, 0.05, "annotation flex x");
    assert_close(rtblock[1], rtflex[1], 0.05, "annotation boxes share a line");
    let a3 = page.rect("#a3");
    let b3 = page.rect("#b3");
    assert_close(a3[0], 0.0, 0.05, "standalone annotation first x");
    assert_close(b3[0], 20.0, 0.05, "standalone annotation second x");
    assert_close(
        a3[1],
        b3[1],
        0.05,
        "standalone annotation boxes share a line",
    );
}

#[test]
fn an_annotation_leaves_at_most_its_font_size_beside_it() {
    let style =
        "body{margin:0;font:20px/60px serif}i,b{display:inline-block;height:10px;width:20px}";
    let page = Page::with_style(
        style,
        "<div><ruby><i style='width:200px'></i><rt style='font-size:10px'><b id=a></b> <b id=b></b></rt></ruby></div>\
         <div><ruby><i style='width:200px'></i><rt style='font-size:10px'><b id=c></b><b id=d></b></rt></ruby></div>",
    );
    for (id, x) in [("#a", 10.0), ("#b", 170.0), ("#c", 80.0), ("#d", 100.0)] {
        assert_close(page.rect(id)[0], x, 0.05, &format!("{id} x"));
    }
}

#[test]
fn a_space_between_boxes_counts_as_text_of_the_base() {
    let style = "body{margin:0;font:20px/60px Ahem}i,b{display:inline-block;height:4px;width:20px}
        div{display:flow-root}";
    let note = "<rt><b></b></rt>";
    let page = Page::with_ahem(
        style,
        &format!(
            "<div><ruby><i></i> <i></i><rt id=a><b></b></rt></ruby></div>\
             <div><ruby><i></i>X<i></i><rt id=b><b></b></rt></ruby></div>\
             <div><ruby><i></i> <rt id=c><b></b></rt></ruby></div><div><ruby><i></i>{note}</ruby></div>"
        ),
    );
    let (kept, text, collapsed) = (page.rect("#a")[1], page.rect("#b")[1], page.rect("#c")[1]);
    assert_close(text - kept, 60.0, 0.05, "a kept space is as high as text");
    assert_close(
        collapsed - text,
        72.0,
        0.05,
        "a collapsed space has no height",
    );
}

#[test]
fn an_annotation_uses_the_borders_and_margins_of_the_line_above() {
    let style = "body{margin:0;font:20px/20px Ahem}div{display:flow-root}
        rt{font-size:50px;line-height:50px}i{display:inline-block;width:20px}";
    let cases = [
        ("<i style='border-bottom:10px solid'>x</i>", 90.0),
        ("<i style='margin-bottom:10px'>x</i>", 90.0),
        (
            "<i style='border:3px solid;margin:4px 0;padding:5px 0'>x</i>",
            100.0,
        ),
        ("<i style='padding-bottom:10px'>x</i>", 100.0),
        ("<i style='height:20px;margin-bottom:10px'></i>", 100.0),
        ("<i style='height:30px;vertical-align:middle'></i>", 100.0),
        ("<i style='height:30px;vertical-align:bottom'></i>", 100.0),
    ];
    for (above, height) in cases {
        let page = Page::with_ahem(
            style,
            &format!("<div id=a>{above}<br><ruby>a<rt>b</rt></ruby></div>"),
        );
        assert_close(page.rect("#a")[3], height, 0.05, above);
    }
}

#[test]
fn an_abspos_box_follows_the_content_of_its_base() {
    let style =
        "body{margin:0;font:20px/60px serif}i,b{display:inline-block;height:10px;width:20px}
        .w{width:100px}u{position:absolute;width:10px;height:10px}div{display:flow-root}";
    let note = "<rt><b class=w></b></rt>";
    let page = Page::with_style(
        style,
        &format!(
            "<div><i></i><ruby><u id=a></u>{note}</ruby></div>\
             <div><i></i><ruby><i></i><u id=b></u>{note}</ruby></div>\
             <div><i></i><ruby><u id=c></u><i></i>{note}</ruby></div>"
        ),
    );
    for (id, x) in [("#a", 70.0), ("#b", 120.0), ("#c", 20.0)] {
        assert_close(page.rect(id)[0], x, 0.05, &format!("{id} x"));
    }
}

#[test]
fn a_nested_column_is_spread_with_the_base_around_it() {
    let style =
        "body{margin:0;font:20px/60px serif}i,b{display:inline-block;height:10px;width:20px}
        rt>b{width:16px}rt>b.w{width:100px}";
    let note = "<rt><b class=w></b></rt>";
    let page = Page::with_style(
        style,
        &format!(
            "<div><ruby><ruby id=an><i id=a1></i><rt id=at><b></b></rt></ruby><i id=a2></i>{note}</ruby></div>\
             <div><ruby><i id=b1></i>a b<i id=b2></i>{note}</ruby></div>\
             <div><ruby style='ruby-align:space-between'><i id=c1></i><i id=c2></i>{note}</ruby></div>"
        ),
    );
    for (id, x, width) in [
        ("#an", 0.0, 50.0),
        ("#a1", 30.0, 20.0),
        ("#at", 0.0, 20.0),
        ("#a2", 50.0, 20.0),
        ("#c1", 30.0, 20.0),
        ("#c2", 50.0, 20.0),
    ] {
        let rect = page.rect(id);
        assert_close(rect[0], x, 0.05, &format!("{id} x"));
        assert_close(rect[2], width, 0.05, &format!("{id} width"));
    }
    let (start, end) = (page.rect("#b1")[0], 100.0 - page.rect("#b2")[0] - 20.0);
    assert_close(start, end, 0.05, "space beside a base with one gap");
}

#[test]
fn annotations_use_the_padding_and_the_next_line() {
    let style = "body{margin:0;font:10px/60px Ahem}.c{display:flow-root}ruby{ruby-position:under}
        i,b{display:inline-block;width:20px;height:20px}rt>b{height:50px}";
    let ruby = "<ruby><i></i><rt><b></b></rt></ruby>";
    let page = Page::with_ahem(
        style,
        &format!(
            "<div class=c id=a>{ruby}<br><i id=a1></i></div>\
             <div class=c id=b>{ruby}<br>X<i id=b1 style='height:0'></i></div>\
             <div class=c id=p style='padding-bottom:5px'>{ruby}</div>"
        ),
    );
    for (id, y, height) in [
        ("#a", 0.0, 130.0),
        ("#a1", 83.0, 20.0),
        ("#b", 130.0, 120.0),
        ("#b1", 223.0, 0.0),
        ("#p", 250.0, 83.0),
    ] {
        let rect = page.rect(id);
        assert_close(rect[1], y, 0.05, &format!("{id} y"));
        assert_close(rect[3], height, 0.05, &format!("{id} height"));
    }
}

#[test]
fn lines_do_not_break_after_the_white_space_that_ends_a_ruby() {
    let page = Page::with_style(
        "body{margin:0;font:20px/20px monospace}rt{font:10px/10px monospace}div{width:40px}",
        "<div><ruby id=r1>a<rt>x</rt> </ruby> <span id=s1>word</span></div>\
         <div><ruby id=r2>a<rt>x</rt></ruby> <span id=s2>word</span></div>\
         <div><ruby id=r3>a<rt>x</rt>b </ruby><span id=s3>word</span></div>\
         <div><ruby id=r4>aaaa<rt id=t4>x</rt><rt id=t5>yyy</rt></ruby></div>",
    );
    let top = |id: &str| page.rect(id)[1];
    assert_close(
        top("#s1"),
        top("#r1"),
        0.5,
        "white space alone at the end of the ruby",
    );
    assert!(
        top("#s2") > top("#r2") + 10.0,
        "a space after the ruby is a break"
    );
    assert!(
        top("#s3") > top("#r3") + 10.0,
        "so is one after visible text in the ruby"
    );
    assert_close(
        top("#t5"),
        top("#t4"),
        0.5,
        "an empty base after a letter stays beside it",
    );
}

#[test]
fn end_edge_of_a_ruby_does_not_wrap_its_content() {
    let boxes = "<i></i><i></i><i></i>";
    let page = Page::with_style(
        "body{margin:0;font:10px/10px monospace}div{width:60px}ruby,span{padding-right:40px}\
         i{display:inline-block;width:20px;height:10px}",
        &format!(
            "<div id=a><ruby id=r>{boxes}</ruby></div><div id=b><span id=s>{boxes}</span></div>\
             <div id=c><b style=\"padding-right:9px\"><ruby id=n>{boxes}</ruby></b></div>"
        ),
    );
    let one_line = page.rect("#a")[3];
    assert_close(
        page.rect("#r")[2],
        100.0,
        0.05,
        "the ruby overflows the line",
    );
    assert_close(
        page.rect("#c")[3],
        one_line,
        0.05,
        "so does a box that ends with it",
    );
    assert!(
        page.rect("#b")[3] > one_line * 1.5,
        "the end edge of any other box still wraps: {:?}",
        page.rect("#b")
    );
}

#[test]
fn first_line_moves_annotations_under_the_base() {
    let style = "body{margin:0;font:20px/20px monospace}rt{font:10px/10px monospace}div::first-line{ruby-position:under}";
    let page = Page::with_style(
        style,
        "<div>a <ruby>b<rt>x</rt></ruby><br>c <ruby>d<rt>y</rt></ruby></div>",
    );
    let rubies = page.rects("ruby");
    let notes = page.rects("rt");
    assert_eq!(rubies.len(), 2, "two rubies");
    assert_eq!(notes.len(), 2, "two annotations");
    assert!(
        notes[0][1] > rubies[0][1],
        "first annotation {:?} below ruby top {:?}",
        notes[0],
        rubies[0]
    );
    assert!(
        notes[1][1] < rubies[1][1],
        "second annotation {:?} above ruby top {:?}",
        notes[1],
        rubies[1]
    );
}
