// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A flush must only look at what changed: the snapshot of an inline SVG and the images that
//! styles name follow the page as if they were made anew, without reading the page for it.

use crate::svg_snapshot::SERIALIZATIONS;
use crate::test_support::query_selector_id;
use crate::wave_doc::{FLUSH_VISITS, LAYOUT_PASSES};
use crate::DomHandle;

const MONO: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSansMono.ttf");
const RED: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAIAAAACUFjqAAAAEklEQVR4nGP4z8CAB+GTG8HSALfKY52fTcuY\
     AAAAAElFTkSuQmCC";
const GREEN: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR42mNgaGAAAAEEAIFOCxQJAAAAAElFTkSuQmCC";
const RULES: &str = "body{margin:0;color:#00f;font:16px/20px monospace}svg{fill:currentColor}\
    #link:hover,.hot{color:red}.big{width:30px;height:30px}.wide{font-size:24px}\
    .thick path{stroke:#0f0;stroke-width:2}.faded path{opacity:.5}.gone{display:none}\
    .moved path{transform:translate(2px,2px)}.shown{overflow:visible}\
    .filled{--paint:#0ff}.none path{display:none}";
const BODY: &str = "<svg style='display:none'><symbol id=star viewBox='0 0 12 12'>\
    <path id=shape d='M0 0h12v12z'/></symbol><symbol id=spare viewBox='0 0 12 12'>\
    <path d='M0 0h12v3z'/></symbol></svg>\
    <div id=outer><a id=link>text <svg id=icon width=12 height=12 viewBox='0 0 12 12'>\
    <path id=mark d='M1 1h9v9z'/></svg></a>\
    <svg id=em width=1em height=1em viewBox='0 0 12 12'><path d='M0 0h12v12z'/></svg>\
    <svg id=user width=12 height=12><use id=ref href='#star'/></svg>\
    <svg id=later width=12 height=12><use href='#late'/></svg>\
    <svg id=var width=12 height=12><path fill='var(--paint, #ff0)' d='M0 0h12v12z'/></svg>\
    <svg id=vw width=90 height=12><rect width='10vw' height=12 /></svg>\
    <p id=box>box</p></div>";

