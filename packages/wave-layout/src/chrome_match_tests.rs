// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Small pages whose sizes and places were read in Chrome.

use crate::box_builder::TREE_BUILDS;
use crate::fc::LAID_OUT;
use crate::geometry::PhysicalRect;
use crate::LayoutEngine;
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(css: &str, body: &str) -> Self {
        let html = format!("<!doctype html><style>body{{margin:0}}{css}</style>{body}");
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut engine = LayoutEngine::new();
        let _ = engine.layout_document(&doc, &mut text);
        Self { doc, text, engine }
    }

    fn node(&self, selector: &str) -> NodeId {
        let found = self.doc.query_selector(self.doc.root(), selector);
        found.expect("selector").expect("element")
    }

    fn rect(&self, selector: &str) -> Option<PhysicalRect> {
        let tree = self.engine.fragments();
        let id = *tree.fragments_for_node(self.node(selector)).first()?;
        tree.get(id).map(|fragment| fragment.border_rect)
    }

    /// The height of an element after one read of it, which lays out the skipped boxes around it.
    fn read_height(&mut self, selector: &str) -> Option<f32> {
        let node = self.node(selector);
        let (doc, text) = (&mut self.doc, &mut self.text);
        self.engine
            .ensure_skipped_descendant_laid_out(doc, text, node);
        self.rect(selector).map(|rect| rect.height)
    }

    /// Run the incremental layout that the next geometry read runs.
    fn lay_out_again(&mut self) {
        let Self { doc, text, engine } = self;
        let _ = engine.layout_document_incremental(doc, text);
    }

    /// Replace the content of `selector` after a layout, as a page script does.
    fn set_content(&mut self, selector: &str, html: &str) {
        let node = self.node(selector);
        self.doc.set_inner_html(node, html);
        self.doc.resolve_styles();
        self.lay_out_again();
    }
}

/// The markup of `depth` nested divs around a leaf, with the outer one named `#outer-{name}`.
fn nested_divs(name: &str, depth: usize, style: &str, text: &str) -> String {
    let mut html = format!("<div id='outer-{name}'>");
    for _ in 1..depth {
        html.push_str("<div>");
    }
    html.push_str(&format!("<div style='{style}'>{text}</div>"));
    for _ in 0..depth {
        html.push_str("</div>");
    }
    html
}

const SKIP: &str = "section{content-visibility:auto;contain-intrinsic-size:0 100px;\
    position:absolute;top:2000px;width:300px}#leaf{height:70px}";

#[test]
fn one_read_opens_every_skipped_box_around_an_element() {
    for depth in [1, 2, 3, 6] {
        let (open, close) = ("<section>".repeat(depth), "</section>".repeat(depth));
        let mut page = Page::new(SKIP, &format!("{open}<div id=leaf></div>{close}"));
        assert_eq!(page.read_height("#leaf"), Some(70.0), "{depth} boxes");
    }
}

/// The left edge, width and height of each piece of `.x` in columns of this height.
fn pieces_in_columns(height: &str, body: &str) -> Vec<(f32, f32, f32)> {
    let css = format!(
        "#c{{columns:2;column-gap:0;width:80px;column-fill:auto;height:{height}}}\
         .tall{{height:3000px;contain:size}}"
    );
    let page = Page::new(&css, &format!("<div id=c>{body}</div>"));
    let rects = page.engine.client_rects(page.node(".x"));
    rects.iter().map(|r| (r.x, r.width, r.height)).collect()
}

#[test]
fn a_column_is_at_least_a_pixel_high() {
    let pieces = |range: std::ops::Range<u8>| -> Vec<_> {
        range.map(|at| (f32::from(at) * 40.0, 40.0, 1.0)).collect()
    };
    for height in ["0px", "0.001px", "0.5px", "1px"] {
        let split = pieces_in_columns(height, "<div class=x style='height:6px'></div>");
        assert_eq!(split, pieces(0..6), "{height}");
        let after = "<div class=tall></div><div class=x style='height:3px'></div>";
        assert_eq!(pieces_in_columns(height, after), pieces(1..4), "{height}");
    }
    let lower = pieces_in_columns("2px", "<div class=x style='height:6px'></div>");
    assert_eq!(
        lower,
        [(0.0, 40.0, 2.0), (40.0, 40.0, 2.0), (80.0, 40.0, 2.0)]
    );
}

