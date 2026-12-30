// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes that change what is around them: with positioned boxes that wait for an ancestor, with
//! floats that reach out of them, and with sticky boxes that stick to something outside.

use super::text_edits::{Edit, Random, EDITS, VALUES};
use super::*;
use crate::fragment_visits;
use crate::fc::LAID_OUT;
use crate::geometry::PhysicalPoint;
use crate::query::absolute_layout_rect;
use wave_dom::Viewport;

pub(super) const DOC_CSS: &str = "nav{position:sticky;top:0;width:100px} li{list-style:none}\
    ul{padding:0} h3,h4{margin:0 0 4px;font-size:10px} summary{display:block}\
    .toggle{position:absolute;left:2px;width:6px;height:6px} .head{position:sticky;top:0}\
    .anchor{position:absolute;left:4px} details{contain:layout;position:relative}\
    .src{float:right;width:30px;height:10px} .doc{margin:2px 0 6px 10px}\
    .aside{display:flow-root;width:90px}";

const DOC_SECTION: &str = "<section><h3 class='head'><a class='anchor'>#</a><b class='t'>one</b>\
    </h3><h4><a class='anchor'>#</a>static</h4><details open><summary><div><a class='src'>src</a>\
    <code class='t'>fn name</code></div></summary><div class='doc'><p class='t'>words</p></div>\
    </details><div class='aside'><i class='src'></i><p class='t'>beside</p></div></section>";

/// A page like generated documentation: a sidebar with toggles, then `count` sections with
/// anchors, folded parts, floats and headings that stick to the viewport.
pub(super) fn doc_page(count: usize) -> String {
    let items = "<li><a class='toggle'></a><b class='t'>item</b></li>".repeat(20);
    let sections = DOC_SECTION.repeat(count);
    format!("<nav><ul>{items}</ul></nav><main>{sections}</main>")
}

/// No text is out of sight in this viewport, so a page with more sections differs from a shorter
/// one in nothing else.
pub(super) fn show_all(page: &mut Page) {
    page.doc.set_viewport(Viewport {
        height: 40_000.0,
        ..Viewport::default()
    });
    page.layout();
}

#[test]
fn a_text_edit_lays_out_the_same_boxes_on_a_longer_documentation_page() {
    let targets = ["nav .t", "h3 .t", "code.t", ".doc .t", ".aside .t"];
    for selector in targets {
        let [small, large] = [64, 256].map(|count| {
            let mut page = Page::new(DOC_CSS, &doc_page(count));
            show_all(&mut page);
            let elements = page.select(selector);
            page.edit(elements[elements.len() / 2], Edit::Set, "other");
            let (builds, laid_out) = page.work_of_layout();
            assert_eq!(builds, 0, "{selector} in {count} sections");
            page.assert_fresh(&format!("{selector} in {count} sections"));
            laid_out
        });
        assert_eq!(small, large, "{selector}: 4x the sections add no layouts");
        assert!(small <= 20, "{selector}: {small} boxes are laid out");
    }
}

struct Reuse {
    name: &'static str,
    css: &'static str,
    body: &'static str,
    is_reused: bool,
}