fn laid_out(body: &str, width: u32) -> DomHandle {
    let html = format!(
        "<!doctype html><style>{RULES}.one{{background:url(data:image/png;base64,{RED})}}\
         .two{{background:url(data:image/png;base64,{GREEN})}}</style>{body}"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(width, 300);
    settle(&dom);
    dom
}

fn page(id: &str, name: &str, value: &str) -> DomHandle {
    let with = format!("id={id} {name}='{value}'");
    let body = BODY.replace(&format!("id={id} "), &format!("{with} "));
    laid_out(
        &body.replace(&format!("id={id}>"), &format!("{with}>")),
        300,
    )
}

fn settle(dom: &DomHandle) {
    dom.resolve_layout();
    dom.pump_resource_messages();
    dom.resolve_layout();
}

fn set(dom: &DomHandle, id: &str, name: &str, value: &str) {
    let node = query_selector_id(dom, &format!("#{id}"));
    assert!(dom.set_attribute(node, name, value), "{id} {name}={value}");
    settle(dom);
}

type Rects = Vec<(f32, f32, f32, f32)>;

/// What the page shows, with the rects of all elements that a case changes. Two pages with the
/// same markup number their nodes alike, so the bytes can be compared.
fn view(dom: &DomHandle) -> (Vec<u8>, Vec<Rects>) {
    let ids = ["outer", "link", "icon", "mark", "em", "user", "box"];
    let rects = ids.map(|id| dom.test_client_rects(query_selector_id(dom, &format!("#{id}"))));
    (dom.render_scene(0, 0, 0, 0, false, true), rects.to_vec())
}

#[test]
fn every_change_of_an_icon_or_a_background_matches_a_fresh_page() {
    let plain = view(&page("outer", "class", ""));
    let cases = [
        ("link", "class", "hot"),
        ("outer", "class", "hot"),
        ("icon", "class", "hot"),
        ("link", "class", "thick"),
        ("link", "class", "faded"),
        ("link", "class", "moved"),
        ("link", "class", "none"),
        ("outer", "class", "filled"),
        ("outer", "class", "wide"),
        ("icon", "class", "big"),
        ("icon", "class", "gone"),
        ("icon", "class", "shown"),
        ("link", "class", "gone"),
        ("icon", "width", "30"),
        ("icon", "viewBox", "0 0 6 6"),
        ("mark", "d", "M0 0h6v6z"),
        ("mark", "fill", "#0f0"),
        ("shape", "d", "M0 0h6v12z"),
        ("shape", "fill", "#0f0"),
        ("ref", "href", "#spare"),
        ("ref", "href", "#nothing"),
        ("box", "class", "one"),
        ("box", "class", "two"),
    ];
    for (id, name, value) in cases {
        let live = page("outer", "class", "");
        set(&live, id, name, value);
        let fresh = view(&page(id, name, value));
        assert!(view(&live) == fresh, "{name}={value} on {id}");
        if name == "class" {
            assert!(fresh != plain || value == "shown", "{value} on {id} shows");
            set(&live, id, name, "");
            assert!(view(&live) == plain, "{value} off {id}");
        }
    }
}

#[test]
fn a_background_can_change_to_another_image_and_back() {
    let live = page("box", "class", "one");
    for value in ["two", "one", "", "two"] {
        set(&live, "box", "class", value);
        assert!(
            view(&live) == view(&page("box", "class", value)),
            "{value:?}"
        );
    }
}

#[test]
fn a_reference_follows_the_id_that_it_names() {
    let late = || laid_out(&BODY.replace("id=spare", "id=late"), 300);
    let live = page("outer", "class", "");
    let plain = view(&live);
    set(&live, "spare", "id", "late");
    let found = view(&live);
    assert!(found == view(&late()), "a new id is found");
    assert!(found != plain, "the borrowed shape shows");
    set(&live, "late", "id", "spare");
    assert!(view(&live) == plain, "a lost id leaves nothing");
}

#[test]
fn a_reference_follows_a_shape_that_is_taken_out_of_it() {
    let live = page("outer", "class", "");
    let plain = view(&live);
    assert!(live.remove_node(query_selector_id(&live, "#shape")));
    settle(&live);
    let emptied = view(&live);
    assert!(emptied != plain, "the shape was there");
    // The reference still clips to its symbol, which a scene records even if nothing is in it.
    // So this is not the scene of a reference to nothing.
    assert!(emptied == view(&page("shape", "d", "")));
}

#[test]
fn lengths_in_an_icon_follow_the_viewport() {
    let live = laid_out(BODY, 300);
    live.set_viewport(500, 300);
    settle(&live);
    assert!(view(&live) == view(&laid_out(BODY, 500)));
}

#[test]
fn a_hovered_link_recolors_its_icon_without_layout() {
    let live = page("outer", "class", "");
    let plain = view(&live);
    let link = query_selector_id(&live, "#link");
    let (x, y, ..) = live.test_client_rects(link)[0];
    live.take_damage_summary();
    let before = LAYOUT_PASSES.get();
    assert!(live.set_hover_at(x + 5.0, y + 5.0));
    live.resolve_layout();
    let summary: serde_json::Value =
        serde_json::from_str(&live.take_damage_summary()).expect("damage summary");
    let icon = query_selector_id(&live, "#icon");
    let painted = summary["paint"].as_array().expect("paint ids");
    assert!(painted.contains(&icon.into()), "{summary}");
    let hovered = view(&live);
    assert!(live.set_hover_at(5.0, 290.0));
    assert!(view(&live) == plain);
    assert_eq!(LAYOUT_PASSES.get() - before, 0);
    assert!(hovered == view(&page("link", "class", "hot")));
}

#[test]
fn styles_of_what_an_icon_holds_need_no_layout() {
    let live = page("outer", "class", "");
    for (id, class) in [
        ("link", "hot"),
        ("outer", "hot"),
        ("link", "thick"),
        ("link", "faded"),
        ("link", "moved"),
        ("link", "none"),
    ] {
        for value in [class, ""] {
            let before = LAYOUT_PASSES.get();
            set(&live, id, "class", value);
            assert_eq!(LAYOUT_PASSES.get() - before, 0, "{value:?} on {id}");
        }
    }
}

#[test]
fn a_new_color_reads_neither_the_page_nor_the_other_icons() {
    let row = |index: usize| {
        format!(
            "<p><a id=a{index}><svg width=12 height=12 viewBox='0 0 12 12'><path d='M0 0h12v9z'/>\
             </svg>link</a><b>b</b><i>i</i><b>b</b><i>i</i><b>b</b><i>i</i></p>"
        )
    };
    let rows: String = (0..200).map(row).collect();
    let dom = laid_out(&format!("<div><p id=plain>plain</p></div>{rows}"), 300);
    let cost = |id: &str, name: &str, value: &str| {
        let node = query_selector_id(&dom, id);
        let before = (SERIALIZATIONS.get(), FLUSH_VISITS.get());
        assert!(dom.set_attribute(node, name, value));
        dom.resolve_layout();
        let visits = FLUSH_VISITS.get() - before.1;
        assert!(
            visits < 60,
            "{name}={value} on {id} looks at {visits} nodes"
        );
        SERIALIZATIONS.get() - before.0
    };
    assert_eq!(cost("#plain", "class", "hot"), 0);
    assert_eq!(cost("#plain", "data-x", "1"), 0);
    assert_eq!(cost("#a7", "class", "hot"), 1, "only the icon in the link");
    assert_eq!(cost("#a7", "class", ""), 1);
}

/// Hover two items in turn and take a frame of each. This returns the damage and how many nodes
/// were looked at from the event to the end of the frame. A sticky box holds the page, as in apps.
fn hovers(elements: usize, rules: &str) -> Vec<(usize, String)> {
    let rows = "<p><b>b</b><i>i</i><u>u</u></p>".repeat(elements / 4);
    let body = format!(
        "<style>.item{{height:20px}}.item:hover{{color:red}}{rules}</style>\
         <div style='position:sticky;top:0'><div class=item>one</div><div class=item>two</div>\
         <section>{rows}</section></div>"
    );
    let dom = laid_out(&body, 300);
    dom.set_animation_events_requested(true);
    let frame = || {
        dom.resolve_layout();
        let damage = dom.take_damage_summary();
        let scene = dom.render_scene_clip(0, 0, 300, 40, false, true, false);
        assert!(!scene.is_empty());
        let pinned = dom.pinned_rects().expect("the sticky box");
        assert_eq!(pinned.len(), 5);
        damage
    };
    frame();
    let hovers = [5.0, 25.0, 5.0].map(|y| {
        let before = FLUSH_VISITS.get();
        assert!(dom.set_hover_at(5.0, y));
        let damage = frame();
        (FLUSH_VISITS.get() - before, damage)
    });
    hovers.to_vec()
}

#[test]
fn a_hover_costs_the_same_on_any_page_until_its_frame_is_done() {
    let small = hovers(2_000, "");
    for (visits, damage) in &small {
        assert!((1..40).contains(visits), "{visits} nodes");
        assert!(damage.contains("\"area\":[") && !damage.contains("\"area\":[]"));
    }
    assert_eq!(small, hovers(8_000, ""));
}

/// How many nodes are looked at when a box with `style` around `elements` starts to fade.
/// The content is in a `<section>`, which holds boxes that are placed in it.
fn visits_per_fade(elements: usize, style: &str) -> usize {
    let rows = "<p><b>b</b><i>i</i><u>u</u></p>".repeat(elements / 4);
    let dom = laid_out(
        &format!(
            "<style>#box{{opacity:.9;{style}}}#box.on{{opacity:.5}}</style>\
             <div id=box><section style='will-change:transform'>{rows}</section></div>"
        ),
        300,
    );
    let node = query_selector_id(&dom, "#box");
    let before = FLUSH_VISITS.get();
    assert!(dom.set_attribute(node, "class", "on"));
    dom.resolve_layout();
    FLUSH_VISITS.get() - before
}

#[test]
fn a_fade_does_not_read_what_is_in_the_box() {
    // The first box is most of the screen, and the second one is small but its content is held.
    // Both are right without a look at any of the rows.
    for style in ["", "height:20px"] {
        let small = visits_per_fade(2_000, style);
        assert!(small < 40, "{small} nodes with {style:?}");
        assert_eq!(small, visits_per_fade(8_000, style), "{style:?}");
    }
}

#[test]
fn links_that_fade_together_do_not_order_the_page_on_every_frame() {
    for (visits, _) in hovers(2_000, ".item{transition:color 9s}") {
        assert!(visits < 100, "{visits} nodes");
    }
}

fn visits(run: impl FnOnce()) -> usize {
    let before = FLUSH_VISITS.get();
    run();
    FLUSH_VISITS.get() - before
}

#[test]
fn a_load_looks_for_resources_only_in_elements_that_can_name_some() {
    let html = format!(
        "<!doctype html>{}<img src=/a.png>",
        "<p>b</p>".repeat(1_000)
    );
    let looked_at = visits(|| {
        DomHandle::new(&html, "https://test.example/");
    });
    assert!((1..10).contains(&looked_at), "{looked_at} nodes");
}

#[test]
fn a_font_that_arrives_restyles_no_element() {
    let rules = "<style>@font-face{font-family:arriving-face;src:url(/arriving.ttf)}\
        p,b{font:20px arriving-face,serif}</style>";
    let rows = "<p>row</p>".repeat(1_000);
    let dom = laid_out(&format!("{rules}<b id=box>iii</b>{rows}"), 300);
    let width = || dom.test_client_rects(query_selector_id(&dom, "#box"))[0].2;
    let fallback = width();
    let looked_at = visits(|| {
        assert!(dom.deliver_resource(1, MONO.to_vec()));
        settle(&dom);
    });
    assert!(looked_at < 60, "{looked_at} nodes");
    assert!(
        (width() - fallback).abs() > 1.0,
        "the text has the new font"
    );
}

#[test]
fn a_clip_of_the_screen_shapes_no_text_around_it() {
    let dom = laid_out(&"<p>text</p>".repeat(400), 300);
    let shaped = || dom.doc.borrow().layout.fragments().text_bytes();
    dom.render_scene(0, 0, 0, 0, false, true);
    let screen = shaped();
    for y in [0, 100, 260] {
        dom.render_scene_clip(0, y, 300, 40, false, true, false);
        assert_eq!(shaped(), screen, "a clip at {y}");
    }
    dom.render_scene_clip(0, 3_000, 300, 40, false, true, true);
    assert!(shaped() > screen, "a clip far down has its text");
}
