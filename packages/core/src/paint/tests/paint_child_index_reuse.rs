// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::test_support::query_selector_id;
use crate::DomHandle;

const WIDTH: u32 = 400;
const HEIGHT: u32 = 300;
const STYLE: &str = "body{margin:0;background:#fff;color:#000;font:12px/16px monospace}\
p{margin:0 0 4px;padding:0 4px}ul{margin:0 0 4px;padding-left:16px}\
.sh{display:inline-block;box-shadow:0 0 6px #000}.ol{display:inline-block;outline:2px solid #06c}\
.tr{display:inline-block;transform:translate(4px,2px)}.st{position:sticky;top:0;background:#eee}\
.bleed{display:block;height:4px;box-shadow:0 0 300px 80px #000}";
const FILLER: &str = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod";
const FILLER_SHORT: &str = "lorem ipsum dolor sit amet consectetur";

fn render(dom: &DomHandle, y: i32) -> Vec<u8> {
    dom.render_scene_raw(0, y, 0, 0, false, false)
}

fn open(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom
}

fn mixed_page() -> String {
    let mut body = String::from("<div class=st>sticky</div><div class=bleed></div>");
    let spans = [("sh", "shadow"), ("ol", "outline"), ("tr", "transform")];
    for i in 0..150 {
        body.push_str(&format!("<p>paragraph {i} {FILLER}</p>"));
        if let Some((class, label)) = spans.get(i % 6) {
            let span = format!("<p><span class={class}>{label}</span> {FILLER_SHORT}</p>");
            body.push_str(&span);
        } else if i % 6 == 3 {
            body.push_str(
                "<ul><li>one lorem ipsum dolor sit amet consectetur</li>\
                 <li>two lorem ipsum dolor sit amet consectetur</li>\
                 <ul><li>nested lorem ipsum dolor sit amet</li></ul></ul>",
            );
        }
    }
    format!("<!doctype html><style>{STYLE}</style>{body}")
}

fn plain_page() -> String {
    let mut body = String::new();
    for i in 0..240 {
        body.push_str(&format!("<p id=p{i}>paragraph {i} {FILLER}</p>"));
    }
    format!("<!doctype html><style>{STYLE}</style>{body}")
}

fn set_index_builds(dom: &DomHandle, value: u32) {
    let mut doc = dom.doc_for_test().borrow_mut();
    doc.plan_style_cache.as_mut().unwrap().index_builds = value;
}
fn index_builds(dom: &DomHandle) -> Option<u32> {
    let doc = dom.doc_for_test().borrow();
    doc.plan_style_cache.as_ref().map(|c| c.index_builds)
}

#[test]
fn scroll_reshape_matches_a_fresh_index() {
    let html = mixed_page();
    let (kept, fresh) = (open(&html), open(&html));
    let mut steps: Vec<i32> = (1..=30).map(|step| step * 120).collect();
    steps.extend((0..30).rev().map(|step| step * 120));
    for y in steps {
        let walked = render(&kept, y);
        fresh.doc_for_test().borrow_mut().clear_plan_style_cache();
        let fresh_scene = render(&fresh, y);
        assert!(!walked.is_empty(), "empty scene at scroll {y}");
        assert_eq!(walked, fresh_scene, "scene differs at scroll {y}");
    }
}

#[test]
fn plain_scroll_reshape_builds_the_index_once() {
    let dom = open(&plain_page());
    let _ = render(&dom, 120);
    set_index_builds(&dom, 100);
    for step in 2..=30 {
        let _ = render(&dom, step * 120);
    }
    assert_eq!(index_builds(&dom), Some(100), "reshape rebuilt it");
}