/// The text of `#x` gets longer, which moves what follows it and nothing else. All other boxes
/// are clean, so a pass either reuses or refuses them.
const REUSES: &[Reuse] = &[
    Reuse {
        name: "a box that waits for a positioned ancestor",
        css: "main{position:relative;height:99px} i{position:absolute;left:3px}",
        body: "<main><p id='x'>one</p><div><div><i>a</i>text</div></div></main>",
        is_reused: true,
    },
    Reuse {
        name: "a box that waits for the viewport",
        css: "i{position:fixed;right:3px}",
        body: "<p id='x'>one</p><div style='position:relative'><i>a</i>text</div>",
        is_reused: true,
    },
    Reuse {
        name: "a float that ends in a formatting context",
        css: "i{float:left;width:9px;height:9px} section{display:flow-root}",
        body: "<p id='x'>one</p><div><section><i></i>text</section></div>",
        is_reused: true,
    },
    Reuse {
        name: "a float that leaves its box",
        css: "i{float:left;width:9px;height:20px}",
        body: "<p id='x'>one</p><div><i></i>text</div>",
        is_reused: true,
    },
    Reuse {
        name: "a float below lines of a fractional height",
        css: "i{float:left;width:9px;height:20px} p{line-height:11.3px}",
        body: "<p id='x'>one</p><div><i></i>text</div>",
        is_reused: true,
    },
    Reuse {
        name: "a float that a later margin can still move",
        css: "i{float:left;width:9px;height:20px}",
        body: "<p id='x'>one</p><div><i></i></div>",
        is_reused: false,
    },
    Reuse {
        name: "a heading that sticks to the viewport",
        css: "h3{position:sticky;top:0;margin:0}",
        body: "<p id='x'>one</p><section><h3>head</h3>text</section><h3>direct</h3>",
        is_reused: true,
    },
    Reuse {
        name: "a heading that sticks to a box around it",
        css: "h3{position:sticky;top:0;margin:0} div{height:30px;overflow:auto}",
        body: "<p id='x'>one</p><section><div><h3>head</h3>text</div></section>",
        is_reused: true,
    },
    Reuse {
        name: "a sticky flex item",
        css: "h3{position:sticky;top:0;margin:0} section{display:flex}",
        body: "<p id='x'>one</p><section><h3>head</h3>text</section>",
        is_reused: true,
    },
    Reuse {
        name: "a sticky grid item",
        css: "h3{position:sticky;top:10%;margin:0} section{display:grid}",
        body: "<p id='x'>one</p><section><h3>head</h3>text</section>",
        is_reused: true,
    },
    Reuse {
        name: "a sticky grid item that can stick to both edges",
        css: "h3{position:sticky;top:0;bottom:0;margin:0} section{display:grid}",
        body: "<p id='x'>one</p><section><h3>head</h3>text</section>",
        is_reused: false,
    },
    Reuse {
        name: "a heading that can stick to both edges",
        css: "h3{position:sticky;top:0;bottom:0;margin:0}",
        body: "<p id='x'>one</p><section><h3>head</h3>text</section>",
        is_reused: false,
    },
];

#[test]
fn only_boxes_with_a_known_effect_on_others_are_reused() {
    for case in REUSES {
        // A list item is not laid out in place, so a text in one that gets longer needs a pass.
        // Without a pass no box would be reused or refused.
        let css = "body{display:list-item;list-style:none} #x{width:60px}";
        let mut page = Page::new(&format!("{css} {}", case.css), case.body);
        let element = page.only("#x");
        page.edit(element, Edit::Set, "a text that needs three lines");
        let visits = fragment_visits::during(|| page.layout());
        let (hits, misses) = page.reused();
        // Without a pass nothing is reused either, as all other boxes stay where they are and keep
        // their fragments.
        let stays = visits.copied == 0;
        assert_eq!(
            misses == 0,
            case.is_reused,
            "{}: {misses} misses",
            case.name
        );
        assert!(hits > 0 || stays || !case.is_reused, "{}", case.name);
        page.assert_fresh(case.name);
        page.edit(element, Edit::Set, "one");
        page.layout();
        page.assert_fresh(case.name);
    }
}

/// Text keeps its lines down to 1800px in this viewport, and the rows reach far below that. The
/// text above them has a word on each line, so a short one moves them up by most of that.
#[test]
fn a_box_with_text_out_of_sight_is_reused_until_that_text_comes_near() {
    for list in ["", "height:100px;overflow:auto"] {
        let css = format!("#x{{width:30px}} .row{{height:20px}} #list{{{list}}}");
        let rows = "<p class='row'>row</p>".repeat(200);
        let above = "word ".repeat(100);
        let body = format!("<p id='x'>{above}</p><div id='list'>{rows}</div>");
        let mut page = Page::new(&css, &body);
        let element = page.only("#x");
        page.edit(element, Edit::Set, &"text ".repeat(100));
        page.layout();
        assert_eq!(page.reused(), (0, 0), "{list:?}: nothing moved");

        page.edit(element, Edit::Set, "one");
        page.layout();
        let tree = page.engine.fragments();
        for row in page.select(".row") {
            let id = tree.fragments_for_node(row)[0];
            let top = absolute_layout_rect(tree, id).expect("place").y;
            let payload = tree.get(id).map(Fragment::payload);
            let has_lines = matches!(payload, Some(FragmentPayload::LineRange { .. }));
            assert_eq!(has_lines, top < 1800.0, "{list:?}: a row at {top}");
        }
        page.edit(element, Edit::Set, "two");
        page.layout();
        assert_eq!(page.reused(), (0, 0), "{list:?}: again nothing moved");
    }
}