#[test]
fn a_box_scrolls_over_its_columns() {
    let strip = "<div style='height:400px'></div>";
    let sideways = "<div style='width:400px'></div>";
    let edges = "padding:5px 7px 9px 11px";
    for (style, body, expected) in [
        ("", strip, (870.0, 50.0)),
        ("overflow:hidden", strip, (870.0, 50.0)),
        (&format!("overflow:hidden;{edges}"), strip, (888.0, 64.0)),
        (edges, strip, (881.0, 64.0)),
        ("overflow:hidden;direction:rtl", strip, (870.0, 50.0)),
        (
            &format!("overflow:hidden;direction:rtl;{edges}"),
            strip,
            (888.0, 64.0),
        ),
        ("height:auto", strip, (320.0, 400.0)),
        ("height:auto;max-height:50px", strip, (870.0, 50.0)),
        (
            "height:0",
            "<div style='height:100px'></div>",
            (10990.0, 1.0),
        ),
        ("", "<div style='height:120px'></div>", (320.0, 50.0)),
        (
            "",
            "<div style='height:120px'><div style='width:500px;height:120px'></div></div>",
            (720.0, 50.0),
        ),
        (
            "",
            "<div style='height:20px'><div style='height:400px'></div></div>",
            (870.0, 50.0),
        ),
        (
            "",
            "<div style='height:90px;contain:size'></div><div style='height:20px'></div>",
            (320.0, 90.0),
        ),
        (
            "writing-mode:vertical-rl;width:50px;height:320px",
            sideways,
            (50.0, 870.0),
        ),
        (
            "writing-mode:vertical-rl;direction:rtl;width:50px;height:320px",
            sideways,
            (50.0, 870.0),
        ),
        (
            "writing-mode:vertical-lr;width:50px;height:320px",
            sideways,
            (50.0, 870.0),
        ),
    ] {
        let css = "#c{columns:3;column-gap:10px;width:320px;height:50px;column-fill:auto}";
        let page = Page::new(css, &format!("<div id=c style='{style}'>{body}</div>"));
        let metrics = page.engine.scroll_metrics(page.node("#c")).expect("box");
        let size = (metrics.scroll_width, metrics.scroll_height);
        assert_eq!(size, expected, "{style} {body}");
    }
}

#[test]
fn columns_of_a_far_strip_end() {
    let body =
        "<div style='writing-mode:vertical-rl'><div style='margin:1e9px'><b>a</b></div></div>";
    let page = Page::new("#c{columns:3;height:0}", &format!("<div id=c>{body}</div>"));
    assert!(page.rect("#c").is_some());
}

#[test]
fn a_read_opens_a_skipped_box_from_any_depth() {
    let read = || {
        let (open, close) = ("<div>".repeat(505), "</div>".repeat(505));
        let around = "<div><div><div><div><div><div><div><div>";
        let body = format!("{around}<section>{open}<div id=leaf></div>{close}</section>");
        Page::new(SKIP, &body).read_height("#leaf")
    };
    // Unoptimized frames are large.
    let thread = std::thread::Builder::new().stack_size(256 << 20);
    let height = thread.spawn(read).expect("a thread").join();
    assert_eq!(height.expect("no panic"), Some(70.0));
}

#[test]
fn a_script_builds_deep_content_in_a_skipped_box_for_a_read() {
    let read = || {
        let css = "section{content-visibility:auto;contain-intrinsic-size:0 100px;\
            position:absolute;left:0;width:300px}";
        let body = "<section id=a style='top:2000px'></section>\
            <section id=b style='top:3000px'></section>";
        let mut page = Page::new(css, body);
        page.lay_out_again();
        page.set_content("#a", &nested_divs("a", 520, "height:100px", ""));
        page.set_content("#b", &nested_divs("b", 400, "height:100px", ""));
        let (lim, ctl) = (page.read_height("#outer-a"), page.read_height("#outer-b"));
        (lim, ctl)
    };
    // Unoptimized frames are large.
    let thread = std::thread::Builder::new().stack_size(256 << 20);
    let heights = thread.spawn(read).expect("a thread").join();
    assert_eq!(heights.expect("no panic"), (Some(100.0), Some(100.0)));
}

