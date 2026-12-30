// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A partial frame leaves everything outside of the damage as it is on screen. So every pixel in
//! which two full frames differ has to be in the area that is reported between them.

use serde_json::Value;

use crate::test_support::query_selector_id;
use crate::DomHandle;

const WIDTH: u32 = 400;
const HEIGHT: u32 = 300;
/// What PageScript adds around the area for the edges of what is in it. The area itself has to
/// name everything that is further out.
const PADDING: f64 = 8.0;
const RULES: &str = "body{margin:0;font:16px/20px monospace;color:#00f}p{margin:0}\
    #x{width:60px;height:20px}i,b{font-style:normal;font-weight:400}";

fn page(rules: &str, body: &str) -> DomHandle {
    let html = format!("<!doctype html><style>{RULES}{rules}</style><body>{body}");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom.pump_resource_messages();
    dom.resolve_layout();
    dom
}

fn turn_on(dom: &DomHandle, selector: &str) {
    dom.set_attribute(query_selector_id(dom, selector), "class", "on");
    dom.resolve_layout();
}

fn frame(dom: &DomHandle, scroll: i32) -> Vec<u8> {
    let scene = dom.render_scene_raw(0, scroll, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    image[image.len() - (WIDTH * HEIGHT * 4) as usize..].to_vec()
}

/// Left, top, right and bottom of the pixels that differ, from the corner of the screen. `None` if
/// both frames are the same.
fn difference(before: &[u8], after: &[u8]) -> Option<[f64; 4]> {
    let pixels = before.chunks_exact(4).zip(after.chunks_exact(4));
    let changed = pixels.enumerate().filter(|(_, (old, new))| old != new);
    let points = changed.map(|(index, _)| (index as u32 % WIDTH, index as u32 / WIDTH));
    points.fold(None, |bounds, (x, y)| {
        let (x, y) = (f64::from(x), f64::from(y));
        let [left, top, right, bottom] = bounds.unwrap_or([x, y, x, y]);
        Some([
            left.min(x),
            top.min(y),
            right.max(x + 1.0),
            bottom.max(y + 1.0),
        ])
    })
}

struct Frames {
    changed: Option<[f64; 4]>,
    /// The reported area: `[]`, or `[x, y, width, height]`, or `null` when the next frame has to
    /// be a full one.
    area: Value,
    has_layout: bool,
}

fn frames(dom: &DomHandle, scroll: i32, change: impl FnOnce(&DomHandle)) -> Frames {
    let before = frame(dom, scroll);
    change(dom);
    let summary: Value = serde_json::from_str(&dom.take_damage_summary()).expect("a summary");
    let after = frame(dom, scroll);
    Frames {
        changed: difference(&before, &after),
        area: summary["area"].clone(),
        has_layout: summary["layout"] != serde_json::json!([]),
    }
}

/// A layout always makes the whole page damage. A case that runs one would pass for that alone, and
/// not for what it is about.
fn assert_is_whole_page(name: &str, frames: &Frames) {
    assert!(!frames.has_layout, "{name}: this needs no layout");
    assert_eq!(frames.area, Value::Null, "{name}");
}

/// Asserts that the area holds all changed pixels, and is no larger than `share` of the screen, or
/// a full frame would pass every test.
fn assert_covers(name: &str, frames: &Frames, scroll: i32, share: f64) {
    let [left, top, right, bottom] = frames.changed.expect(name);
    let area: Vec<f64> = serde_json::from_value(frames.area.clone())
        .unwrap_or_else(|_| panic!("{name}: the whole page is damage"));
    let [x, y, width, height] = area[..] else {
        panic!(
            "{name}: no damage, but pixels changed: {:?}",
            frames.changed
        );
    };
    let y = y - f64::from(scroll);
    assert!(
        x - PADDING <= left
            && y - PADDING <= top
            && x + width + PADDING >= right
            && y + height + PADDING >= bottom,
        "{name}: {:?} changed, damage is {:?}",
        frames.changed,
        [x, y, x + width, y + height]
    );
    let screen = f64::from(WIDTH * HEIGHT);
    let covered = width * height / screen;
    assert!(covered <= share, "{name}: {covered} of the screen");
}

#[test]
fn the_area_holds_all_pixels_that_a_restyle_changes() {
    let cases = [
        (
            "one word of a text",
            "#x.on{color:red}",
            "<p>some <b id=x>bold</b> text",
            0.05,
        ),
        (
            "a word on two lines with a background",
            "#x.on{background:red}p{width:100px}",
            "<p>some <b id=x>words here</b> text",
            0.1,
        ),
        (
            "glyphs higher than their line",
            "#x{margin:60px 0;font-size:60px;line-height:10px;height:10px}#x.on{color:red}",
            "<div id=x>\u{c5}gjq</div>",
            0.4,
        ),
        (
            "text wider than its box",
            "#x{white-space:nowrap}#x.on{color:red}",
            "<div id=x>text much wider than its box</div>",
            0.2,
        ),
        (
            "vertical text",
            "#x{writing-mode:vertical-rl;margin:40px}#x.on{color:red}",
            "<div id=x>g\u{c5}</div>",
            0.1,
        ),
        (
            "a shadow that goes",
            "#x{margin:60px;box-shadow:30px 20px 10px 5px #000}#x.on{box-shadow:none}",
            "<div id=x></div>",
            0.3,
        ),
        (
            "a shadow that comes",
            "#x{margin:60px}#x.on{box-shadow:-30px -20px 10px 5px #000}",
            "<div id=x></div>",
            0.3,
        ),
        (
            "an outline far out",
            "#x{margin:60px;outline:3px solid;outline-offset:25px}#x.on{outline-color:red}",
            "<div id=x></div>",
            0.2,
        ),
        (
            "a shadow of text",
            "#x{text-shadow:40px 30px 2px}#x.on{color:red}",
            "<div id=x>text</div>",
            0.3,
        ),
        (
            "a thick line under text",
            "#x{text-decoration:underline;text-decoration-thickness:40px}#x.on{color:red}",
            "<div id=x>text</div>",
            0.3,
        ),
        (
            "a move",
            "#x{background:#0f0;transform:translate(0)}\
             #x.on{transform:translate(120px,90px) rotate(30deg)}",
            "<div id=x></div>",
            0.4,
        ),
        (
            "a move with content that sticks out",
            "#x{background:#0f0;transform:translate(0)}#x.on{transform:translate(50px,40px)}\
             i{display:block;width:90px;height:50px;background:#0ff}",
            "<div id=x><i></i></div>",
            0.3,
        ),
        (
            "a fade of content that is placed further out",
            "#x.on{opacity:.3}i{position:absolute;left:180px;top:160px}",
            "<div id=x>near<i>far</i></div>",
            0.5,
        ),
        (
            "a fade around a box that holds fixed content",
            "#x.on{opacity:.3}section{transform:translate(90px,70px)}\
             i{position:fixed;left:30px;top:20px}",
            "<div id=x>near<section><i>far</i></section></div>",
            0.5,
        ),
        (
            "a gray box",
            "#x{background:#0f0;filter:grayscale(0)}#x.on{filter:grayscale(1)}",
            "<div id=x></div>",
            0.05,
        ),
        (
            "a pseudo-element beside its element",
            "#x{position:relative}#x::after{content:'';position:absolute;left:120px;top:70px;\
             width:20px;height:20px;background:currentcolor}#x.on{color:red}",
            "<div id=x>text</div>",
            0.2,
        ),
        (
            "wide collapsed borders",
            "table{border-collapse:collapse}td{border:30px solid}#x.on{border-color:red}",
            "<table><tr><td>a<td id=x>b<td>c</table>",
            0.4,
        ),
        (
            "an element in perspective",
            "div{perspective:90px}#x{background:#0f0;transform:rotateY(40deg)}\
             #x.on{background:red}",
            "<div><p id=x></p></div>",
            0.05,
        ),
        (
            "an element with a perspective of its own",
            "#x{background:#0f0;transform:perspective(90px) rotateY(40deg)}\
             #x.on{background:red}",
            "<div id=x></div>",
            0.05,
        ),
        (
            "an element without a box",
            "#x{display:contents}#x.on{color:red}",
            "<p>some <b id=x>bold</b> text",
            0.15,
        ),
    ];
    for (name, rules, body, share) in cases {
        let dom = page(rules, body);
        let frames = frames(&dom, 0, |dom| turn_on(dom, "#x"));
        assert_covers(name, &frames, 0, share);
    }
}

#[test]
fn any_number_of_restyled_elements_makes_one_area() {
    for count in [1, 64, 1000] {
        let links = "<a>link</a>".repeat(count);
        let rules = "a{display:block}#x.on a{color:red}";
        let dom = page(rules, &format!("<div id=x>{links}</div>"));
        let frames = frames(&dom, 0, |dom| turn_on(dom, "#x"));
        assert_covers(&format!("{count} links"), &frames, 0, 0.3);
    }
}

#[test]
fn what_is_out_of_sight_is_no_damage() {
    let tall = "<div style='height:2000px'></div>";
    let rows = "<p>row</p>".repeat(100);
    let list = "div.list{overflow:auto;height:60px}#x.on{color:red}";
    let cases = [
        (
            "below the screen",
            "#x.on{color:red}",
            format!("{tall}<div id=x>text</div>"),
        ),
        (
            "many below the screen",
            "#x.on p{color:red}",
            format!("{tall}<div id=x>{rows}</div>"),
        ),
        (
            "scrolled out of a list",
            list,
            format!("<div class=list>{rows}<p id=x>row</p></div>"),
        ),
        (
            "content of a hidden box",
            "#x{visibility:hidden}#x.on{color:red}",
            "<div id=x>text</div>".to_owned(),
        ),
    ];
    for (name, rules, body) in cases {
        let dom = page(rules, &body);
        let frames = frames(&dom, 0, |dom| turn_on(dom, "#x"));
        assert_eq!(frames.changed, None, "{name}");
        assert_eq!(frames.area, serde_json::json!([]), "{name}");
    }
}

#[test]
fn a_change_without_a_certain_extent_is_damage_to_the_whole_page() {
    let cases = [
        (
            "the background of the page",
            "body.on{background:#fc0}",
            "<p>text",
            "body",
        ),
        (
            "a pseudo-element placed in the page",
            "#x::after{content:'';position:absolute;right:0;bottom:0;width:20px;height:20px;\
             background:currentcolor}#x.on{color:red}",
            "<div id=x>text</div>",
            "#x",
        ),
        (
            "a blurred element",
            "#x{background:#0f0;filter:blur(0)}#x.on{filter:blur(5px)}",
            "<div id=x></div>",
            "#x",
        ),
        (
            "an element in a blurred one",
            "div{filter:blur(5px)}#x.on{background:red}",
            "<div><p id=x></p></div>",
            "#x",
        ),
        (
            "an element under a blurred header",
            "#x{background:#0f0}#x.on{background:red}div{position:fixed;top:15px;left:0;\
             width:100%;height:40px;backdrop-filter:blur(9px)}",
            "<p id=x></p><div></div>",
            "#x",
        ),
    ];
    for (name, rules, body, changed) in cases {
        let dom = page(rules, body);
        let frames = frames(&dom, 0, |dom| turn_on(dom, changed));
        assert!(frames.changed.is_some(), "{name}");
        assert_is_whole_page(name, &frames);
    }
}

#[test]
fn a_blurred_header_elsewhere_leaves_the_area_small() {
    let rules = "#x{margin-top:200px}#x.on{color:red}\
        div{position:fixed;top:0;left:0;width:100%;height:40px;backdrop-filter:blur(9px)}";
    let dom = page(rules, "<div></div><p id=x>text</p>");
    let frames = frames(&dom, 0, |dom| turn_on(dom, "#x"));
    assert_covers("far from the header", &frames, 0, 0.05);
}

#[test]
fn the_area_follows_the_scroll_offset() {
    let cases = [
        ("in the page", "#x{margin-top:200px}"),
        ("sticky", "#x{position:sticky;top:30px}"),
        ("fixed", "#x{position:fixed;top:30px;left:40px}"),
    ];
    for (name, rules) in cases {
        let rules = format!("body{{height:2000px}}{rules}#x.on{{color:red;outline:9px solid}}");
        let dom = page(&rules, "<div id=x>text</div>");
        dom.set_page_scroll(0.0, 100.0);
        let frames = frames(&dom, 100, |dom| turn_on(dom, "#x"));
        assert_covers(name, &frames, 100, 0.1);
    }
}

#[test]
fn a_pinned_box_that_changes_before_a_scroll_needs_a_full_frame() {
    let rules = "body{height:2000px}#x{position:fixed;top:30px;box-shadow:20px 20px}\
        #x.on{box-shadow:none}";
    let dom = page(rules, "<div id=x>text</div>");
    let frames = frames(&dom, 0, |dom| {
        turn_on(dom, "#x");
        dom.set_page_scroll(0.0, 100.0);
    });
    assert_is_whole_page("a scroll after a change", &frames);
}

#[test]
fn text_that_moves_far_down_the_page_has_an_area() {
    let rules = "#x{margin-top:3000px;transform:translate(0)}#x.on{transform:translate(60px)}";
    let dom = page(
        rules,
        "<div id=x>text</div><div style='height:1000px'></div>",
    );
    dom.set_page_scroll(0.0, 2900.0);
    let frames = frames(&dom, 2900, |dom| turn_on(dom, "#x"));
    assert_covers("text far down", &frames, 2900, 0.1);
}

#[test]
fn a_list_covers_its_rows_only_where_they_show() {
    let rows = "<p>row</p>".repeat(100);
    let rules = "#x{overflow:auto;height:60px;margin:40px}#x.on p{color:red}";
    let dom = page(rules, &format!("<div id=x>{rows}</div>"));
    let list = query_selector_id(&dom, "#x");
    let scrolled = frames(&dom, 0, |dom| {
        assert!(dom.scroll_node_by(list, 0.0, 510.0));
    });
    assert_covers("scrolled", &scrolled, 0, 0.05);
    let recolored = frames(&dom, 0, |dom| turn_on(dom, "#x"));
    assert_covers("recolored", &recolored, 0, 0.05);
}

#[test]
fn changes_of_several_kinds_add_up() {
    let rows = "<p>row</p>".repeat(20);
    let rules = "div{overflow:auto;width:200px;height:60px}#x{margin-top:40px}#x.on{color:red}";
    let dom = page(
        rules,
        &format!("<div>{rows}</div><canvas width=20 height=20></canvas><p id=x>text</p>"),
    );
    let canvas = query_selector_id(&dom, "canvas");
    let red = [255, 0, 0, 255].repeat(400);
    assert!(dom.set_canvas_pixels(canvas, 20, 20, &red) >= 0);
    dom.resolve_layout();
    let lime = [0, 255, 0, 255].repeat(400);
    let drawn = frames(&dom, 0, |dom| {
        assert_eq!(dom.set_canvas_pixels(canvas, 20, 20, &lime), 0);
    });
    assert_covers("a canvas", &drawn, 0, 0.02);
    let all = frames(&dom, 0, |dom| {
        assert!(dom.scroll_node_by(query_selector_id(dom, "div"), 0.0, 50.0));
        assert_eq!(dom.set_canvas_pixels(canvas, 20, 20, &red), 0);
        turn_on(dom, "#x");
    });
    assert_covers("a list, a canvas and a text", &all, 0, 0.3);
}

#[test]
fn a_toggled_checkbox_is_damage_beside_what_it_restyles() {
    let rules = "input{position:absolute;left:200px;top:100px;width:30px;height:30px}\
        input:checked + p{color:red}#x{width:40px}";
    let dom = page(rules, "<input type=checkbox><p id=x>text</p>");
    let checkbox = query_selector_id(&dom, "input");
    let frames = frames(&dom, 0, |dom| {
        assert!(dom.set_checkbox_checked(checkbox, true));
        dom.resolve_layout();
    });
    assert_covers("a checkbox and its label", &frames, 0, 0.4);
}

#[test]
fn steps_between_two_frames_leave_nothing_behind() {
    let rules = "#x{background:#0f0;transform:translate(0)}#x.a{transform:translate(100px,60px)}\
        #x.b{transform:translate(20px,100px);background:red}";
    let dom = page(rules, "<div id=x>text</div>");
    let node = query_selector_id(&dom, "#x");
    for steps in [&["a", "b"][..], &["a"], &["", "b"], &[""]] {
        let frames = frames(&dom, 0, |dom| {
            for class in steps {
                dom.set_attribute(node, "class", class);
                dom.resolve_layout();
            }
        });
        assert_covers(&format!("{steps:?}"), &frames, 0, 0.4);
    }
}

#[test]
fn the_ticks_of_an_animation_have_an_area_although_they_leave_no_damage() {
    crate::style::cssom::init_style_prefs();
    let keyframes = "@keyframes fade{from{opacity:.2}to{opacity:.8}}\
        @keyframes slide{from{transform:translate(20px)}to{transform:translate(220px)}}";
    // An element that gets or loses its last transform needs a layout.
    // With one of its own, it keeps one when the animation ends.
    let base = "#x{background:#0f0;transform:translate(0)}";
    for name in ["fade", "slide"] {
        // `page` runs on the real clock, and a slow machine must not reach the end in there.
        let rules = format!("{keyframes}{base}#x{{animation:{name} 2000s linear}}");
        let dom = page(&rules, "<div id=x></div>");
        // Only the test moves the clock, or drawing a frame would do so too.
        // The resolves in `page` started the animation.
        dom.animating.set(false);
        let tick = |seconds: f64| {
            let mut doc = dom.doc_for_test().borrow_mut();
            let now = doc.last_resolve_now + seconds;
            doc.resolve_layout(now);
        };
        let running = frames(&dom, 0, |_| {
            tick(500.0);
            tick(500.0);
        });
        assert_covers(name, &running, 0, 0.05);
        let ended = frames(&dom, 0, |_| tick(2000.0));
        assert_covers(&format!("the end of {name}"), &ended, 0, 0.05);
        let idle = frames(&dom, 0, |_| tick(1.0));
        assert_eq!(idle.area, serde_json::json!([]), "{name}");
    }
}

#[test]
fn a_marked_read_hands_the_area_on() {
    let dom = page("#x.on{color:red}", "<div id=x>text</div>");
    let frames = frames(&dom, 0, |dom| {
        dom.paint_damage_mark();
        turn_on(dom, "#x");
        dom.paint_damage_since(0);
    });
    assert_covers("after a marked read", &frames, 0, 0.05);
}

#[test]
fn a_lost_selection_is_damage_beside_a_restyle() {
    let dom = page("#x.on{color:red}", "<p>selected</p><div id=x>text</div>");
    let text = query_selector_id(&dom, "p");
    assert!(dom.set_dom_selection(text, 0, text, 1));
    dom.resolve_layout();
    let frames = frames(&dom, 0, |dom| {
        dom.clear_dom_selection();
        turn_on(dom, "#x");
    });
    assert_is_whole_page("a lost selection", &frames);
}

#[test]
fn a_new_selection_is_damage_without_a_layout() {
    let dom = page("#x.on{color:red}", "<p>selected</p><div id=x>text</div>");
    let text = dom.child_ids(query_selector_id(&dom, "p"))[0];
    for restyles in [false, true] {
        let frames = frames(&dom, 0, |dom| {
            assert!(dom.set_dom_selection(text, u32::from(restyles), text, 4));
            if restyles {
                turn_on(dom, "#x");
            }
            dom.resolve_layout();
        });
        assert_is_whole_page("a new selection", &frames);
        assert!(frames.changed.is_some(), "the selection is painted");
    }
}

#[test]
fn the_oldest_style_of_a_node_is_found_in_any_order() {
    use crate::paint::damage::{in_node_order, oldest_index, oldest_style};
    use wave_dom::NodeId;
    let node = |index| NodeId::from_index(index).expect("a small index");
    let sorted = [(node(1), 10), (node(3), 30), (node(3), 31), (node(5), 50)];
    assert!(in_node_order(&sorted));
    assert_eq!(oldest_style(&sorted, None, node(3)), Some(&30));
    assert_eq!(oldest_style(&sorted, None, node(2)), None);
    let unsorted = [(node(5), 50), (node(3), 30), (node(1), 10), (node(3), 31)];
    assert!(!in_node_order(&unsorted));
    let index = oldest_index(&unsorted);
    assert_eq!(index, [(node(1), 2), (node(3), 1), (node(5), 0)]);
    assert_eq!(oldest_style(&unsorted, Some(&index), node(3)), Some(&30));
    assert_eq!(oldest_style(&unsorted, Some(&index), node(4)), None);
    assert_eq!(oldest_style::<u32>(&[], None, node(1)), None);
}

#[test]
fn a_walk_over_the_same_glyphs_in_another_node_reaches_as_far() {
    let dom = page(
        "#x.on{color:red}#y.on{color:red}",
        "<p><b id=x>bold</b><p><b id=y>bold</b>",
    );
    let first = frames(&dom, 0, |dom| turn_on(dom, "#x"));
    assert_covers("the first bold word", &first, 0, 0.05);
    let second = frames(&dom, 0, |dom| turn_on(dom, "#y"));
    assert_covers("the same word in another node", &second, 0, 0.05);
    let size = |frames: &Frames| {
        let area: Vec<f64> = serde_json::from_value(frames.area.clone()).expect("an area");
        (area[2], area[3])
    };
    assert_eq!(size(&first), size(&second), "the same glyphs reach as far");
}

#[test]
fn a_restyle_of_other_text_after_a_walk_is_no_larger() {
    let dom = page(
        "#x.on{color:red}#y{margin-top:120px}#y.on{color:red}",
        "<p><b id=x>bold</b> text<p id=y>other words</p>",
    );
    let first = frames(&dom, 0, |dom| turn_on(dom, "#x"));
    assert_covers("the first restyle", &first, 0, 0.05);
    let second = frames(&dom, 0, |dom| turn_on(dom, "#y"));
    assert_covers("a restyle of other text", &second, 0, 0.1);
    assert_ne!(first.area, second.area, "each text has its own area");
}