#[test]
fn a_float_is_reused_off_the_grid_while_nothing_moves_it() {
    let mut page = Page::new(
        "p{line-height:11.3px} i{float:left;width:9px;height:30px}",
        "<p>one</p><div id='keep'><i></i>text</div><p id='x'>beside the float</p>",
    );
    let element = page.only("#x");
    page.edit(element, Edit::Set, "other");
    page.layout();
    assert_eq!(page.reused().1, 0, "every clean box is reused");
    page.assert_fresh("text beside a reused float");
}

pub(super) struct Moving {
    pub(super) name: &'static str,
    pub(super) css: &'static str,
    pub(super) body: &'static str,
}

/// Pages whose `.t` texts are edited while their `.c` elements take the class `k1`, `k2` or none.
/// These change the size or the position of boxes, or what they are the containing block of.
pub(super) const MOVING: &[Moving] = &[
    Moving {
        name: "positioned boxes that wait",
        css: "i,.fix{position:absolute} .fix{position:fixed;right:4px} .low{bottom:1px;left:20%}\
            .in{left:9px} div.k1{position:relative;top:3px;left:2px} div.k2{transform:scale(2)}\
            p.k1{padding-top:12px} p.k2{height:30px} .outer{position:relative}",
        body: "<div class='outer'><p class='t c'>one</p><div class='c'><p class='t'>two</p>\
            <div><i>a</i><p>x <i class='in t'>b</i> y</p><i class='low'>c</i></div>\
            <div><b class='fix'>d</b><i class='in'>e <i>f</i><b class='fix'>g</b></i></div></div>\
            <p class='t'>end</p></div><p class='t'>after</p>",
    },
    Moving {
        name: "positioned boxes in other containers",
        css: "i{position:absolute} .flex{display:flex;justify-content:center} .in{top:2px}\
            .grid{display:grid;grid-template-columns:1fr 2fr} td{vertical-align:middle}\
            div.k1{position:relative} div.k2{contain:layout} p.k1{height:40px} p.k2{width:50px}",
        body: "<p class='t c'>one</p><div class='c'><div class='flex'><i>a</i><p class='t'>two</p>\
            </div><div class='grid'><p>x<i class='in'>b</i></p><i>c</i><p class='t'>three</p></div>\
            <table><tr><td><p>y<i>d</i></p></td><td class='t'>four</td></tr></table></div>\
            <div style='columns:2'><p>z<i>e</i></p><p class='t'>five</p></div>",
    },
    Moving {
        name: "floats that leave their box",
        css: ".root{display:flow-root;width:110px} i{float:left;width:20px;height:10px}\
            i.k1{height:40px} i.k2{height:12px;width:50px} .right{float:right} .m{margin:6px 0}\
            p.k1{padding-top:12px} p.k2{margin-bottom:-6px} .clear{clear:left}",
        body: "<div class='root'><p class='t c'>one</p><div><i class='c'></i><p>two two</p></div>\
            <p class='t'>three</p></div><div class='root'><p class='t c'>four</p>\
            <div class='m'><i class='right c'></i>text <b>beside</b></div><p class='clear'>five</p>\
            <p class='t'>six</p></div>",
    },
    Moving {
        name: "floats among margins and other directions",
        css: ".root{display:flow-root;width:110px} i{float:left;width:20px;height:10px}\
            i.k1{height:36px} i.k2{margin:4px} .rtl{direction:rtl} .m{margin:8px 0}\
            p.k1{padding-top:5.5px} p.k2{display:none}",
        body: "<div class='root'><p class='t c'>one</p><div class='m'><div class='m'>\
            <i class='c'></i></div><p>two</p></div><p class='t'>three</p></div>\
            <div class='root rtl'><p class='t c'>four</p>\
            <div dir='ltr'><i class='c'></i>five five</div><div><i class='c'></i>six</div>\
            <p class='t'>seven</p></div>",
    },
    Moving {
        name: "floats off the grid",
        css: ".root{display:flow-root;width:110px;line-height:11.3px} p.k1{padding-top:.7em}\
            i{float:left;width:20px;height:11.3px} i.k1{height:33.9px} i.k2{height:22.6px}",
        body: "<div class='root'><p class='t c'>one</p><div><i class='c'></i>two two two</div>\
            <p class='t'>three three three three</p></div>",
    },
    Moving {
        name: "text below floats that ended",
        css: ".root{display:flow-root;width:110px} i{float:left;width:20px;height:10px}\
            i.k1{display:none} i.k2{height:14px} .gap{height:20px} .out{margin:0 -4px}\
            p.k1{padding-top:12px} p.k2{height:30px}",
        body:
            "<div class='root'><i class='c'></i><p class='t c'>one one one</p><p class='gap'></p>\
            <div class='out'><p>two two two two two two</p><p class='t'>three</p></div>\
            <div><i></i>four four four four four</div><p class='t'>five</p></div>",
    },
    Moving {
        name: "boxes that are laid out beside a float and then below it",
        css: ".root{display:flow-root;width:110px} i{float:left;width:60px;height:20px}\
            i.k1{width:40px} i.k2{width:20px;height:40px} .box{overflow:hidden;min-width:70px}\
            b{display:inline-block;width:30px} p.k1{padding-top:12px} p.k2{height:30px}",
        body: "<div class='root'><i class='c'></i><div class='box'><p>two</p><p>two</p>\
            <div><p>six</p><b>a</b> <b>b</b></div><p class='t'>one</p></div><p class='t c'>end</p>\
            <i class='c'></i><div class='box'><div><p>ten</p><p>ten</p></div></div></div>\
            <p class='t c'>after</p>",
    },
    Moving {
        name: "lines whose margin moves the floats beside them",
        css: ".root{display:flow-root;width:110px} i{float:left;width:20px;height:24px}\
            i.k1{width:50px} i.k2{height:9px} .gap{margin:9px 0} p.k1{padding-top:12px}\
            p.k2{margin-bottom:14px} b{display:inline-block;width:30px}",
        body: "<div class='root'><p class='t c'>one</p><div><i class='c'></i><p class='gap'></p>\
            two two two <b>two</b></div><p class='t'>three</p><div><i></i><p class='gap'></p><div>\
            four <i class='c'></i>four <b>four</b></div></div><p class='t'>five</p></div>",
    },
    Moving {
        name: "containers that try layouts of their items",
        css: ".outer{position:relative} .flex{display:flex} i{position:absolute;left:3px}\
            .column{display:flex;flex-direction:column} u{float:left;width:20px;height:14px}\
            .grid{display:grid;grid-template-columns:auto 1fr} p.k1{padding-top:12px}\
            p.k2{height:30px} div.k1{position:relative} div.k2{width:90px}",
        body: "<div class='outer'><p class='t c'>one</p><div class='flex'><div class='c'>\
            <p class='t'>two</p><div><i>a</i>text</div><div><u></u>beside</div></div>\
            <div><div><u></u>x</div><i>b</i></div></div><div class='grid'><div><div>\
            <div><i>c</i>y</div></div><p class='t'>three</p></div><p>four</p></div>\
            <div class='column'><div><div><i>d</i>z</div><p class='t'>five</p></div></div>\
            <table><tr><td><div><i>e</i>w</div><div><u></u>v</div></td><td class='t'>six</td>\
            </tr></table></div>",
    },
    Moving {
        name: "sticky boxes",
        css: "h3{position:sticky;top:0;margin:0} .share{top:10%} .both{bottom:0}\
            .low{top:auto;bottom:2px} .column{display:flex;flex-direction:column;height:150px}\
            #port{flex:1;overflow:auto} p.k1{height:40px} div.k1{padding:3px}\
            div.k2{overflow:hidden} i{position:absolute;right:0}",
        body: "<p class='t c'>one</p><div class='c'><h3>a<i>x</i></h3><p class='t'>two</p></div>\
            <h3 class='low'>b</h3><div class='column'><p class='t c'>three</p><div id='port'>\
            <section><h3 class='share'>c</h3><p class='t'>four</p><p>filler</p></section>\
            <section><h3 class='both'>d</h3><div><h3 class='low'>e</h3><p>filler</p></div>\
            </section><p style='height:200px'></p></div></div><p style='height:900px'></p>",
    },
    Moving {
        name: "sticky boxes in other containers",
        css: "th,.stick{position:sticky;top:0} th{left:0} .flex{display:flex} .port{overflow:auto}\
            .port{height:40px} p.k1{height:30px} div.k1{height:60px} .clip{overflow:clip}\
            .inner{position:sticky;top:12px}",
        body: "<p class='t c'>one</p><div class='port c'><table><tr><th>a</th>\
            <td class='t'>two</td></tr><tr><td>b</td><td>c</td></tr></table>\
            <p style='height:99px'></p></div>\
            <div class='flex'><div class='stick'>d <b class='t'>three</b></div><p>e</p></div>\
            <section class='clip'><p class='stick'>f</p><p class='t'>four</p></section>\
            <section><div class='stick'><p class='inner'>g</p></div>\
            <p class='t'>five</p></section>",
    },
    Moving {
        name: "sticky items of flex and grid containers",
        css: ".flex{display:flex} .column{display:flex;flex-direction:column}\
            .grid{display:grid;grid-template-columns:40px 1fr} .stick{position:sticky;top:10%}\
            .low{position:sticky;bottom:2px} .port{height:60px;overflow:auto} p.k1{height:40px}\
            .clip{overflow:clip} div.k1{padding:3px} div.k2{overflow:hidden}",
        body: "<p class='t c'>one</p><div class='c'><div class='flex'><div class='stick'>a</div>\
            <p class='t'>two</p></div></div><div class='grid'><nav class='stick'><p>b</p></nav>\
            <div><p class='t'>three</p><p style='height:200px'></p></div></div>\
            <div class='port c'><div class='grid'><b class='stick'>c</b><p class='low t'>four</p>\
            </div><p style='height:90px'></p></div><section class='clip'><div class='column'>\
            <h3 class='stick'>d</h3><p class='t'>five</p></div><div class='grid'>\
            <i class='stick flex'>e</i><p>f</p></div></section><p style='height:900px'></p>",
    },
    Moving {
        name: "boxes that anchors in other parts of the page place",
        css: ".a{anchor-name:--a} i{position:absolute;left:anchor(--a right,1px)}\
            i{top:anchor(--a bottom,2px)} .w{width:anchor-size(--a width,9px);height:3px}\
            .scope{anchor-scope:--a} .cb{position:relative} .flex{display:flex}\
            p.k1{padding-top:12px} p.k2{display:none} div.k1{position:relative}\
            div.k2{anchor-name:--a}",
        body: "<p class='t c'>one</p><div class='cb'><p class='a t'>two</p><div><i>x</i></div>\
            </div><div class='c'><p class='t'>three</p><i class='w'>y</i></div>\
            <div class='flex'><p class='t'>four</p><div><p class='a'>z</p></div></div>\
            <div class='scope c'><p class='a t'>five</p><i>v</i></div><p class='t'>end</p>",
    },
];