#[test]
fn a_script_builds_deep_content_in_a_skipped_box_and_an_edit_keeps_its_height() {
    let read = || {
        let css = "section{content-visibility:auto;contain-intrinsic-size:0 100px;\
            position:absolute;left:0;width:300px}";
        let body = "<section id=a style='top:2000px'></section>\
            <section id=b style='top:3000px'></section>";
        let mut page = Page::new(css, body);
        page.lay_out_again();
        page.set_content("#a", &nested_divs("a", 520, "height:50px", "x"));
        page.set_content("#b", &nested_divs("b", 400, "height:50px", "x"));
        let before_lim = page.read_height("#outer-a");
        let before_ctl = page.read_height("#outer-b");
        let parents = ["#outer-a", "#outer-b"].map(|selector| {
            let node = page.node(selector);
            page.doc
                .links(node)
                .and_then(|links| links.parent)
                .expect("parent")
        });
        for parent in parents {
            let child = page
                .doc
                .create_element(LocalName::from("div"), NamespaceId::Html, None);
            let style = LocalName::from("style");
            assert!(page
                .doc
                .set_attr(child, style, NamespaceId::None, None, "height:30px"));
            assert!(page.doc.append_child(parent, child));
        }
        page.lay_out_again();
        let after_lim = page.read_height("#outer-a");
        let after_ctl = page.read_height("#outer-b");
        ([before_lim, after_lim], [before_ctl, after_ctl])
    };
    // Unoptimized frames are large.
    let thread = std::thread::Builder::new().stack_size(256 << 20);
    let heights = thread.spawn(read).expect("a thread").join();
    assert_eq!(
        heights.expect("no panic"),
        ([Some(50.0), Some(50.0)], [Some(50.0), Some(50.0)])
    );
}

fn reset_work() {
    TREE_BUILDS.with(|count| count.set(0));
    LAID_OUT.with(|count| count.set(0));
}

fn work() -> (u32, u32) {
    (
        TREE_BUILDS.with(std::cell::Cell::get),
        LAID_OUT.with(std::cell::Cell::get),
    )
}

impl Page {
    fn read_rect(&mut self, selector: &str) -> Option<PhysicalRect> {
        let node = self.node(selector);
        let (doc, text) = (&mut self.doc, &mut self.text);
        self.engine
            .ensure_skipped_descendant_laid_out(doc, text, node);
        self.rect(selector)
    }

    /// Open the skipped boxes around `selector` the way the old path did, with a full rebuild.
    fn read_rect_old(&mut self, selector: &str) -> Option<PhysicalRect> {
        let node = self.node(selector);
        loop {
            let mut added = false;
            let mut cur = self.doc.links(node).and_then(|links| links.parent);
            while let Some(id) = cur {
                if self.engine.auto_skipped.contains(&id)
                    && self.engine.auto_materialized.insert(id)
                {
                    added = true;
                }
                cur = self.doc.links(id).and_then(|links| links.parent);
            }
            if !added {
                break;
            }
            if self.engine.sync_style_skips(&mut self.doc) {
                self.doc.resolve_unlocked_styles();
            }
            self.engine.auto_boxes_dirty = true;
            let Page { doc, text, engine } = self;
            let _ = engine.layout_pass(doc, text, true);
        }
        self.rect(selector)
    }
}

fn fresh_at(css: &str, body: &str, scroll: f32) -> Page {
    let mut page = Page::new(css, body);
    page.engine.set_page_scroll(0.0, scroll);
    page.engine.auto_boxes_dirty = true;
    let Page { doc, text, engine } = &mut page;
    let _ = engine.layout_pass(doc, text, true);
    page
}

const AUTO_CSS: &str = "section{content-visibility:auto;contain-intrinsic-size:0 100px}";
const FAR_CSS: &str = "section{content-visibility:auto;contain-intrinsic-size:0 100px;\
    position:absolute;top:2000px;width:300px}";

fn auto_sections(count: usize) -> String {
    (0..count)
        .map(|i| {
            format!("<section id='s{i}'><h2>h{i}</h2><p>a</p><p>b</p><p id='p{i}'>c</p></section>")
        })
        .collect()
}

