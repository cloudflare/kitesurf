// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pages repeat a few icons thousands of times. Equal ones share one picture, which nobody can
//! tell from pictures of their own, and a change only costs what it touches.

use std::sync::Arc;

use super::form_control_baseline::deliver_ahem;
use crate::svg_snapshot::{SERIALIZATIONS, TREES};
use crate::test_support::query_selector_id;
use crate::wave_doc::FLUSH_VISITS;
use crate::DomHandle;

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const RULES: &str = "body{margin:0;color:#00f}p{margin:0;height:20px}svg{fill:currentColor}\
    a:hover,.hot{color:red}.gone{display:none}";
const CHECK: &str = "<g><path d='M1 1h9v9z'/></g><circle cx=6 cy=6 r=2 />";
const CROSS: &str = "<path d='M0 0h12v3z'/>";

fn page(body: &str) -> DomHandle {
    let html = format!("<!DOCTYPE html><style>{RULES}</style>{body}");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(300, 300);
    dom.resolve_layout();
    dom
}

fn icon(attributes: &str, content: &str) -> String {
    format!("<svg width=12 height=12 viewBox='0 0 12 12' {attributes}>{content}</svg>")
}

/// Rows whose icons differ in all that does not show.
/// Those of real lists do.
fn rows(count: usize, content: &str) -> String {
    let row = |index: usize| {
        let names = format!("class='icon n{index}' aria-label='{index}' data-n={index}");
        let content = format!("<title id=t{index}>{index}</title>{content}");
        format!("<p id=p{index}><a>{}</a></p>", icon(&names, &content))
    };
    (0..count).map(row).collect()
}

fn id(dom: &DomHandle, name: &str) -> u32 {
    query_selector_id(dom, &format!("#{name}"))
}

fn set(dom: &DomHandle, name: &str, attribute: &str, value: &str) {
    assert!(dom.set_attribute(id(dom, name), attribute, value));
}

fn draw(dom: &DomHandle) -> Vec<u8> {
    dom.render_scene(0, 0, 0, 0, false, true)
}

fn counts(dom: &DomHandle) -> (usize, usize) {
    dom.doc_for_test().borrow().svgs.counts()
}

/// How many SVGs were serialized, how many pictures were parsed and how many nodes were looked at
/// by `change` and the frame after it.
fn cost(dom: &DomHandle, change: impl FnOnce(&DomHandle)) -> (usize, usize, usize) {
    let before = (SERIALIZATIONS.get(), TREES.get(), FLUSH_VISITS.get());
    change(dom);
    draw(dom);
    (
        SERIALIZATIONS.get() - before.0,
        TREES.get() - before.1,
        FLUSH_VISITS.get() - before.2,
    )
}

fn append_row(dom: &DomHandle) {
    let row = dom.create_element("p");
    let svg = dom.create_element_ns(SVG_NS, "svg");
    let title = dom.create_element_ns(SVG_NS, "title");
    let path = dom.create_element_ns(SVG_NS, "path");
    for (name, value) in [("width", "12"), ("height", "12"), ("viewBox", "0 0 12 12")] {
        assert!(dom.set_attribute(svg, name, value));
    }
    assert!(dom.set_attribute(path, "d", "M0 0h12v3z"));
    assert!(dom.append_child_node(svg, title));
    assert!(dom.append_child_node(svg, path));
    assert!(dom.append_child_node(row, svg));
    assert!(dom.append_child_node(query_selector_id(dom, "body"), row));
}

#[test]
fn equal_icons_are_parsed_once_and_serialized_once_each() {
    let before = (SERIALIZATIONS.get(), TREES.get());
    let dom = page(&rows(2_000, CHECK));
    assert_eq!(SERIALIZATIONS.get() - before.0, 2_000);
    assert_eq!(TREES.get() - before.1, 0, "nothing draws them yet");
    draw(&dom);
    assert_eq!(TREES.get() - before.1, 1);
    assert_eq!(counts(&dom), (2_000, 1));
}

#[test]
fn an_icon_far_from_the_screen_is_not_parsed() {
    let far = format!(
        "<div style='height:9000px'></div><p>{}</p>",
        icon("", CROSS)
    );
    let dom = page(&format!("{}{far}", rows(1, CHECK)));
    let before = TREES.get();
    draw(&dom);
    assert_eq!(TREES.get() - before, 1);
    dom.render_scene(0, 8_900, 0, 0, false, true);
    assert_eq!(TREES.get() - before, 2, "it is close now");
}