/// How far the page and the boxes that scroll have scrolled. A layout keeps this, and a fresh
/// page has to be scrolled to the same place.
#[derive(Default)]
struct Scrolled {
    page: f32,
    ports: Vec<(NodeId, f32)>,
}

impl Scrolled {
    fn change(&mut self, page: &mut Page, random: &mut Random) {
        let offsets = [0.0, 5.0, 24.0, 130.0];
        self.page = random.pick(&offsets);
        for (_, offset) in &mut self.ports {
            *offset = random.pick(&offsets);
        }
        self.apply(&mut page.engine);
    }

    fn apply(&self, engine: &mut LayoutEngine) {
        engine.set_page_scroll(0.0, self.page);
        for &(port, y) in &self.ports {
            let fragment = engine.fragments().fragments_for_node(port)[0];
            let offset = PhysicalPoint { x: 0.0, y };
            engine.scroll_mut().set(fragment, offset);
        }
    }

    fn assert_fresh(&self, page: &Page, label: &str) {
        page.assert_fresh(label);
        let mut fresh = page.fresh_layout();
        self.apply(&mut fresh);
        for node in page.select("body *") {
            let engines = [&page.engine, &fresh];
            let [live, new] = engines.map(|engine| engine.client_rects(node));
            assert_eq!(live, new, "{label}: {node:?}");
            let [live, new] = engines.map(|engine| engine.bounding_client_rect(node));
            assert_eq!(live, new, "{label}: {node:?}");
        }
    }
}