#[test]
fn a_read_opens_one_auto_section_without_rebuilding_boxes() {
    let body = auto_sections(100);
    let mut fast = Page::new(AUTO_CSS, &body);
    reset_work();
    let got = fast.read_rect("#p60");
    let (builds, laid_out) = work();
    assert_eq!(builds, 0);
    assert!(laid_out < 20, "laid out {laid_out}");
    let mut old = Page::new(AUTO_CSS, &body);
    assert_eq!(got, old.read_rect_old("#p60"));
    assert!(got.is_some());
}

#[test]
fn reads_in_nested_auto_boxes_and_negative_controls_match_the_old_path() {
    let nested = "<section id=outer><section id=inner><h2>h</h2><p>a</p>\
        <p id=target>c</p></section></section>";
    let absolute = "<section id=s><h2>h</h2>\
        <p style='position:absolute;top:5px;left:3px;width:40px;height:20px'>x</p>\
        <p id=target>c</p></section>";
    let floated = "<section id=s><h2>h</h2>\
        <p style='float:left;width:40px;height:20px'>x</p><p id=target>c</p></section>";
    let counted = "<section id=s style='counter-increment:c'><h2>h</h2>\
        <p id=target>c</p></section><div id=after>x</div>";
    let listed = "<ol><li><section id=s><h2>h</h2><p id=target>c</p></section></li></ol>";
    let counted_css = format!("{FAR_CSS} #after::before{{content:counter(c)}}");
    let cases = [
        (FAR_CSS, nested),
        (FAR_CSS, absolute),
        (FAR_CSS, floated),
        (counted_css.as_str(), counted),
        (FAR_CSS, listed),
    ];
    for (css, body) in cases {
        let mut fast = Page::new(css, body);
        let mut old = Page::new(css, body);
        assert_eq!(
            fast.read_rect("#target"),
            old.read_rect_old("#target"),
            "{body}"
        );
    }
}

#[test]
fn scrolling_to_auto_sections_builds_no_full_boxes() {
    let body = auto_sections(100);
    let mut page = Page::new(AUTO_CSS, &body);
    page.lay_out_again();
    let y = page.rect("#s60").map_or(0.0, |rect| rect.y);
    reset_work();
    page.engine.set_page_scroll(0.0, y);
    page.lay_out_again();
    let (builds, _) = work();
    assert_eq!(builds, 0);
    let fresh = fresh_at(AUTO_CSS, &body, y);
    for selector in ["#s59", "#s60", "#p60"] {
        assert_eq!(page.rect(selector), fresh.rect(selector), "{selector}");
    }
}

#[test]
fn an_edit_after_a_read_then_scroll_matches_a_fresh_layout() {
    let body = auto_sections(100);
    let mut page = Page::new(AUTO_CSS, &body);
    assert!(page.read_rect("#p60").is_some());
    let p = page.node("#p60");
    let text = page
        .doc
        .children(p)
        .into_iter()
        .find(|&child| page.doc.text(child).is_some())
        .expect("text");
    assert!(page.doc.set_text(text, "x"));
    page.doc.resolve_styles();
    page.lay_out_again();
    let y = page.rect("#s60").map_or(0.0, |rect| rect.y);
    page.engine.set_page_scroll(0.0, y);
    page.lay_out_again();
    let fresh = fresh_at(AUTO_CSS, &body, y);
    for selector in ["#s60", "#p60"] {
        assert_eq!(page.rect(selector), fresh.rect(selector), "{selector}");
    }
}

#[test]
fn an_empty_canvas_has_no_size() {
    let sizes = [
        ("width=0 height=0", (0.0, 0.0)),
        ("width=0", (0.0, 150.0)),
        ("width=10 height=20", (10.0, 20.0)),
        ("width=x", (300.0, 150.0)),
        ("", (300.0, 150.0)),
    ];
    for (attrs, size) in sizes {
        let page = Page::new("", &format!("<canvas {attrs}></canvas>"));
        let rect = page.rect("canvas").expect("a box");
        assert_eq!((rect.width, rect.height), size, "{attrs}");
    }
}

