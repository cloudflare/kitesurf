// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A restyle that cannot move anything must not run layout, and must leave the page exactly as
//! a layout from scratch would, for paint, geometry, hit tests and the next layout.

use wave_dom::NodeId;

use crate::test_support::query_selector_id;
use crate::wave_doc::LAYOUT_PASSES;
use crate::DomHandle;

const SIZE: u32 = 320;
const RULES: &str = "body{margin:0;font:16px/20px monospace;color:#00f}ul{margin:0}\
    #stack{position:relative;z-index:1;background:#eee}\
    #inner{position:absolute;z-index:2;left:60px;top:5px;width:50px;height:20px;background:#fc0}\
    #loose{position:absolute;left:90px;top:12px;width:50px;height:20px;background:#0f0}\
    #inline{text-decoration:underline}#cell{background:#cff}#flex{display:flex}\
    #before::before{content:'x';display:inline-block;width:9px;height:9px;background:#f0c}\
    #sticky{position:sticky;top:0;background:#fcc}\
    #fixed{position:fixed;right:0;bottom:0;width:30px;height:30px;background:#0cc}\
    #hover:hover{color:red}.tint #child{background:#ff0}";
const BODY: &str = "<div id=grow></div><div id=stack>stack<div id=inner>in</div></div>\
    <div id=block>text <span id=inline>inline <b id=child>bold</b></span> end\
    <i id=loose>loose</i></div>\
    <table><tr id=row><td id=cell>cell<td>next</table>\
    <ul><li id=item>item<li>last</ul><div id=before>generated</div>\
    <div id=flex><div id=part>part</div><div>other</div></div>\
    <div id=sticky>sticky</div><div id=hover>hover</div><div id=fixed>f</div>";
const TARGETS: [&str; 12] = [
    "stack", "inner", "block", "inline", "cell", "row", "item", "before", "part", "sticky",
    "fixed", "loose",
];
const GROWN: (&str, &str) = ("grow", "height:15px");

/// Values of properties that style resolution does not count as layout. Some of them still
/// need one, because boxes or fragments hold what they set.
const PAINT_ONLY: [&str; 48] = [
    "color:red",
    "background-color:red",
    "background-color:transparent",
    "background-image:linear-gradient(red,lime)",
    "background-image:linear-gradient(red,lime);background-size:5px 5px",
    "background-clip:content-box",
    "border-radius:6px",
    "border-top-color:red",
    "outline:2px solid red",
    "outline:2px solid red;outline-offset:3px",
    "box-shadow:2px 2px 0 red",
    "text-shadow:1px 1px 0 red",
    "text-decoration-line:line-through",
    "text-decoration-color:red",
    "text-decoration-style:wavy",
    "text-decoration-thickness:4px",
    "text-underline-offset:4px",
    "text-emphasis-style:dot",
    "-webkit-text-fill-color:red",
    "-webkit-text-stroke:1px red",
    "opacity:0",
    "opacity:0.5",
    "opacity:0.99",
    "mix-blend-mode:multiply",
    "isolation:isolate",
    "filter:invert(1)",
    "backdrop-filter:invert(1)",
    "clip-path:inset(2px)",
    "clip:rect(0,20px,9px,0)",
    "mask-image:linear-gradient(red,transparent)",
    "transform:translate(7px,3px)",
    "transform:rotate(20deg)",
    "transform:scale(1.5);transform-origin:0 0",
    "transform-style:preserve-3d",
    "translate:5px",
    "rotate:10deg",
    "scale:1.2",
    "perspective:100px",
    "z-index:-1",
    "z-index:5",
    "visibility:hidden",
    "visibility:collapse",
    "pointer-events:none",
    "cursor:pointer",
    "caret-color:red",
    "user-select:none",
    "appearance:button",
    "color-scheme:dark",
];

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(SIZE, SIZE);
    dom.resolve_layout();
    dom
}

fn page(styles: &[(&str, &str)]) -> DomHandle {
    let mut body = BODY.to_owned();
    for (id, style) in styles {
        body = body.replace(&format!("id={id}>"), &format!("id={id} style='{style}'>"));
    }
    laid_out(&format!("<!doctype html><style>{RULES}</style>{body}"))
}

fn set(dom: &DomHandle, id: &str, name: &str, value: &str) {
    let node = query_selector_id(dom, &format!("#{id}"));
    assert!(dom.set_attribute(node, name, value), "{id} {name}={value}");
    dom.resolve_layout();
}