/// Change a text or a class, and return what was done. Classes come up less often, because the
/// boxes in a restyled element are never reused.
pub(super) fn change_page(page: &mut Page, random: &mut Random) -> String {
    let changing = page.select(".c");
    if !changing.is_empty() && random.below(3) == 0 {
        let index = random.below(changing.len());
        let class = page.doc.attr(changing[index], &LocalName::from("class"));
        let names = class.unwrap_or("").split(' ').map(str::to_owned);
        let mut names: Vec<String> = names.filter(|name| !name.starts_with('k')).collect();
        names.push(random.pick(&["", "k1", "k2"]).to_owned());
        let class = names.join(" ");
        page.set_attr(changing[index], "class", &class);
        return format!("class {class:?} on {index}");
    }
    let texts = page.select(".t");
    let (index, edit) = (random.below(texts.len()), random.pick(&EDITS));
    let value = random.pick(VALUES);
    page.edit(texts[index], edit, value);
    format!("{edit:?} in {index}: {value:?}")
}

fn check_moving(name: &str, page: &mut Page) {
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let ports = page.select("#port, .port").into_iter();
    let mut scrolled = Scrolled {
        ports: ports.map(|port| (port, 0.0)).collect(),
        ..Scrolled::default()
    };
    for step in 0..80 {
        let done: Vec<String> = (0..=random.below(2))
            .map(|_| change_page(page, &mut random))
            .collect();
        page.layout();
        let label = format!("{name}, step {step}: {done:?}");
        scrolled.assert_fresh(page, &label);
        scrolled.change(page, &mut random);
    }
}