#[test]
fn math_functions_raise_a_box_like_the_length_they_give() {
    let top = |align: &str| {
        let css = "body{font-size:20px;line-height:20px}span{display:inline-block}";
        let body = format!(
            "<div><span id=a>x</span><span id=b style='vertical-align:{align}'>x</span></div>"
        );
        let page = Page::new(css, &body);
        let [a, b] = ["#a", "#b"].map(|id| page.rect(id).expect("a box").y);
        a - b
    };
    assert_eq!(top("2px"), 2.0);
    assert_eq!(top("max(2px, 1%)"), 2.0);
    assert_eq!(top("max(2px, 50%)"), 10.0);
    assert_eq!(top("min(2px, 50%)"), 2.0);
    assert_eq!(top("clamp(1px, 20%, 9px)"), 4.0);
}

#[test]
fn a_first_line_style_applies_to_text_inside_a_span() {
    let css = "p{margin:0;font-size:20px}p::first-line{color:red}";
    for body in [
        "<p id=a><span>x</span></p>",
        "<p id=a><span>x <b>y</b></span> z <i>w</i></p>",
        "<div style='float:left'><p id=a><span>x</span></p></div>",
        "<div style='display:flex'><p id=a><span>x <b>y</b></span></p></div>",
    ] {
        let mut page = Page::new(css, body);
        let height = page.rect("#a").map(|rect| rect.height);
        assert!(height.is_some_and(|height| height > 10.0), "{body}");
        let _ = page.engine.layout_document(&page.doc, &mut page.text);
        assert_eq!(page.rect("#a").map(|rect| rect.height), height, "{body}");
    }
}
/// Scroll to `#s40`, assert the rects match a fresh layout there, and return the tree builds.
fn scroll_matches_fresh(css: &str, body: &str) -> u32 {
    let mut page = Page::new(css, body);
    page.lay_out_again();
    let y = page.rect("#s40").map_or(0.0, |rect| rect.y);
    reset_work();
    page.engine.set_page_scroll(0.0, y);
    page.lay_out_again();
    let (builds, _) = work();
    let fresh = fresh_at(css, body, y);
    for selector in ["#s39", "#s40", "#s41"] {
        assert_eq!(page.rect(selector), fresh.rect(selector), "{selector}");
    }
    builds
}

#[test]
fn scrolling_to_auto_boxes_with_anchors_and_code_lines_builds_no_boxes() {
    let css = "section{content-visibility:auto;contain-intrinsic-size:0 100px}\
        h2{anchor-name:--h} .line{display:block}";
    let body: String = (0..60)
        .map(|i| {
            format!(
                "<section id='s{i}'><h2>h{i}</h2>\
                 <div class=line><span>let a{i}</span> = {i};</div></section>"
            )
        })
        .collect();
    assert_eq!(scroll_matches_fresh(css, &body), 0);
}

#[test]
fn scrolling_to_auto_boxes_of_only_text_matches_a_fresh_layout() {
    let body: String = (0..60)
        .map(|i| format!("<section id='s{i}'>text {i}</section>"))
        .collect();
    let _ = scroll_matches_fresh(AUTO_CSS, &body);
}

#[test]
fn scrolling_to_flex_auto_boxes_matches_a_fresh_layout() {
    let css = "section{content-visibility:auto;contain-intrinsic-size:0 100px;\
        display:flex}section div{height:30px;width:50%}";
    let body: String = (0..60)
        .map(|i| format!("<section id='s{i}'><div>a{i}</div><div>b{i}</div></section>"))
        .collect();
    let _ = scroll_matches_fresh(css, &body);
}

#[test]
fn scrolling_to_auto_boxes_with_counters_still_builds() {
    let css = "section{content-visibility:auto;contain-intrinsic-size:0 100px}\
        .n{height:100px} body{counter-reset:c} .n::before{content:counter(c)}";
    let body: String = (0..60)
        .map(|i| format!("<section id='s{i}'><div class=n>a{i}</div></section>"))
        .collect();
    assert!(scroll_matches_fresh(css, &body) > 0);
}