fn passes(change: impl FnOnce()) -> usize {
    let before = LAYOUT_PASSES.get();
    change();
    LAYOUT_PASSES.get() - before
}

type Shape = (
    Option<NodeId>,
    [f32; 4],
    [bool; 6],
    Option<i32>,
    Option<[f32; 6]>,
);

fn fragments(dom: &DomHandle) -> Vec<Shape> {
    let doc = dom.doc.borrow();
    let tree = doc.layout.fragments();
    let mut shapes = Vec::new();
    let mut stack = vec![tree.root().expect("the page is laid out")];
    while let Some(id) = stack.pop() {
        let fragment = tree.get(id).expect("a linked fragment");
        let rect = fragment.border_rect;
        shapes.push((
            fragment.node_id,
            [rect.x, rect.y, rect.width, rect.height],
            [
                fragment.is_stacking_context(),
                fragment.is_positioned(),
                fragment.clips_overflow(),
                fragment.visibility_hidden(),
                fragment.pointer_events_none(),
                fragment.is_fixed_position(),
            ],
            fragment.z_index(tree),
            tree.transform(id),
        ));
        stack.extend(tree.children(id));
    }
    shapes
}

/// The parts of the page that differ from `fresh`, which had the same styles from the start.
/// They are named rather than asserted, so that one run lists every property that is wrong.
fn differences(live: &DomHandle, fresh: &DomHandle) -> Vec<&'static str> {
    let rects = |dom: &DomHandle| -> Vec<_> {
        let ids = TARGETS.iter().chain(&["child", "loose", "flex"]);
        ids.map(|id| dom.test_client_rects(query_selector_id(dom, &format!("#{id}"))))
            .collect()
    };
    let hits = |dom: &DomHandle| -> Vec<_> {
        let points = (0..SIZE / 8).flat_map(|y| (0..SIZE / 16).map(move |x| (x, y)));
        points
            .map(|(x, y)| dom.elements_from_point_in_viewport(x as f32 * 16.0, y as f32 * 8.0))
            .collect()
    };
    let scene = |dom: &DomHandle| dom.render_scene(0, 0, 0, 0, false, true);
    let mut found = Vec::new();
    if fragments(live) != fragments(fresh) {
        found.push("fragments");
    }
    if rects(live) != rects(fresh) {
        found.push("client rects");
    }
    if hits(live) != hits(fresh) {
        found.push("hit tests");
    }
    if scene(live) != scene(fresh) {
        found.push("scene");
    }
    found
}

fn assert_shows_the_same(live: &DomHandle, fresh: &DomHandle, change: &str) {
    let scene = |dom: &DomHandle| dom.render_scene(0, 0, 0, 0, false, true);
    assert!(fragments(live) == fragments(fresh), "fragments: {change}");
    assert!(scene(live) == scene(fresh), "scene: {change}");
}

#[test]
fn only_a_change_that_can_move_something_runs_layout() {
    let dom = page(&[]);
    let cases = [
        ("an attribute without effect", "block", "data-x", "1", 0),
        ("a color", "block", "style", "color:red", 0),
        ("an inherited color", "stack", "style", "color:red", 0),
        ("a background", "block", "style", "background:red", 0),
        ("an opacity", "stack", "style", "opacity:0.5", 0),
        ("another opacity", "stack", "style", "opacity:0.6", 0),
        ("no opacity", "stack", "style", "", 0),
        ("a width", "block", "style", "width:90px", 1),
        ("no width", "block", "style", "", 1),
        ("a span", "cell", "colspan", "2", 1),
        ("a transform", "stack", "style", "transform:scale(2)", 1),
        (
            "a box of an inline element",
            "inline",
            "style",
            "background:red",
            1,
        ),
        ("a box of an inline descendant", "block", "class", "tint", 1),
    ];
    for (change, id, name, value, expected) in cases {
        let count = passes(|| set(&dom, id, name, value));
        assert_eq!(count, expected, "{change}");
    }
}

#[test]
fn hovering_text_that_only_changes_color_does_not_run_layout() {
    let dom = page(&[]);
    let node = query_selector_id(&dom, "#hover");
    let (x, y, ..) = dom.test_bounding_rect(node);
    let count = passes(|| {
        assert!(dom.set_hover_at(x + 5.0, y + 5.0));
        dom.resolve_layout();
        assert!(dom.set_hover_at(300.0, 5.0));
        dom.resolve_layout();
    });
    assert_eq!(count, 0);
}