#[test]
fn moving_boxes_match_a_fresh_page() {
    for case in MOVING {
        check_moving(case.name, &mut Page::new(case.css, case.body));
    }
}

#[test]
fn a_changing_documentation_page_matches_a_fresh_page() {
    let css = format!(
        "{DOC_CSS} .src.k1{{height:40px}} .c.k2{{margin-top:7px}} section.k1{{position:relative}}"
    );
    let body = doc_page(5)
        .replace("<section>", "<section class='c'>")
        .replace("class='src'", "class='src c'");
    check_moving("documentation", &mut Page::new(&css, &body));
}

/// New boxes give the ones after them other ids, and the lists of boxes that wait for an ancestor
/// have to follow.
#[test]
fn boxes_that_wait_are_found_after_new_ones_came() {
    let mut page = Page::new(DOC_CSS, &doc_page(6));
    let (main, nav) = (page.only("main"), page.only("nav"));
    for step in 0..6 {
        let sections = page.select("section");
        // A restyle elsewhere needs a pass, and with a new row that gets a new box tree. In place
        // no box would get another id.
        page.set_attr(nav, "style", &format!("width:{}px", 90 + step));
        let new = page.create("p", "", "a new row with <i class='anchor'>one</i>");
        let before = sections[step % sections.len()];
        assert!(page.doc.insert_before(before, new));
        page.layout();
        page.assert_fresh("a new row");
        assert!(page.reused().0 >= 5, "step {step}: the sections are reused");
        if step % 2 == 0 {
            let last = page.doc.children(main).last().copied();
            page.doc.remove_node(last.expect("a section"));
            page.layout();
            page.assert_fresh("without the last section");
        }
    }
}

/// A child list edit in a body that kept no flow still patches the box tree and leaves the pass
/// to lay out the blocks around it, without building boxes.
fn patched_child_edit(css: &str, body: &str, op: &str) {
    let mut page = Page::new(css, body);
    let body_node = page.only("body");
    let children = page.doc.children(body_node);
    let new = page.create("p", "row", "row");
    match op {
        "append" => assert!(page.doc.append_child(body_node, new)),
        "start" => assert!(page.doc.insert_before(children[0], new)),
        "middle" => assert!(page.doc.insert_before(children[19], new)),
        "remove" => page.doc.remove_node(page.select("p")[5]),
        _ => unreachable!("{op}"),
    }
    let (builds, _) = page.work_of_layout();
    let (hits, misses) = page.reused();
    let label = format!("{css}: {op}");
    assert_eq!(builds, 0, "{label}");
    assert!(hits >= 30, "{label}: {hits} hits, {misses} misses");
    page.assert_fresh(&label);
}

#[test]
fn a_body_with_a_float_or_flex_patches_child_lists_without_building_boxes() {
    let rows = "<p class='row'>row</p>";
    let body = format!(
        "{}{}{}",
        rows.repeat(20),
        "<i class='f'></i>",
        rows.repeat(20)
    );
    for css in [
        "i.f{float:left;width:9px;height:10px}",
        "body{display:flex;flex-direction:column}",
        "body{display:grid}",
        "body{display:grid;grid-template-columns:1fr 1fr}",
    ] {
        for op in ["append", "start", "middle", "remove"] {
            patched_child_edit(css, &body, op);
            patched_child_edit(css, &body.replace("</p>", "</p>\n"), op);
        }
    }
}