/// Boxes whose sizes and places were read in headless Chrome.
#[test]
fn box_style_cases_match_chrome() {
    let rect = |css: &str, body: &str, selector: &str| -> PhysicalRect {
        Page::new(css, body).rect(selector).expect("a box")
    };
    let clamp_css = "#a{width:40px;font-size:20px;line-height:20px;display:-webkit-box;\
        -webkit-box-orient:vertical;-webkit-line-clamp:3;overflow:hidden}";
    let clamp = rect(clamp_css, "<div id=a>word word word word word</div>", "#a");
    assert_eq!(
        (clamp.x, clamp.y, clamp.width, clamp.height),
        (0.0, 0.0, 40.0, 60.0)
    );
    let vertical = "#b{display:-webkit-box;-webkit-box-orient:vertical;width:100px}\
        #b div{height:10px}";
    let body = "<div id=b><div id=b1></div><div id=b2></div></div>";
    assert_eq!(rect(vertical, body, "#b").height, 20.0);
    assert_eq!(rect(vertical, body, "#b1").y, 0.0);
    assert_eq!(rect(vertical, body, "#b2").y, 10.0);
    let horizontal = "#c{display:-webkit-box;-webkit-box-orient:horizontal;width:100px}\
        #c div{height:10px}#c1{width:30px}#c2{width:40px}";
    let body = "<div id=c><div id=c1></div><div id=c2></div></div>";
    assert_eq!(rect(horizontal, body, "#c").height, 10.0);
    assert_eq!(rect(horizontal, body, "#c1").x, 0.0);
    assert_eq!(rect(horizontal, body, "#c2").x, 30.0);
    assert_eq!(rect(horizontal, body, "#c2").width, 40.0);
    let counters = "#d,#e{width:10px;font-size:100px;line-height:100px;word-break:break-all}\
        #d{counter-reset:none}#d::before{content:counter(k)}\
        #e{counter-reset:k 99}#e::before{content:counter(k)}";
    let body = "<div id=d></div><div id=e></div>";
    assert_eq!(rect(counters, body, "#d").height, 100.0);
    assert_eq!(rect(counters, body, "#e").height, 200.0);
    let contents = "#f{display:contents}#g{width:50px;height:10px}";
    let page = Page::new(contents, "<div id=f><div id=g></div></div>");
    assert!(page.rect("#f").is_none());
    let g = page.rect("#g").expect("a box");
    assert_eq!((g.x, g.y, g.width, g.height), (0.0, 0.0, 50.0, 10.0));
    let ruby = "ruby{font-size:20px;line-height:20px}rt{font-size:10px;line-height:10px}";
    let page = Page::new(ruby, "<ruby id=r>x<rt id=rt>y</rt></ruby>");
    let r = page.rect("#r").expect("ruby");
    let rt = page.rect("#rt").expect("rt");
    assert_eq!((r.x, r.y, r.width, r.height), (0.0, 0.0, 10.0, 23.0));
    assert_eq!((rt.y, rt.height), (-10.0, 13.0));
    let flex_list = "#h{display:flex;width:200px}#h ul{margin:0;padding:0}\
        #h li{width:50px;height:20px}";
    let body = "<div id=h><ul><li id=l>x</li></ul></div>";
    assert_eq!(rect(flex_list, body, "#h").height, 20.0);
    let l = rect(flex_list, body, "#l");
    assert_eq!((l.x, l.width, l.height), (0.0, 50.0, 20.0));
    let marker = "#m{list-style-image:url(https://a/a.png);list-style-position:inside;\
        width:100px;line-height:20px;font-size:20px}";
    let mut page = Page::new(
        marker,
        "<ul style='margin:0;padding:0'><li id=m><span id=ms>x</span></li></ul>",
    );
    let mut size = wave_dom::NaturalSize::default();
    size.width = Some(10.0);
    size.height = Some(10.0);
    assert!(page.doc.set_marker_image_size("https://a/a.png", size));
    let _ = page.engine.layout_document(&page.doc, &mut page.text);
    assert_eq!(page.rect("#m").map(|rect| rect.height), Some(20.0));
    assert_eq!(page.rect("#ms").map(|rect| rect.x), Some(17.0));
    let quotes = "q{display:block;width:10px;font-size:100px;line-height:100px;\
        overflow-wrap:anywhere}q:lang(fr){quotes:'\u{ab}' '\u{bb}'}\
        q:lang(de){quotes:'\u{201e}' '\u{201c}'}";
    let body = "<q id=q1 lang=fr>x<q id=q2 lang=de>x<q id=q3 lang=fr>x</q></q></q>";
    assert_eq!(rect(quotes, body, "#q3").height, 300.0);
    assert_eq!(rect(quotes, body, "#q2").height, 600.0);
    assert_eq!(rect(quotes, body, "#q1").height, 900.0);
}
