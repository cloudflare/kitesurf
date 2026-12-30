// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use std::sync::Arc;

use blitz_dom::net::{Resource, ResourceLoadResponse};
use blitz_dom::util::{parse_svg_image, ImageType};

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn svg_tree_of(dom: &DomHandle, sel: &str) -> Option<Arc<usvg::Tree>> {
    let id = query_selector_id(dom, sel);
    let doc = dom.doc.borrow();
    let tree = doc
        .get_node(crate::blitz_node_id(id))
        .and_then(|node| node.element_data())
        .and_then(|el| el.svg_image_data())
        .map(|svg| svg.tree.clone());
    drop(doc);
    tree
}

#[test]
fn svg_img_and_svg_image_survive_fonts_upgraded_while_inline_svg_rebuilds() {
    let green_svg = "data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='24' height='24'><rect width='24' height='24' fill='%2316a34a'/></svg>";
    let blue_svg = "data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><rect width='16' height='16' fill='%232563eb'/></svg>";
    let child_svg_bytes = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#2563eb"/></svg>"##;
    let html = format!(
        r##"<!doctype html><html><body>
            <img id="icon" src="{green_svg}" width="24" height="24">
            <svg id="inline" xmlns="http://www.w3.org/2000/svg" width="40" height="40">
                <rect width="40" height="40" fill="#ff0000"/>
            </svg>
            <svg id="outer" xmlns="http://www.w3.org/2000/svg" width="60" height="60">
                <foreignObject width="60" height="60">
                    <img id="fo-icon" src="{blue_svg}" width="16" height="16">
                </foreignObject>
            </svg>
            <svg id="with-image" xmlns="http://www.w3.org/2000/svg" width="40" height="40"></svg>
        </body></html>"##
    );

    let dom = DomHandle::new(&html, "https://example.com/");
    dom.set_viewport(800, 600);

    // Seed image_cache so SVG <image href="https://..."> populates special_data
    // on connect via load_svg_image_href without invoking the wasm fetch bridge.
    let child_svg = parse_svg_image(child_svg_bytes).expect("child SVG must parse");
    let mut doc = dom.doc.borrow_mut();
    doc.as_mut().load_resource(ResourceLoadResponse {
        request_id: 0,
        node_id: None,
        resolved_url: Some("https://example.com/child.svg".to_string()),
        result: Ok(Resource::Svg(ImageType::Image, child_svg)),
    });
    drop(doc);

    let host_id = query_selector_id(&dom, "#with-image");
    let svg_img_id = dom.create_element_ns("http://www.w3.org/2000/svg", "image");
    assert!(dom.set_attribute(svg_img_id, "id", "svg-img-child"));
    assert!(dom.set_attribute(svg_img_id, "href", "https://example.com/child.svg"));
    assert!(dom.set_attribute(svg_img_id, "width", "16"));
    assert!(dom.set_attribute(svg_img_id, "height", "16"));
    assert!(dom.append_child_node(host_id, svg_img_id));

    // First resolve drains the data: URLs; second lays the decoded images out.
    dom.resolve_layout();
    dom.resolve_layout();

    let icon_id = query_selector_id(&dom, "#icon");
    let fo_icon_id = query_selector_id(&dom, "#fo-icon");
    let icon_before = svg_tree_of(&dom, "#icon").expect("#icon must load SVG");
    let fo_before = svg_tree_of(&dom, "#fo-icon").expect("#fo-icon must load SVG");
    let svg_img_before = svg_tree_of(&dom, "#svg-img-child").expect("#svg-img-child must load SVG");
    let inline_before = svg_tree_of(&dom, "#inline").expect("#inline must snapshot");
    let outer_before = svg_tree_of(&dom, "#outer").expect("#outer must snapshot");
    let with_image_before = svg_tree_of(&dom, "#with-image").expect("#with-image must snapshot");
    assert_eq!(dom.image_natural_size(icon_id), vec![24, 24]);
    assert_eq!(dom.image_natural_size(fo_icon_id), vec![16, 16]);

    dom.fonts_upgraded();
    dom.resolve_layout();

    let icon_after = svg_tree_of(&dom, "#icon").expect("#icon SVG wiped by fonts_upgraded");
    let fo_after = svg_tree_of(&dom, "#fo-icon").expect("#fo-icon SVG wiped by fonts_upgraded");
    let svg_img_after =
        svg_tree_of(&dom, "#svg-img-child").expect("#svg-img-child SVG wiped by fonts_upgraded");
    let inline_after = svg_tree_of(&dom, "#inline").expect("#inline must rebuild");
    let outer_after = svg_tree_of(&dom, "#outer").expect("#outer must rebuild");
    let with_image_after = svg_tree_of(&dom, "#with-image").expect("#with-image must rebuild");

    assert!(Arc::ptr_eq(&icon_before, &icon_after));
    assert!(Arc::ptr_eq(&fo_before, &fo_after));
    assert!(Arc::ptr_eq(&svg_img_before, &svg_img_after));
    assert_eq!(dom.image_natural_size(icon_id), vec![24, 24]);
    assert_eq!(dom.image_natural_size(fo_icon_id), vec![16, 16]);
    assert!(
        !Arc::ptr_eq(&inline_before, &inline_after),
        "inline <svg> snapshot must rebuild on fonts_upgraded"
    );
    assert!(
        !Arc::ptr_eq(&outer_before, &outer_after),
        "outer inline <svg> snapshot must rebuild on fonts_upgraded"
    );
    assert!(
        !Arc::ptr_eq(&with_image_before, &with_image_after),
        "inline <svg> hosting <image> must rebuild on fonts_upgraded"
    );
}