#[test]
fn text_and_children_added_with_a_color_run_layout() {
    let dom = page(&[]);
    let block = query_selector_id(&dom, "#block");
    let before = dom.test_bounding_rect(block).3;
    dom.set_attribute(block, "style", "color:red");
    let grow = query_selector_id(&dom, "#grow");
    let count = passes(|| {
        assert!(dom.set_attribute(grow, "style", "color:red"));
        dom.set_node_text(
            block,
            "one long text that takes more than one line of the page",
        );
        dom.resolve_layout();
    });
    assert_eq!(count, 1);
    assert!(dom.test_bounding_rect(block).3 > before);
}

/// A rule can reach an element whose own attributes stay the same, and so can inheritance. Only
/// the element that changed is marked then.
#[test]
fn elements_restyled_from_elsewhere_count_too() {
    let html = |rule: &str, class: &str| {
        format!(
            "<!doctype html><style>p{{margin:0}}{rule}</style><div id=from class='{class}'>\
             <p>in <b>bold</b></p></div><p>next</p>"
        )
    };
    for (rule, expected) in [
        (".on{color:red}", 0),
        (".on p{background:red}", 0),
        (".on p{opacity:0.5}", 0),
        (".on + p{background:red}", 0),
        (".on + p{pointer-events:none}", 1),
        (".on{pointer-events:none}", 1),
        (".on + p{transform:translate(9px)}", 1),
        (".on p{padding:3px}", 1),
    ] {
        let live = laid_out(&html(rule, ""));
        for class in ["on", ""] {
            let count = passes(|| set(&live, "from", "class", class));
            assert_eq!(count, expected, "{class:?} with {rule}");
            assert_shows_the_same(&live, &laid_out(&html(rule, class)), rule);
        }
    }
}

/// The boxes of the shared page have positioned ones beside them, whose order an opacity can
/// change, so most of them take a layout there. This page has none.
#[test]
fn a_box_that_fades_gets_its_stacking_context_without_layout() {
    let html = |style: &str| {
        format!(
            "<!doctype html><style>p{{margin:0 0 -9px;background:#fc0}}</style>\
             <div id=grow></div><p>under</p><p id=faded style='{style}'>faded</p><p>over</p>"
        )
    };
    let live = laid_out(&html(""));
    for style in ["opacity:0.5", "opacity:0.6", "opacity:1", "opacity:0"] {
        let count = passes(|| set(&live, "faded", "style", style));
        assert_eq!(count, 0, "{style}");
        assert_shows_the_same(&live, &laid_out(&html(style)), style);
    }
    set(&live, GROWN.0, "style", GROWN.1);
    let grown = html("opacity:0").replace("id=grow", "id=grow style='height:15px'");
    assert_shows_the_same(&live, &laid_out(&grown), "after a layout");
}

#[test]
fn only_a_change_that_moves_something_advances_the_layout_epoch() {
    let dom = page(&[]);
    for (style, moves) in [
        ("color:red", false),
        ("opacity:0.5", false),
        ("box-shadow:1px 1px red", false),
        ("transform:translate(9px)", true),
        ("", true),
        ("width:90px", true),
    ] {
        let epoch = dom.layout_epoch();
        set(&dom, "stack", "style", style);
        assert_eq!(dom.layout_epoch() != epoch, moves, "{style:?}");
    }
}

#[test]
fn an_opacity_can_put_a_box_above_a_positioned_one() {
    let faded = "display:inline-block;opacity:0.5";
    let dom = page(&[("inline", "display:inline-block")]);
    set(&dom, "inline", "style", faded);
    assert_eq!(differences(&dom, &page(&[("inline", faded)])), [""; 0]);
}

#[test]
fn every_paint_only_property_matches_a_fresh_page() {
    let plain = page(&[]);
    let mut failures = Vec::new();
    for style in PAINT_ONLY {
        let live = page(&[]);
        for id in TARGETS {
            set(&live, id, "style", style);
            for part in differences(&live, &page(&[(id, style)])) {
                failures.push(format!("{style} on {id}: {part}"));
            }
            set(&live, id, "style", "");
            for part in differences(&live, &plain) {
                failures.push(format!("{style} off {id}: {part}"));
            }
        }
        let mut styles: Vec<_> = TARGETS.iter().map(|&id| (id, style)).collect();
        for &(id, style) in &styles {
            set(&live, id, "style", style);
        }
        styles.push(GROWN);
        set(&live, GROWN.0, "style", GROWN.1);
        for part in differences(&live, &page(&styles)) {
            failures.push(format!("{style} before a layout: {part}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