#[test]
fn a_new_row_costs_the_same_on_a_long_page() {
    let dom = page(&rows(2_000, CROSS));
    draw(&dom);
    let (serialized, parsed, visited) = cost(&dom, append_row);
    assert_eq!((serialized, parsed), (1, 0));
    assert!(visited < 200, "looked at {visited} nodes");
}

#[test]
fn a_hovered_icon_gets_a_picture_that_goes_with_it() {
    let dom = page(&rows(200, CHECK));
    let plain = draw(&dom);
    let hover = |x: f32, y: f32| cost(&dom, |dom| assert!(dom.set_hover_at(x, y)));
    let (serialized, parsed, visited) = hover(6.0, 10.0);
    assert_eq!((serialized, parsed), (1, 1));
    assert!(visited < 60, "looked at {visited} nodes");
    assert_eq!(counts(&dom), (200, 2));
    assert!(draw(&dom) != plain, "it is red");
    hover(250.0, 10.0);
    assert_eq!(counts(&dom), (200, 1));
    assert!(draw(&dom) == plain);
}

#[test]
fn a_picture_goes_with_the_last_icon_that_shows_it() {
    let dom = page(&format!(
        "{}<p id=other>{}</p>",
        rows(2, CHECK),
        icon("", CROSS)
    ));
    assert_eq!(counts(&dom), (3, 2));
    assert!(dom.remove_node(id(&dom, "p0")));
    dom.resolve_layout();
    assert_eq!(counts(&dom), (2, 2));
    let last = query_selector_id(&dom, "#p1 svg");
    assert!(dom.set_attribute(last, "class", "gone"));
    dom.resolve_layout();
    assert_eq!(counts(&dom), (1, 1), "a hidden icon has none");
    assert!(dom.remove_node(id(&dom, "other")));
    assert_eq!(counts(&dom), (0, 0));
    assert!(dom.set_attribute(last, "class", ""));
    dom.resolve_layout();
    assert_eq!(counts(&dom), (1, 1));
}

#[test]
fn a_change_of_one_icon_leaves_its_equals_alone() {
    let icons = |first: &str| {
        let first = CHECK.replace("d=", &format!("id=mark {first} d="));
        format!("<p>{}</p>{}", icon("", &first), rows(3, CHECK))
    };
    let dom = page(&icons("fill=blue"));
    let plain = draw(&dom);
    set(&dom, "mark", "fill", "lime");
    let changed = draw(&dom);
    assert!(changed != plain);
    assert!(changed == draw(&page(&icons("fill=lime"))));
    set(&dom, "mark", "fill", "blue");
    assert!(draw(&dom) == plain);
}

#[test]
fn what_is_in_an_icon_is_found_at_its_own_place() {
    let dom = page(&rows(3, CHECK));
    let rect = |selector: &str| dom.test_get_inline_aware_rect(query_selector_id(&dom, selector));
    for (index, name) in ["#p0 svg", "#p1 svg", "#p2 svg"].iter().enumerate() {
        let (x, y, ..) = rect(name);
        let top = index as f32 * 20.0;
        assert!((top..top + 20.0).contains(&y), "{name} is at {y}");
        let near = |got: (f32, f32, f32, f32), want: (f32, f32, f32, f32)| {
            let off = [
                got.0 - want.0,
                got.1 - want.1,
                got.2 - want.2,
                got.3 - want.3,
            ];
            assert!(
                off.iter().all(|off| off.abs() < 0.1),
                "{name}: {got:?}, {want:?}"
            );
        };
        near(rect(&format!("{name} g")), (x + 1.0, y + 1.0, 9.0, 9.0));
        near(rect(&format!("{name} path")), (x + 1.0, y + 1.0, 9.0, 9.0));
        near(
            rect(&format!("{name} circle")),
            (x + 4.0, y + 4.0, 4.0, 4.0),
        );
    }
}

#[test]
fn a_style_in_an_icon_still_finds_the_names_that_it_selects() {
    let content =
        "<style>.big path{fill:lime}[data-n='1'] path{fill:red}</style><path d='M0 0h9v9z'/>";
    let named = |names: &str| draw(&page(&icon(names, content)));
    let plain = named("");
    let big = named("class=big");
    let first = named("data-n=1");
    assert!(plain != big && plain != first && big != first);
}

