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
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        Self { doc, text, engine }
    }

    fn node(&self, selector: &str) -> NodeId {
        let found = self.doc.query_selector(self.doc.root(), selector);
        found.expect("selector").expect("element")
    }

    fn rect(&self, selector: &str) -> Option<PhysicalRect> {
        let tree = self.engine.fragments();
        let id = *tree.fragments_for_node(self.node(selector)).first()?;
        crate::query::absolute_layout_rect(tree, id)
    }

    /// The height of an element after one read of it, which lays out the skipped boxes around it.
    fn read_height(&mut self, selector: &str) -> Option<f32> {
        let node = self.node(selector);
        let (doc, text) = (&mut self.doc, &mut self.text);
        self.engine
            .ensure_skipped_descendant_laid_out(doc, text, node);
        self.rect(selector).map(|rect| rect.height)
    }

    /// The bounds of an element, including an inline one that has no fragment of its own.
    fn bounds(&self, selector: &str) -> Option<PhysicalRect> {
        self.engine.bounding_client_rect(self.node(selector))
    }

    /// Read the bounds of an element after laying out the skipped boxes around it.
    fn read_bounds(&mut self, selector: &str) -> Option<PhysicalRect> {
        let node = self.node(selector);
        let (doc, text) = (&mut self.doc, &mut self.text);
        self.engine
            .ensure_skipped_descendant_laid_out(doc, text, node);
        self.bounds(selector)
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
fn a_read_in_closed_details_matches_chrome_and_keeps_the_page_place() {
    let css = "body{width:600px;margin:0} summary{height:20px} #inner{height:40px}";
    let body = "<details id=d><summary id=s>s</summary><div id=inner></div></details>\
        <div id=after style='height:5px'></div>";
    let mut page = Page::new(css, body);
    let scroll_height = |page: &Page| {
        page.engine
            .scroll_metrics(page.node("body"))
            .map(|m| m.scroll_height)
    };
    let before = (
        page.rect("#d").map(|r| r.height),
        page.rect("#after").map(|r| r.y),
        scroll_height(&page),
    );
    let summary = page.rect("#s").expect("summary");
    let inner = page.read_rect("#inner").expect("inner");
    let bottom = summary.y + summary.height;
    assert_eq!(
        (inner.x, inner.y, inner.width, inner.height),
        (0.0, bottom, 600.0, 40.0)
    );
    assert_eq!(page.rect("#s"), Some(summary));
    assert_eq!(page.rect("#d").map(|r| r.height), before.0);
    assert_eq!(page.rect("#after").map(|r| r.y), before.1);
    assert_eq!(scroll_height(&page), before.2);
}

#[test]
fn a_read_in_closed_details_builds_boxes_for_only_one_details() {
    let body: String = (0..50)
        .map(|i| {
            format!(
                "<details><summary>s{i}</summary>\
                 <p id=p{i} style='height:20px'>x</p></details>"
            )
        })
        .collect();
    let mut page = Page::new("body{margin:0} p{margin:0}", &body);
    let before = page.engine.boxes().len();
    reset_work();
    assert_eq!(page.read_rect("#p25").map(|r| r.height), Some(20.0));
    let (builds, laid_out) = work();
    assert_eq!(builds, 0);
    assert!(laid_out < 20, "laid out {laid_out}");
    assert!(page.engine.boxes().len() - before < 20);
    assert_eq!(page.rect("#p24"), None);
}

#[test]
fn a_read_of_a_list_in_closed_details_lays_out_only_that_details() {
    let body: String = (0..50)
        .map(|i| {
            format!(
                "<details><summary>s{i}</summary>\
                 <ol><li>a<li id=l{i} style='height:20px'>b</ol></details>"
            )
        })
        .collect::<String>()
        + "<ol><li>c</ol>";
    let mut page = Page::new("body{margin:0}", &body);
    reset_work();
    let got = page.read_rect("#l25");
    let (builds, laid_out) = work();
    assert_eq!(builds, 0);
    assert!(laid_out < 20, "laid out {laid_out}");
    assert_eq!(page.rect("#l24"), None);
    let opened = body.replace("<details><summary>s25<", "<details open><summary>s25<");
    assert_eq!(got, Page::new("body{margin:0}", &opened).rect("#l25"));
    assert!(got.is_some());
}

#[test]
fn a_counter_that_leaves_closed_details_rebuilds_the_text_after_it() {
    let css = "body{margin:0} p{counter-increment:c 1000} #after{float:left}\
        #after::before{content:counter(c)}";
    let body = "<details><summary>s</summary><p id=in>x</p></details><div id=after></div>";
    let mut page = Page::new(css, body);
    reset_work();
    assert!(page.read_rect("#in").is_some());
    assert_eq!(work().0, 1);
}

#[test]
fn a_read_of_inline_content_in_closed_details_lays_out_only_that_details() {
    let body: String = (0..50)
        .map(|i| {
            format!(
                "<details><summary>s{i}</summary>\
                 <span id=x{i}>text <b>bold</b></span></details>"
            )
        })
        .collect::<String>();
    let mut page = Page::new("body{margin:0} summary{height:20px}", &body);
    reset_work();
    let got = page.read_bounds("#x25");
    let (builds, laid_out) = work();
    assert_eq!(builds, 0);
    assert!(laid_out < 20, "laid out {laid_out}");
    assert_eq!(page.rect("#x24"), None);
    let opened = body.replace("<details><summary>s25<", "<details open><summary>s25<");
    assert_eq!(
        got,
        Page::new("body{margin:0} summary{height:20px}", &opened).bounds("#x25")
    );
    assert!(got.is_some());
}

#[test]
fn a_text_edit_after_a_details_read_lays_out_no_other_details_content() {
    let body: String = (0..20)
        .map(|i| {
            format!(
                "<details><summary>s{i}</summary>\
                 <p id=p{i} style='height:20px'>x</p></details>"
            )
        })
        .collect::<String>()
        + "<p id=edit>text</p>";
    let mut page = Page::new("body{margin:0} p{margin:0}", &body);
    assert_eq!(page.read_rect("#p10").map(|r| r.height), Some(20.0));
    let edit = page.node("#edit");
    let text = page
        .doc
        .children(edit)
        .into_iter()
        .find(|&child| page.doc.text(child).is_some())
        .expect("text");
    reset_work();
    assert!(page.doc.set_text(text, "changed"));
    page.doc.resolve_styles();
    page.lay_out_again();
    let (builds, laid_out) = work();
    assert_eq!(builds, 0);
    assert!(laid_out < 20, "laid out {laid_out}");
    assert_eq!(page.rect("#p9"), None);
}

#[test]
fn a_read_in_nested_closed_details_keeps_summaries_and_sizes() {
    let css = "body{margin:0} summary{height:20px} #deep{height:30px}";
    let body = "<details id=outer><summary id=so>o</summary>\
        <details id=inner><summary id=si>i</summary><p id=deep></p></details></details>";
    let mut page = Page::new(css, body);
    let outer = page.rect("#outer").map(|r| r.height);
    assert_eq!(outer, Some(20.0));
    assert_eq!(page.read_rect("#deep").map(|r| r.height), Some(30.0));
    assert_eq!(page.rect("#outer").map(|r| r.height), outer);
    assert_eq!(page.rect("#inner").map(|r| r.height), Some(20.0));
    assert!(page.rect("#so").is_some());
    assert!(page.rect("#si").is_some());
}

#[test]
fn a_details_opened_by_attribute_after_a_read_shows_its_content() {
    let css = "body{margin:0} summary{height:20px} #inner{height:40px}";
    let body = "<details id=d><summary>s</summary><div id=inner></div></details>";
    let mut page = Page::new(css, body);
    assert_eq!(page.read_rect("#inner").map(|r| r.height), Some(40.0));
    let details = page.node("#d");
    assert!(page.doc.set_attr(
        details,
        LocalName::from("open"),
        NamespaceId::None,
        None,
        ""
    ));
    page.doc.resolve_styles();
    page.lay_out_again();
    assert_eq!(page.rect("#inner").map(|r| r.height), Some(40.0));
    assert_eq!(page.rect("#d").map(|r| r.height), Some(60.0));
}

#[test]
fn a_read_in_closed_details_inside_a_skipped_auto_box() {
    let css = "section{content-visibility:auto;contain-intrinsic-size:0 100px;\
        position:absolute;top:2000px;width:300px} summary{height:20px} #inner{height:40px}";
    let body = "<section id=s><details id=d><summary>s</summary>\
        <div id=inner></div></details></section>";
    let mut page = Page::new(css, body);
    let inner = page.read_rect("#inner").expect("inner");
    assert_eq!((inner.width, inner.height), (300.0, 40.0));
    assert_eq!(page.rect("#d").map(|r| r.height), Some(20.0));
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