#[test]
fn paint_property_changes_keep_the_index_and_match_a_fresh_page() {
    let html = plain_page();
    let kept = open(&html);
    let _ = render(&kept, 0);
    set_index_builds(&kept, 100);
    for (selector, style) in [
        ("#p0", "color:#c00"),
        ("#p1", "background-color:#0c0"),
        ("#p2", "border-radius:6px"),
        ("#p3", "outline:2px solid #06c"),
        ("#p4", "box-shadow:0 0 6px #000"),
        ("#p5", "text-shadow:1px 1px #000"),
        ("#p6", "text-decoration:underline"),
    ] {
        let node = query_selector_id(&kept, selector);
        assert!(
            kept.set_attribute(node, "style", style),
            "{selector} {style}"
        );
        let walked = render(&kept, 0);
        let fresh = open(&html);
        fresh.set_attribute(query_selector_id(&fresh, selector), "style", style);
        fresh.doc_for_test().borrow_mut().clear_plan_style_cache();
        assert!(!walked.is_empty(), "empty scene for {style}");
        assert_eq!(walked, render(&fresh, 0), "{selector}: {style}");
        assert!(kept.set_attribute(node, "style", ""), "{selector} reset");
        let reset = render(&kept, 0);
        let plain = open(&html);
        plain.doc_for_test().borrow_mut().clear_plan_style_cache();
        assert_eq!(reset, render(&plain, 0), "{selector}: reset");
    }
    assert_eq!(
        index_builds(&kept),
        Some(100),
        "paint change rebuilt the index"
    );
}

#[test]
fn shadow_on_an_offscreen_box_widens_its_band() {
    let html = plain_page();
    let kept = open(&html);
    let _ = render(&kept, 0);
    set_index_builds(&kept, 100);
    let style = "box-shadow:0 0 4000px 4000px #000";
    let node = query_selector_id(&kept, "#p200");
    assert!(kept.set_attribute(node, "style", style));
    let walked = render(&kept, 0);
    let fresh = open(&html);
    fresh.set_attribute(query_selector_id(&fresh, "#p200"), "style", style);
    fresh.doc_for_test().borrow_mut().clear_plan_style_cache();
    assert!(!walked.is_empty());
    assert_eq!(walked, render(&fresh, 0));
    assert_eq!(index_builds(&kept), Some(100), "shadow rebuilt the index");
}

#[test]
fn stacking_changes_rebuild_the_index() {
    for style in [
        "position:relative;z-index:2",
        "opacity:0.5",
        "transform:translate(4px,2px)",
        "overflow:hidden;height:8px",
        "filter:invert(1)",
        "mix-blend-mode:multiply",
    ] {
        let dom = open(&plain_page());
        let _ = [120, 240, 360].map(|y| render(&dom, y));
        set_index_builds(&dom, 100);
        let node = query_selector_id(&dom, "#p0");
        assert!(dom.set_attribute(node, "style", style), "{style}");
        let _ = render(&dom, 360);
        assert_ne!(index_builds(&dom), Some(100), "stale index for {style}");
    }
}

const LATE_RED_PNG: &str = concat!(
    "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4",
    "z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC"
);

fn effect_page(style: &str) -> String {
    format!(
        "<!doctype html><style>body{{margin:0;background:#fff;color:#000;font:12px/16px monospace}}\
         #box{{width:80px;height:40px;background:#c00;margin:8px}}\
         #other{{position:absolute;left:30px;top:20px;width:80px;height:40px;background:#00c}}\
         p{{margin:0 0 4px}}</style>\
         <div id=box style='{style}'>box text</div><div id=other>other</div>\
         <p>tail text that makes the page taller than the box</p>"
    )
}

#[test]
fn stacking_and_effect_changes_match_a_fresh_page() {
    for style in [
        "position:relative;z-index:2",
        "position:absolute;left:20px;top:10px",
        "opacity:0.5",
        "transform:translate(10px,4px)",
        "filter:invert(1)",
        "will-change:transform",
        "mix-blend-mode:multiply",
        "isolation:isolate",
        "contain:paint",
        "overflow:hidden;height:20px",
        "clip-path:inset(4px)",
        "visibility:hidden",
    ] {
        let kept = open(&effect_page(""));
        let _ = render(&kept, 0);
        let node = query_selector_id(&kept, "#box");
        assert!(kept.set_attribute(node, "style", style), "{style}");
        let walked = render(&kept, 0);
        assert_eq!(walked, render(&open(&effect_page(style)), 0), "{style}");
        assert!(kept.set_attribute(node, "style", ""), "{style} reset");
        assert_eq!(
            render(&kept, 0),
            render(&open(&effect_page("")), 0),
            "{style} reset"
        );
        if style == "opacity:0.5" {
            assert!(kept.set_attribute(node, "style", "opacity:0.5"));
            let _ = render(&kept, 0);
            assert!(kept.set_attribute(node, "style", "opacity:1"));
            assert_eq!(
                render(&kept, 0),
                render(&open(&effect_page("opacity:1")), 0),
                "opacity back to 1"
            );
        }
    }
}

