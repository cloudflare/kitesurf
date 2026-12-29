// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `::first-line` style on the first formatted line of a block container.

use crate::layout::geometry::bounding_rect_for_node;
use crate::DomHandle;

const BASE_CSS: &str = "\
body{margin:0;font:10px/10px monospace}\
.box{font:10px/10px monospace;width:100px;margin:0}\
div,p,section{margin:0;padding:0;font:10px/10px monospace}\
.ib{display:inline-block;vertical-align:top}";

struct Page {
    dom: DomHandle,
}

impl Page {
    fn new(css: &str, body: &str) -> Self {
        let html = format!("<!DOCTYPE html><style>{BASE_CSS}{css}</style>{body}");
        Self::raw(&html)
    }

    fn raw(html: &str) -> Self {
        let dom = DomHandle::new(html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        Self { dom }
    }

    fn id(&self, selector: &str) -> u32 {
        let id = self.dom.query_selector(selector).expect("valid selector");
        assert!(id > 0, "{selector} must exist");
        id as u32
    }

    fn rect(&self, selector: &str) -> [f32; 4] {
        let id = self.id(selector);
        let node = self.dom.resolve_node_id(id).expect("mapped node");
        let doc = self.dom.doc_for_test();
        let rect = bounding_rect_for_node(&doc.borrow(), node);
        [rect.x, rect.y, rect.width, rect.height]
    }

    fn inline_rect(&self, selector: &str) -> [f32; 4] {
        let id = self.id(selector);
        let (x, y, width, height) = self.dom.test_get_inline_aware_rect(id);
        [x, y, width, height]
    }

    fn relayout(&self) {
        self.dom.resolve_layout();
    }
}

fn near(got: f32, want: f32, what: &str) {
    assert!((got - want).abs() < 0.05, "{what}: got {got}, want {want}");
}

fn size(page: &Page, selector: &str, width: f32, height: f32) {
    let rect = page.rect(selector);
    near(rect[2], width, &format!("{selector} width"));
    near(rect[3], height, &format!("{selector} height"));
}

fn inline_width(page: &Page, selector: &str, width: f32) {
    near(
        page.inline_rect(selector)[2],
        width,
        &format!("{selector} width"),
    );
}

#[test]
fn no_rule_keeps_the_box_unchanged() {
    let page = Page::new(
        "",
        "<div id=c1 class=box><i class=ib style='width:20px;height:10px'></i></div>",
    );
    size(&page, "#c1", 100.0, 10.0);
}

#[test]
fn first_line_font_size_wraps_and_keeps_the_line_height() {
    let page = Page::new(
        ".c2::first-line{font-size:20px;line-height:10px}",
        "<div id=c2 class='box c2'>\
         <span id=c2a style='border-left:1em solid'><i class=ib style='width:40px;height:5px'></i></span>\
         <span id=c2b style='border-left:1em solid'><i class=ib style='width:40px;height:5px'></i></span>\
         </div>",
    );
    size(&page, "#c2", 100.0, 20.0);
    inline_width(&page, "#c2a", 60.0);
    inline_width(&page, "#c2b", 50.0);
    let a = page.inline_rect("#c2a");
    let b = page.inline_rect("#c2b");
    assert!(b[1] > a[1] + 1.0, "the second span must wrap: {a:?} {b:?}");
}

#[test]
fn first_line_line_height_applies_to_one_line() {
    let page = Page::new(
        ".c3::first-line{line-height:20px}",
        "<div id=c3 class='box c3'>A</div>",
    );
    size(&page, "#c3", 100.0, 20.0);
}

#[test]
fn first_line_font_size_is_inherited_by_inline_descendants() {
    let page = Page::new(
        ".e::first-line{font-size:20px}",
        "<div id=c4 class='box e'>\
         <span id=s1 style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         </div>",
    );
    size(&page, "#c4", 100.0, 10.0);
    inline_width(&page, "#s1", 25.0);
}

#[test]
fn inline_descendant_own_font_size_wins() {
    let page = Page::new(
        ".e::first-line{font-size:20px}",
        "<div id=c5 class='box e'>\
         <span id=s2 style='font-size:10px;border-left:1em solid'>\
         <i class=ib style='width:5px;height:5px'></i></span>\
         </div>",
    );
    inline_width(&page, "#s2", 15.0);
}

#[test]
fn first_line_font_size_wraps_before_a_forced_break() {
    let page = Page::new(
        ".e::first-line{font-size:20px}",
        "<div id=c6 class='box e'>\
         <i class=ib style='width:80px;height:5px'></i>\
         <span id=s3 style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         <br>\
         <span id=s3b style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         </div>",
    );
    size(&page, "#c6", 100.0, 30.0);
    inline_width(&page, "#s3", 15.0);
    inline_width(&page, "#s3b", 15.0);
}

#[test]
fn first_line_line_height_reaches_the_first_block_child() {
    let page = Page::new(
        ".g::first-line{line-height:20px}",
        "<div id=c7 class='box g'><p id=p1>AA</p><p id=p2>BB</p></div>",
    );
    size(&page, "#c7", 100.0, 30.0);
    size(&page, "#p1", 100.0, 20.0);
    size(&page, "#p2", 100.0, 10.0);
}

#[test]
fn first_line_line_height_does_not_reach_a_block_after_inline_content() {
    let page = Page::new(
        ".h::first-line{line-height:20px}",
        "<div id=c8 class='box h'>AA<p id=p3>BB</p></div>",
    );
    size(&page, "#c8", 100.0, 30.0);
    size(&page, "#p3", 100.0, 10.0);
}

#[test]
fn first_line_line_height_reaches_a_nested_first_block() {
    let page = Page::new(
        ".i::first-line{line-height:20px}",
        "<div id=c9 class='box i'><section><p id=p4>AA</p></section></div>",
    );
    size(&page, "#p4", 100.0, 20.0);
}

#[test]
fn first_line_applies_to_an_inline_block_host() {
    let page = Page::new(
        ".e::first-line{font-size:20px}",
        "<div id=c10 class='box e' style='display:inline-block'>\
         <span id=s4 style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         </div>",
    );
    size(&page, "#c10", 100.0, 10.0);
    inline_width(&page, "#s4", 25.0);
}

#[test]
fn first_line_ignores_box_properties_and_applies_font_size() {
    let page = Page::new(
        ".k::first-line{width:20px;display:block;padding-left:30px;text-align:center;margin-left:50px;font-size:20px}",
        "<div id=c11 class='box k'>\
         <span id=k1 style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         </div>",
    );
    let div = page.rect("#c11");
    near(div[0], 0.0, "c11 x");
    near(div[2], 100.0, "c11 width");
    near(div[3], 10.0, "c11 height");
    let span = page.inline_rect("#k1");
    near(span[0], 0.0, "k1 x");
    near(span[2], 25.0, "k1 width");
}

#[test]
fn first_line_letter_spacing_applies_to_inline_text() {
    let page = Page::new(
        ".l::first-line{letter-spacing:10px}",
        "<div id=c12 class='box l'><span id=l1>A</span></div>\
         <div id=c12c class=box><span id=l1c>A</span></div>",
    );
    let spaced = page.inline_rect("#l1")[2];
    let plain = page.inline_rect("#l1c")[2];
    near(spaced - plain, 10.0, "letter-spacing width delta");
}

#[test]
fn first_line_style_follows_a_width_change() {
    let page = Page::new(
        ".e::first-line{font-size:20px}",
        "<div id=c13 class='box e' style='width:100px'>\
         <i class=ib style='width:60px;height:5px'></i>\
         <span id=s5 style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         </div>",
    );
    size(&page, "#c13", 100.0, 10.0);
    let before = page.inline_rect("#s5");
    near(before[2], 25.0, "s5 width before");
    near(before[0], 60.0, "s5 x before");
    let div = page.id("#c13");
    assert!(page.dom.set_attribute(div, "style", "width:20px"));
    page.relayout();
    size(&page, "#c13", 20.0, 20.0);
    let after = page.inline_rect("#s5");
    near(after[2], 15.0, "s5 width after");
    near(after[0], 0.0, "s5 x after");
}

#[test]
fn inner_first_line_replaces_the_outer_font_size() {
    let page = Page::new(
        ".d1::first-line{font-size:20px}.p1::first-line{line-height:20px}",
        "<div id=c14 class='box d1'><p id=c14p class=p1>\
         <span id=c14s style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         </p></div>",
    );
    size(&page, "#c14p", 100.0, 20.0);
    inline_width(&page, "#c14s", 15.0);
}

#[test]
fn outer_first_line_reaches_a_block_without_its_own_rule() {
    let page = Page::new(
        ".d2::first-line{font-size:20px}",
        "<div id=c15 class='box d2'><p id=c15p>\
         <span id=c15s style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         </p></div>",
    );
    size(&page, "#c15p", 100.0, 10.0);
    inline_width(&page, "#c15s", 25.0);
}

#[test]
fn inner_first_line_letter_spacing_replaces_the_outer_font_size() {
    let page = Page::new(
        ".d3::first-line{font-size:20px}.p3::first-line{letter-spacing:10px}",
        "<div id=c16 class='box d3'><p id=c16p class=p3>\
         <span id=c16s style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         </p></div>",
    );
    size(&page, "#c16p", 100.0, 10.0);
    inline_width(&page, "#c16s", 15.0);
}

#[test]
fn first_line_does_not_style_atomic_inline_content() {
    let page = Page::new(
        ".e::first-line{font-size:20px}",
        "<div id=c17 class='box e'>\
         <span id=c17outer style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         <span id=ib style='display:inline-block'>\
         <span id=c17in style='border-left:1em solid'><i class=ib style='width:5px;height:5px'></i></span>\
         </span></div>",
    );
    inline_width(&page, "#c17outer", 25.0);
    inline_width(&page, "#ib", 15.0);
    inline_width(&page, "#c17in", 15.0);
}

#[test]
fn first_line_line_height_applies_to_first_line_and_nested_block() {
    let page = Page::raw(
        "<!DOCTYPE html><style>\
         body{margin:0;font:10px/10px monospace}\
         div,p{margin:0;padding:0}\
         .fl::first-line{line-height:30px}\
         </style>\
         <div id=a class=fl style='width:100px;font:10px/10px monospace'>AA<br>BB</div>\
         <div id=b class=fl style='width:100px;font:10px/10px monospace'>\
         <p id=p1 style='font:10px/10px monospace;margin:0'>AA</p>\
         <p id=p2 style='font:10px/10px monospace;margin:0'>BB</p></div>",
    );
    size(&page, "#a", 100.0, 40.0);
    size(&page, "#b", 100.0, 40.0);
    size(&page, "#p1", 100.0, 30.0);
    size(&page, "#p2", 100.0, 10.0);
}

#[test]
fn first_line_style_applies_after_display_changes_to_inline() {
    let page = Page::raw(
        "<!DOCTYPE html><style>\
         body{margin:0;font:20px serif}\
         .fl::first-line{font-family:monospace}\
         </style>\
         <div id=d class=fl style='font-family:serif'>X<span id=s style='display:none'>AS</span></div>\
         <span id=mono style='font-family:monospace'>AS</span>\
         <span id=serif style='font-family:serif'>AS</span>",
    );
    let span = page.id("#s");
    assert!(page.dom.set_attribute(span, "style", "display:inline"));
    page.relayout();
    let got = page.inline_rect("#s")[2];
    let mono = page.inline_rect("#mono")[2];
    let serif = page.inline_rect("#serif")[2];
    near(got, mono, "first-line span width matches monospace");
    assert!(
        (mono - serif).abs() > 0.5,
        "control: monospace and serif must differ ({mono} vs {serif})"
    );
}

/// An inline-block sizes to its text with the `::first-line` font, and a box without a rule does
/// not. Monospace glyphs are wider than serif ones, so the width names the font that sized it.
#[test]
fn first_line_font_sizes_an_inline_block_to_its_text() {
    let page = Page::new(
        ".w::first-line{font-family:monospace}",
        "<div id=w1 class=w style='display:inline-block;font:20px serif'>iiiiiiii</div>\
         <span id=wmono style='font:20px monospace'>iiiiiiii</span>\
         <div id=w2 style='display:inline-block;font:20px serif'>iiiiiiii</div>\
         <span id=wserif style='font:20px serif'>iiiiiiii</span>",
    );
    let mono = page.inline_rect("#wmono")[2];
    let serif = page.inline_rect("#wserif")[2];
    near(
        page.rect("#w1")[2],
        mono,
        "first-line font sizes the inline-block",
    );
    near(
        page.rect("#w2")[2],
        serif,
        "control: no rule keeps the box font",
    );
    assert!(
        (mono - serif).abs() > 0.5,
        "control: monospace and serif must differ ({mono} vs {serif})"
    );
}

/// Only the text before a forced break is drawn in the first-line font, but the box is as wide as
/// its longest line in that font, as in Chrome 159.
#[test]
fn first_line_font_sizes_the_lines_after_a_forced_break() {
    let page = Page::new(
        ".b::first-line{font-family:monospace}",
        "<div id=b1 class=b style='display:inline-block;font:20px serif'>\
         iiiiiiii<br><i id=btext style='font-style:normal'>iiiiiiiiii</i></div>\
         <span id=bmono style='font:20px monospace'>iiiiiiiiii</span>\
         <span id=bserif style='font:20px serif'>iiiiiiiiii</span>",
    );
    let mono = page.inline_rect("#bmono")[2];
    let serif = page.inline_rect("#bserif")[2];
    near(
        page.rect("#b1")[2],
        mono,
        "the box fits the longest line in the first-line font",
    );
    near(
        page.inline_rect("#btext")[2],
        serif,
        "the first-line font ends at the forced break",
    );
    assert!(
        serif < mono - 0.5,
        "control: serif glyphs must be narrower ({serif} vs {mono})"
    );
}

/// A forced break at the start leaves the first line empty, so the text after it keeps the box
/// font. The box is still as wide as that text in the first-line font, as in Chrome 159.
#[test]
fn first_line_font_does_not_reach_past_a_leading_forced_break() {
    let page = Page::new(
        ".l::first-line{font-family:monospace}",
        "<div id=l1 class=l style='display:inline-block;font:20px serif'><br><i id=t1 style='font-style:normal'>iiiiiiii</i></div>\
         <div id=l2 class=l style='display:inline-block;font:20px serif;white-space:pre'>\n<i id=t2 style='font-style:normal'>iiiiiiii</i></div>\
         <span id=lmono style='font:20px monospace'>iiiiiiii</span>\
         <span id=lserif style='font:20px serif'>iiiiiiii</span>",
    );
    let mono = page.inline_rect("#lmono")[2];
    let serif = page.inline_rect("#lserif")[2];
    near(page.inline_rect("#t1")[2], serif, "text after a <br>");
    near(page.inline_rect("#t2")[2], serif, "text after a newline");
    near(page.rect("#l1")[2], mono, "box with a leading <br>");
    near(page.rect("#l2")[2], mono, "box with a leading newline");
    assert!(
        serif < mono - 0.5,
        "control: eight serif glyphs must fit in eight monospace ones ({serif} vs {mono})"
    );
}

/// Min-content is the longest word in the first-line font, also when that word is not on the
/// first line, as in Chrome 159.
#[test]
fn first_line_font_sizes_every_word_of_min_content() {
    let page = Page::new(
        ".m::first-line{font-family:monospace}",
        "<div id=m1 class=m style='display:inline-block;width:min-content;font:20px serif'>\
         iiiiiiii iiiiiiiiiiii</div>\
         <div id=m2 style='display:inline-block;width:min-content;font:20px serif'>\
         iiiiiiii iiiiiiiiiiii</div>\
         <span id=mmono style='font:20px monospace'>iiiiiiiiiiii</span>\
         <span id=mserif style='font:20px serif'>iiiiiiiiiiii</span>",
    );
    let mono = page.inline_rect("#mmono")[2];
    let serif = page.inline_rect("#mserif")[2];
    near(
        page.rect("#m1")[2],
        mono,
        "min-content sizes the longest word in the first-line font",
    );
    near(
        page.rect("#m2")[2],
        serif,
        "control: no rule keeps the box font",
    );
    assert!(
        serif < mono - 0.5,
        "control: serif glyphs must be narrower ({serif} vs {mono})"
    );
}

/// The measuring pass over the first line must not multiply with nesting or with span count.
#[test]
fn first_line_layout_time_is_bounded() {
    let style = "<!DOCTYPE html><style>div::first-line{font-size:20px}\
                 div{display:inline-block}</style>";
    let time = |body: String| {
        let dom = DomHandle::new(&format!("{style}{body}"), "https://test.example/");
        dom.set_viewport(800, 600);
        let start = std::time::Instant::now();
        dom.resolve_layout();
        start.elapsed().as_secs_f64()
    };
    let nested = |depth: usize| time("<div>a ".repeat(depth) + &"</div>".repeat(depth));
    let spans = |count: usize| time(format!("<div>{}</div>", "<span>ab </span>".repeat(count)));
    let deep = |depth: usize| {
        time(format!(
            "<div>{}x{}</div>",
            "<i>".repeat(depth),
            "</i>".repeat(depth)
        ))
    };
    for (name, times) in [
        ("nested", [nested(6), nested(12), nested(18)]),
        ("spans", [spans(1000), spans(2000), spans(8000)]),
        ("deep", [deep(100), deep(400), deep(1000)]),
    ] {
        eprintln!("{name}: {times:?}");
        assert!(times[2] < 10.0, "{name}: {times:?}");
    }
}
