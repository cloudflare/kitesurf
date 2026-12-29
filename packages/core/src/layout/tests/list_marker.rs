// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Outside list markers are shaped when painted rather than kept per item.

use wave_dom::NodeId;
use wave_layout::box_tree::{BoxKind, BoxTree};
use wave_layout::fragment::FragmentTree;
use wave_layout::geometry::PhysicalRect;
use wave_layout::style_extract::PositionKind;
use wave_layout::{BoxId, FragmentId};

use crate::DomHandle;

fn page(list_style: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!(
            "<!DOCTYPE html><body style='margin:0 40px'><ul style='list-style:{list_style}'>\
             <li id=a style='font-size:30px'>one</li><li>two</li></ul>\
             <ol><li id=b>three</li></ol></body>"
        ),
        "https://example.com/",
    );
    dom.set_viewport(400, 300);
    dom.resolve_layout();
    dom
}

/// Heights of the list items when `style` and `items` make the page.
fn item_heights(style: &str, items: &str) -> Vec<f32> {
    let html = format!("<!DOCTYPE html><style>{style}</style><ul>{items}</ul>");
    let dom = DomHandle::new(&html, "https://example.com/");
    dom.set_viewport(400, 300);
    dom.resolve_layout();
    let ids = dom.query_selector_all("li").expect("valid selector");
    ids.iter()
        .map(|&id| dom.test_client_rects(id as u32)[0].3)
        .collect()
}

#[test]
fn an_item_with_only_a_marker_keeps_its_own_descent() {
    let item = |font: &str, marker: &str| {
        let style = format!("li{{font:{font} monospace}}li::marker{{content:'x';{marker}}}");
        item_heights(&style, "<li></li>")[0]
    };
    assert_eq!(item("20px/40px", ""), 40.0);
    assert_eq!(item("40px/40px", "font-size:10px;line-height:10px"), 40.0);
    // The part of the marker's line under the baseline does not count, so the item is lower.
    let tall = item("10px/10px", "font-size:40px;line-height:40px");
    assert!(tall > 10.0 && tall < 40.0, "{tall}");
    // Content that makes no line changes nothing.
    let all = item_heights(
        "li{font:10px/10px monospace}li::marker{content:'x';font-size:40px;line-height:40px}",
        "<li></li><li><span></span></li><li> <!-- --> </li>",
    );
    assert_eq!(all, [tall; 3]);
}

fn find_box(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
    let root = tree.root()?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree.get(id).is_some_and(|b| b.node_id == Some(node)) {
            return Some(id);
        }
        stack.extend(tree.children(id));
    }
    None
}

fn find_fragment_for_box(tree: &FragmentTree, box_id: BoxId) -> Option<FragmentId> {
    let root = tree.root()?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree
            .get(id)
            .is_some_and(|fragment| fragment.box_id == box_id)
        {
            return Some(id);
        }
        stack.extend(tree.children(id));
    }
    None
}

/// The synthetic marker box of the list item `selector` matches.
fn marker_box(dom: &DomHandle, selector: &str) -> Option<BoxId> {
    let external = dom.query_selector(selector).ok()?;
    let node = dom.resolve_node_id(u32::try_from(external).ok()?)?;
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.boxes();
    let item = find_box(tree, node)?;
    tree.children(item).find(|&id| {
        tree.get(id)
            .is_some_and(|b| b.kind == BoxKind::Text && tree.synthetic_text_of(id, b).is_some())
    })
}

fn marker_rect(dom: &DomHandle, selector: &str) -> PhysicalRect {
    let marker = marker_box(dom, selector).expect("outside marker");
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let frag_id = find_fragment_for_box(tree, marker).expect("marker fragment");
    let fragment = tree.get(frag_id).expect("marker fragment");
    assert!(fragment.border_rect.width > 0.0, "marker has width");
    assert!(
        tree.lines_for(fragment)
            .iter()
            .any(|line| line.rect.height > 0.0),
        "marker has a line"
    );
    fragment.border_rect
}

fn marker_width(dom: &DomHandle, selector: &str) -> f32 {
    marker_rect(dom, selector).width
}

#[test]
fn an_outside_marker_is_shaped_from_its_items_style() {
    let dom = page("disc outside");
    let disc = marker_width(&dom, "#a");
    let number = marker_width(&dom, "#b");
    assert!(disc > 0.0 && number > 0.0);
    assert!(
        disc > marker_width(&dom, "ul > li:nth-child(2)"),
        "the 30px item's marker is wider than the default-size item's"
    );
    assert_ne!(
        disc, number,
        "each item's marker text and font size are used"
    );
}

/// Digits, periods and spaces take different shares of the em in these fonts, so a width guessed
/// from the font size leaves some of these markers short of their item or overlapping it.
#[test]
fn counter_markers_end_on_the_content_edge_in_every_font() {
    let mut widths = Vec::new();
    for font in ["serif", "sans-serif", "monospace"] {
        let dom = DomHandle::new(
            &format!(
                "<!DOCTYPE html><body style='margin:0;font:16px {font}'>\
                 <ol start=9><li id=a>x</li><li id=b>x</li></ol></body>"
            ),
            "https://example.com/",
        );
        dom.set_viewport(400, 300);
        dom.resolve_layout();
        let (nine, ten) = (marker_rect(&dom, "#a"), marker_rect(&dom, "#b"));
        for marker in [nine, ten] {
            let end = marker.x + marker.width;
            assert!(end.abs() < 0.01, "{font}: {marker:?} ends at {end}");
        }
        assert!(ten.width > nine.width, "{font}: {ten:?} has one more digit");
        widths.push(nine.width);
    }
    assert!(widths[2] > widths[0], "monospace is wider: {widths:?}");
}

#[test]
fn outside_markers_are_painted() {
    let scene = |list_style| page(list_style).render_scene(0, 0, 0, 0, false, true);
    let disc = scene("disc outside");
    assert_ne!(disc, scene("none"));
    assert_ne!(scene("square outside"), disc);

    let dom = page("disc inside");
    let marker = marker_box(&dom, "#a").expect("inside marker");
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let style = boxes.style(marker).expect("marker style");
    assert_ne!(
        style.position,
        PositionKind::Absolute,
        "inside markers are inline text"
    );
}