#[test]
fn hover_on_a_parent_recolors_inheriting_children() {
    let html = "<!doctype html><style>body{margin:0;color:#000;font:12px/16px monospace}\
                #p:hover{color:#c00}</style>\
                <div id=p>parent <span>child</span></div>";
    let kept = open(html);
    let _ = render(&kept, 0);
    set_index_builds(&kept, 100);
    let node = query_selector_id(&kept, "#p");
    let (x, y, ..) = kept.test_client_rects(node)[0];
    assert!(kept.set_hover_at(x + 4.0, y + 4.0));
    let walked = render(&kept, 0);
    let fresh = open(html);
    assert!(fresh.set_hover_at(x + 4.0, y + 4.0));
    assert_eq!(walked, render(&fresh, 0));
    assert_eq!(index_builds(&kept), Some(100), "hover rebuilt the index");
    assert!(kept.set_hover_at(390.0, 290.0));
    assert_eq!(render(&kept, 0), render(&open(html), 0), "hover left");
}

fn background_page(html_class: &str, body_class: &str) -> String {
    let attr = |name: &str, class: &str| {
        if class.is_empty() {
            String::new()
        } else {
            format!(" {name}={class}")
        }
    };
    format!(
        "<!doctype html><html{}><head><style>body{{margin:0;color:#000}}\
         .dark{{background:#123}}</style></head><body{}><div>page text</div></body></html>",
        attr("class", html_class),
        attr("class", body_class)
    )
}

#[test]
fn a_class_on_html_or_body_repaints_the_page_background() {
    for tag in ["html", "body"] {
        let kept = open(&background_page("", ""));
        let _ = render(&kept, 0);
        let node = query_selector_id(&kept, tag);
        assert!(kept.set_attribute(node, "class", "dark"), "{tag}");
        let fresh = if tag == "html" {
            background_page("dark", "")
        } else {
            background_page("", "dark")
        };
        assert_eq!(render(&kept, 0), render(&open(&fresh), 0), "{tag}");
        assert!(kept.set_attribute(node, "class", ""), "{tag} reset");
        assert_eq!(
            render(&kept, 0),
            render(&open(&background_page("", "")), 0),
            "{tag} reset"
        );
    }
}

#[test]
fn current_color_and_custom_properties_repaint_dependents() {
    let current = "<!doctype html><style>body{margin:0}\
        #p{color:#000}#p span{display:inline-block;width:20px;height:20px;background:currentColor}\
        </style><div id=p><span></span></div>";
    let custom = "<!doctype html><style>body{margin:0}\
        #p{--c:#00c}#p span{display:inline-block;width:20px;height:20px;background:var(--c)}\
        </style><div id=p><span></span></div>";
    for (html, style) in [(current, "color:#c00"), (custom, "--c:#0c0")] {
        let kept = open(html);
        let _ = render(&kept, 0);
        set_index_builds(&kept, 100);
        let node = query_selector_id(&kept, "#p");
        assert!(kept.set_attribute(node, "style", style), "{style}");
        let fresh_html = html.replace("<div id=p>", &format!("<div id=p style='{style}'>"));
        assert_eq!(render(&kept, 0), render(&open(&fresh_html), 0), "{style}");
        assert!(kept.set_attribute(node, "style", ""));
        assert_eq!(render(&kept, 0), render(&open(html), 0), "{style} reset");
        assert_eq!(index_builds(&kept), Some(100), "{style} rebuilt the index");
    }
}

