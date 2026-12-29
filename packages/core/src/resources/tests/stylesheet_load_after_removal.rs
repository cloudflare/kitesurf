// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A `<link rel=stylesheet>` removed while its sheet is in flight must not apply it. A dropped
//! link once left a stale slotmap key that panicked on delivery, and the panic stranded the
//! document's event receiver so every later resolve panicked too (blitz-dom patches 0150, 0151).

use crate::wave_doc::DETACH_VISITS;
use crate::DomHandle;

const PAGE: &str = r##"<!DOCTYPE html>
<html><head></head><body><p id="p">x</p></body></html>"##;

/// A detached link with rel then href starts its fetch. A data: URL
/// decodes during that fetch, so the Resource::Css sits in the channel
/// until the next handle_messages, the same as a slow network sheet.
fn queue_link(dom: &DomHandle, css: &str) -> u32 {
    let link = dom.create_element("link");
    assert!(dom.set_attribute(link, "rel", "stylesheet"));
    assert!(dom.set_attribute(link, "href", &format!("data:text/css,{css}")));
    link
}

fn color_of_p(dom: &DomHandle) -> String {
    dom.layout_dirty.set(true);
    dom.resolve_layout();
    let p = dom.query_selector("#p").expect("query ok");
    assert!(p >= 0, "#p found");
    dom.computed_style_value(p as u32, "color").expect("color")
}

#[test]
fn a_dropped_link_drops_its_sheet() {
    let dom = DomHandle::new(PAGE, "https://test.example/");
    dom.resolve_layout();
    let head = dom.query_selector("head").expect("query ok") as u32;

    let link = queue_link(&dom, "p{color:rgb(1,2,3)}");
    assert!(dom.append_child_node(head, link));
    assert!(dom.drop_node(link));
    dom.pump_resource_messages();
    assert_ne!(
        color_of_p(&dom),
        "rgb(1, 2, 3)",
        "a dropped link's sheet applied"
    );

    // The channel still delivers: a sheet that arrives afterwards applies.
    let link = queue_link(&dom, "p{color:rgb(4,5,6)}");
    assert!(dom.append_child_node(head, link));
    dom.pump_resource_messages();
    assert_eq!(color_of_p(&dom), "rgb(4, 5, 6)");
}

#[test]
fn a_detached_link_drops_its_sheet() {
    // Removed but still held by a page wrapper: the node is live, so
    // nothing panics, but its sheet must not style the document.
    let dom = DomHandle::new(PAGE, "https://test.example/");
    dom.resolve_layout();
    let head = dom.query_selector("head").expect("query ok") as u32;

    let link = queue_link(&dom, "p{color:rgb(1,2,3)}");
    assert!(dom.append_child_node(head, link));
    assert!(dom.remove_node(link));
    dom.pump_resource_messages();
    assert_ne!(
        color_of_p(&dom),
        "rgb(1, 2, 3)",
        "a detached link's sheet applied"
    );

    // Inserting it again fetches again, and that sheet applies.
    assert!(dom.append_child_node(head, link));
    dom.pump_resource_messages();
    assert_eq!(color_of_p(&dom), "rgb(1, 2, 3)");
}
fn detached_visits(images: usize) -> usize {
    let imgs = "<img src='https://test.example/a.png'>".repeat(images);
    let html = format!("<!DOCTYPE html><html><body>{imgs}</body></html>");
    let dom = DomHandle::new(&html, "https://test.example/");
    let body = dom.query_selector("body").expect("query ok") as u32;
    let before = DETACH_VISITS.get();
    for _ in 0..500 {
        let span = dom.create_element("span");
        assert!(dom.append_child_node(body, span));
        assert!(dom.drop_node(span));
    }
    DETACH_VISITS.get() - before
}
#[test]
fn removing_empty_spans_does_not_scan_the_page_images() {
    let one = detached_visits(1);
    let many = detached_visits(200);
    assert_eq!(one, 500, "one visit per removed span");
    assert_eq!(many, one, "work grew with the images");
}
#[test]
fn a_removed_subtree_drops_its_link_image_and_svg() {
    let page = r##"<!DOCTYPE html><html><head></head><body>
        <div id="host"></div><div id="gone"></div></body></html>"##;
    let dom = DomHandle::new(page, "https://test.example/");
    let host = dom.query_selector("#host").expect("query ok") as u32;
    let gone = dom.query_selector("#gone").expect("query ok") as u32;
    let shadow = dom.attach_shadow(host, "open") as u32;
    let img = dom.create_element("img");
    assert!(dom.set_attribute(img, "src", "https://test.example/a.png"));
    assert!(dom.append_child_node(gone, img));
    let svg = dom.create_element_ns("http://www.w3.org/2000/svg", "svg");
    assert!(dom.set_attribute(svg, "width", "10") && dom.set_attribute(svg, "height", "10"));
    assert!(dom.append_child_node(gone, svg));
    // The in-flight sheet stops the style pass that records the svg, so resolve before it.
    dom.resolve_layout();
    let link = dom.create_element("link");
    assert!(dom.set_attribute(link, "rel", "stylesheet"));
    assert!(dom.set_attribute(link, "href", "https://test.example/a.css"));
    assert!(dom.append_child_node(shadow, link));
    dom.resolve_layout();
    let (link, img, svg) = (
        dom.resolve_node_id(link).expect("link"),
        dom.resolve_node_id(img).expect("img"),
        dom.resolve_node_id(svg).expect("svg"),
    );
    {
        let doc = dom.doc.borrow();
        assert!(doc.pending_link_stylesheets.contains_key(&link));
        assert!(doc.image_node_urls.contains_key(&img));
        assert!(doc.svgs.get(svg).is_some());
    }
    assert!(dom.drop_node(host));
    assert!(dom.drop_node(gone));
    let doc = dom.doc.borrow();
    assert!(doc.pending_link_stylesheets.is_empty());
    assert!(doc.image_node_urls.is_empty());
    assert!(doc.pending_images.is_empty());
    assert!(doc.svgs.get(svg).is_none());
}