#[test]
fn icons_from_a_sprite_follow_it_through_any_flush() {
    let sheet = |shape: &str| {
        format!(
            "<svg style='display:none'><symbol id=star viewBox='0 0 12 12'><g id=held>{shape}</g>\
             </symbol></svg>"
        )
    };
    let uses = rows(300, "<use href='#star'/>");
    let emptied = draw(&page(&format!("{}{uses}", sheet("<path id=shape />"))));
    let flushes: [fn(&DomHandle); 3] = [
        |_| {},
        |dom| dom.flush_styles(),
        |dom| {
            assert_eq!(
                dom.svg_matrix(query_selector_id(dom, "#p0 svg"), true)
                    .len(),
                6
            )
        },
    ];
    for flush in flushes {
        let dom = page(&format!(
            "{}{uses}",
            sheet("<path id=shape d='M0 0h9v9z'/>")
        ));
        assert!(draw(&dom) != emptied);
        assert_eq!(counts(&dom), (300, 1), "the sheet itself has no picture");
        let (serialized, parsed, _) = cost(&dom, |dom| {
            assert!(dom.remove_node(id(dom, "shape")));
            flush(dom);
        });
        assert_eq!((serialized, parsed), (300, 1));
        assert!(draw(&dom) == emptied);
    }
}

#[test]
fn a_matrix_needs_no_picture_of_the_chart_around_it() {
    let dom = page("<svg id=chart width=200 height=100 viewBox='0 0 100 50'><g id=axis /></svg>");
    draw(&dom);
    let axis = id(&dom, "axis");
    let (serialized, parsed, _) = cost(&dom, |dom| {
        for _ in 0..300 {
            let tick = dom.create_element_ns(SVG_NS, "rect");
            assert!(dom.set_attribute(tick, "width", "5"));
            assert!(dom.set_attribute(tick, "height", "5"));
            assert!(dom.append_child_node(axis, tick));
            assert_eq!(dom.svg_matrix(tick, true)[..4], [2.0, 0.0, 0.0, 2.0]);
        }
    });
    assert_eq!((serialized, parsed), (1, 1), "only the frame draws it");
}

#[test]
fn a_matrix_follows_the_size_of_its_svg() {
    let chart = |width: &str| {
        format!("<svg id=chart width={width} viewBox='0 0 100 50'><g id=axis>{CROSS}</g></svg>")
    };
    let dom = page(&chart("200"));
    draw(&dom);
    let axis = id(&dom, "axis");
    assert_eq!(dom.svg_matrix(axis, false)[0], 2.0);
    for (width, scale) in [("300", 3.0), ("10em", 1.6), ("100", 1.0)] {
        set(&dom, "chart", "width", width);
        let got = dom.svg_matrix(axis, false)[0];
        assert!((got - scale).abs() < 1e-3, "{width}: {got}");
        assert!(draw(&dom) == draw(&page(&chart(width))), "{width}");
    }
}

#[test]
fn a_new_font_only_reaches_pictures_with_text() {
    let text = "<text y=10 font-family=Ahem font-size=10>a</text>";
    let sheet = format!("<svg style='display:none'><symbol id=star>{CROSS}</symbol></svg>");
    let uses = rows(20, "<use href='#star'/>");
    let icons = rows(20, CHECK);
    let dom = page(&format!("<p>{}</p>{sheet}{uses}{icons}", icon("", text)));
    let plain = draw(&dom);
    let (serialized, parsed, _) = cost(&dom, deliver_ahem);
    assert_eq!((serialized, parsed), (1, 1));
    assert!(draw(&dom) != plain, "the letter has the new shape");
}

#[test]
fn svgs_with_images_do_not_share_a_picture() {
    let mut dom =
        page("<p><svg id=a width=12 height=12><image href=x.png width=8 height=8 /></svg></p>");
    assert!(dom.deliver_resource(1, png()));
    assert!(dom.set_history_url("https://other.example/"));
    let svg = dom.create_element_ns(SVG_NS, "svg");
    let image = dom.create_element_ns(SVG_NS, "image");
    for (name, value) in [("width", "12"), ("height", "12")] {
        assert!(dom.set_attribute(svg, name, value));
    }
    for (name, value) in [("href", "x.png"), ("width", "8"), ("height", "8")] {
        assert!(dom.set_attribute(image, name, value));
    }
    assert!(dom.append_child_node(svg, image));
    assert!(dom.append_child_node(query_selector_id(&dom, "body"), svg));
    assert!(dom.deliver_resource(2, png()));
    draw(&dom);
    let doc = dom.doc_for_test().borrow();
    let roots = doc.query_selector_all(doc.root(), "svg").expect("svg");
    assert_eq!(roots.len(), 2);
    let trees: Vec<_> = roots
        .iter()
        .filter_map(|&root| doc.svgs.tree(root))
        .collect();
    assert_eq!(trees.len(), 2);
    assert!(!Arc::ptr_eq(trees[0], trees[1]));
}

fn png() -> Vec<u8> {
    crate::paint::png_fast::encode_png_rgba(&[255u8; 8 * 8 * 4], 8, 8).expect("the PNG encodes")
}