#[test]
fn pseudo_element_color_changes_match_a_fresh_page() {
    let html = "<!doctype html><style>body{margin:0;font:12px/16px monospace}\
        #b::before{content:'B';color:#00c}#b.red::before{color:#c00}\
        #a::after{content:'A';color:#00c}#a.red::after{color:#c00}\
        li::marker{color:#00c}li.red::marker{color:#c00}\
        #s::selection{background:#ff0;color:#000}#s.red::selection{background:#f00;color:#fff}\
        </style><div id=b>before</div><div id=a>after</div><ul><li id=item>item</li></ul>\
        <p id=s>selection</p>";
    for id in ["#b", "#a", "#item", "#s"] {
        let kept = open(html);
        if id == "#s" {
            let text = kept.child_ids(query_selector_id(&kept, "#s"))[0];
            assert!(kept.set_dom_selection(text, 0, text, 5));
        }
        let _ = render(&kept, 0);
        let node = query_selector_id(&kept, id);
        assert!(kept.set_attribute(node, "class", "red"), "{id}");
        let walked = render(&kept, 0);
        let fresh = open(html);
        if id == "#s" {
            let text = fresh.child_ids(query_selector_id(&fresh, "#s"))[0];
            assert!(fresh.set_dom_selection(text, 0, text, 5));
        }
        assert!(fresh.set_attribute(query_selector_id(&fresh, id), "class", "red"));
        assert_eq!(walked, render(&fresh, 0), "{id}");
        assert!(kept.set_attribute(node, "class", ""), "{id} reset");
        let plain = open(html);
        if id == "#s" {
            let text = plain.child_ids(query_selector_id(&plain, "#s"))[0];
            assert!(plain.set_dom_selection(text, 0, text, 5));
        }
        assert_eq!(render(&kept, 0), render(&plain, 0), "{id} reset");
    }
}

#[test]
fn paint_only_animation_and_transition_match_a_fresh_page() {
    let animation = "<!doctype html><style>body{margin:0;background:#fff;color:#000}\
        @keyframes fade{to{background-color:#c00;box-shadow:0 0 6px 2px #000}}\
        #t{width:40px;height:20px;background:transparent;animation:fade 0.2s linear forwards}\
        </style><div id=t></div>";
    let kept = open(animation);
    let _ = render(&kept, 0);
    set_index_builds(&kept, 100);
    std::thread::sleep(std::time::Duration::from_millis(250));
    kept.resolve_layout();
    let walked = render(&kept, 0);
    let fresh = open(
        "<!doctype html><style>body{margin:0;background:#fff;color:#000}</style>\
        <div id=t style='width:40px;height:20px;background-color:#c00;box-shadow:0 0 6px 2px #000'>\
        </div>",
    );
    assert_eq!(walked, render(&fresh, 0), "animation");
    assert_eq!(
        index_builds(&kept),
        Some(100),
        "animation rebuilt the index"
    );

    let transition = "<!doctype html><style>body{margin:0;background:#fff;color:#000}\
        #t{color:#000;transition:color 0.2s linear}</style><div id=t>transitioned text</div>";
    let kept = open(transition);
    let _ = render(&kept, 0);
    set_index_builds(&kept, 100);
    let node = query_selector_id(&kept, "#t");
    assert!(kept.set_attribute(node, "style", "color:#c00"));
    kept.resolve_layout();
    std::thread::sleep(std::time::Duration::from_millis(250));
    kept.resolve_layout();
    let walked = render(&kept, 0);
    let fresh = open(
        "<!doctype html><style>body{margin:0;background:#fff;color:#000}</style>\
        <div id=t style='color:#c00'>transitioned text</div>",
    );
    assert_eq!(walked, render(&fresh, 0), "transition");
    assert_eq!(
        index_builds(&kept),
        Some(100),
        "transition rebuilt the index"
    );
}

fn long_page(first_style: &str, second_style: &str) -> String {
    let mut body = String::new();
    for i in 0..120 {
        let style = match i {
            0 if !first_style.is_empty() => format!(" style='{first_style}'"),
            1 if !second_style.is_empty() => format!(" style='{second_style}'"),
            _ => String::new(),
        };
        body.push_str(&format!(
            "<p id=p{i}{style}>paragraph {i} lorem ipsum dolor sit amet consectetur</p>"
        ));
    }
    format!(
        "<!doctype html><style>body{{margin:0;background:#fff;color:#000;font:12px/16px monospace}}\
         p{{margin:0 0 4px}}</style>{body}"
    )
}