/// Styles that depend on the place in the list make a second change next to the new rows.
#[test]
fn many_new_rows_and_a_restyled_row_before_them_build_no_boxes() {
    let rows = "<p class='row'>row</p>\n".repeat(40);
    for display in ["flex;flex-direction:column", "grid"] {
        let css = format!("body{{display:{display}}} p:last-child{{padding:3px}}");
        let mut page = Page::new(&css, &rows);
        let body = page.only("body");
        for _ in 0..100 {
            let new = page.create("p", "row", "row");
            assert!(page.doc.append_child(body, new));
        }
        let (builds, _) = page.work_of_layout();
        assert_eq!(builds, 0, "{display}");
        page.assert_fresh(display);
    }
}

/// Text in a flex or grid container is an item of its own.
#[test]
fn new_text_in_a_flex_or_grid_container_builds_the_boxes_again() {
    let rows = "<p class='row'>row</p>".repeat(40);
    for display in ["flex", "grid"] {
        let mut page = Page::new(&format!("body{{display:{display}}}"), &rows);
        let body = page.only("body");
        let text = page.doc.create_text("three");
        assert!(page.doc.append_child(body, text));
        let (builds, _) = page.work_of_layout();
        assert_eq!(builds, 1, "{display}");
        page.assert_fresh(display);
    }
}

/// A refusal after a patched change must build all boxes again, because the patched tree still has
/// layouts of boxes that are gone.
#[test]
fn a_refused_change_after_a_patch_builds_the_boxes_again() {
    let rows = "<p class='row'>row</p>".repeat(40);
    let css = "i.f{float:left;width:9px;height:10px}";
    let body = format!("{rows}<i class='f'></i><p id='s'>one <b>two</b></p>");
    let mut page = Page::new(css, &body);
    let (body_node, span) = (page.only("body"), page.only("#s"));
    let new = page.create("p", "row", "row");
    assert!(page.doc.append_child(body_node, new));
    let text = page.doc.create_text("three");
    assert!(page.doc.append_child(span, text));
    let (builds, _) = page.work_of_layout();
    assert_eq!(builds, 1, "the refusal builds the boxes");
    page.assert_fresh("a refused change after a patch");
}

/// A body with a flow lays its new child out in place and needs no pass.
#[test]
fn a_plain_body_still_lays_out_new_children_in_place() {
    let rows = "<p class='row'>row</p>".repeat(40);
    let mut page = Page::new("", &rows);
    let body = page.only("body");
    let new = page.create("p", "row", "row");
    assert!(page.doc.append_child(body, new));
    let (builds, _) = page.work_of_layout();
    assert_eq!(builds, 0);
    assert_eq!(page.reused(), (0, 0), "laid out in place");
    page.assert_fresh("a plain body");
}

/// A new row lays out itself and the boxes around it. Rules that can match other elements once the
/// list changed restyle them, but as they look the same after it their layouts stay.
#[test]
fn a_new_row_at_either_end_of_the_body_keeps_the_layouts_of_the_others() {
    for css in [
        "",
        "body:has(.gone) :is(.missing){color:red}",
        "body:has(.gone){color:red}",
        "body:empty{color:red}",
        "body > :first-child{color:red}",
        "body > :last-child{color:red}",
        ".missing ~ div, .missing + div{color:red}",
        "body > :nth-child(1000){color:red}",
    ] {
        let rows = "<div><p>one <b>two</b></p><p>three</p></div>".repeat(60);
        let mut page = Page::new(css, &format!("<div id=first></div>{rows}<div></div>"));
        let body = page.only("body");
        for at_start in [false, true] {
            let new = page.create("p", "", "a new row");
            let first = page.doc.children(body).first().copied();
            if at_start {
                assert!(page.doc.insert_before(first.expect("a row"), new));
            } else {
                assert!(page.doc.append_child(body, new));
            }
            let before = LAID_OUT.with(std::cell::Cell::get);
            page.layout();
            let laid_out = LAID_OUT.with(std::cell::Cell::get) - before;
            let label = format!("{css:?}, at the start: {at_start}");
            assert!(laid_out < 20, "{label}: {laid_out} boxes");
            page.assert_fresh(&label);
        }
    }
}