#[test]
fn two_changes_and_a_scroll_before_one_frame_match_a_fresh_page() {
    let kept = open(&long_page("", ""));
    let _ = render(&kept, 0);
    set_index_builds(&kept, 100);
    let a = query_selector_id(&kept, "#p0");
    let b = query_selector_id(&kept, "#p1");
    assert!(kept.set_attribute(a, "style", "color:#c00"));
    assert!(kept.set_attribute(b, "style", "background-color:#0c0"));
    kept.set_page_scroll(0.0, 120.0);
    let walked = render(&kept, 120);
    let fresh = open(&long_page("color:#c00", "background-color:#0c0"));
    fresh.set_page_scroll(0.0, 120.0);
    assert_eq!(walked, render(&fresh, 120));
    assert_eq!(
        index_builds(&kept),
        Some(100),
        "two changes rebuilt the index"
    );
}

#[test]
fn a_scroll_between_a_restyle_and_the_frame_matches_a_fresh_page() {
    let kept = open(&long_page("", ""));
    let _ = render(&kept, 0);
    set_index_builds(&kept, 100);
    let node = query_selector_id(&kept, "#p0");
    assert!(kept.set_attribute(node, "style", "color:#c00"));
    kept.set_page_scroll(0.0, 120.0);
    let walked = render(&kept, 120);
    let fresh = open(&long_page("color:#c00", ""));
    fresh.set_page_scroll(0.0, 120.0);
    assert_eq!(walked, render(&fresh, 120));
    assert_eq!(index_builds(&kept), Some(100), "scroll rebuilt the index");
}

#[test]
fn a_node_removed_after_its_restyle_matches_a_fresh_page() {
    let html =
        "<!doctype html><style>body{margin:0;background:#fff;color:#000;font:12px/16px monospace}\
        p{margin:0 0 4px}</style><p id=gone>removed text</p><p id=stay>stays</p>";
    let fresh_html =
        "<!doctype html><style>body{margin:0;background:#fff;color:#000;font:12px/16px monospace}\
        p{margin:0 0 4px}</style><p id=stay>stays</p>";
    for drop in [true, false] {
        let kept = open(html);
        let _ = render(&kept, 0);
        let node = query_selector_id(&kept, "#gone");
        assert!(kept.set_attribute(node, "style", "color:#c00"));
        assert!(if drop {
            kept.drop_node(node)
        } else {
            kept.remove_node(node)
        });
        let walked = render(&kept, 0);
        assert_eq!(walked, render(&open(fresh_html), 0), "drop={drop}");
    }
}

#[test]
fn an_image_arriving_after_a_restyle_matches_a_fresh_page() {
    let html = "<!doctype html><style>body{margin:0;background:#fff;color:#000}\
        #p{color:#000}#img{display:block;width:20px;height:20px}</style>\
        <div id=p>text</div><img id=img src='/late.png'>";
    let kept = open(html);
    let _ = render(&kept, 0);
    let node = query_selector_id(&kept, "#p");
    assert!(kept.set_attribute(node, "style", "color:#c00"));
    let url = format!("data:image/png;base64,{LATE_RED_PNG}");
    let png = crate::resources::net::decode_data_url(&url).expect("png decodes");
    assert!(kept.deliver_resource(1, png.clone()));
    let walked = render(&kept, 0);
    let fresh = open(
        "<!doctype html><style>body{margin:0;background:#fff;color:#000}\
        #img{display:block;width:20px;height:20px}</style>\
        <div id=p style='color:#c00'>text</div><img id=img src='/late.png'>",
    );
    assert!(fresh.deliver_resource(1, png));
    assert_eq!(walked, render(&fresh, 0));
}

#[test]
fn recoloring_one_of_5000_boxes_keeps_the_index() {
    let style = "body{margin:0}\
        i{display:inline-block;width:2px;height:2px;background:currentColor;color:#ccc}";
    let page = |target: &str| {
        let mut body = String::new();
        for i in 0..5000 {
            if i == 2500 {
                body.push_str(&format!("<i id=t style='{target}'></i>"));
            } else {
                body.push_str("<i></i>");
            }
        }
        format!("<!doctype html><style>{style}</style>{body}")
    };
    let kept = open(&page(""));
    let _ = render(&kept, 0);
    set_index_builds(&kept, 100);
    let node = query_selector_id(&kept, "#t");
    assert!(kept.set_attribute(node, "style", "color:#c00"));
    let walked = render(&kept, 0);
    assert_eq!(walked, render(&open(&page("color:#c00")), 0));
    assert_eq!(index_builds(&kept), Some(100), "recolor rebuilt the index");
}
