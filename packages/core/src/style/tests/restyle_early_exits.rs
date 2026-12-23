// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;

fn first_fill_rgb(tree: &usvg::Tree) -> Option<(u8, u8, u8)> {
    fn walk(node: &usvg::Node) -> Option<(u8, u8, u8)> {
        match node {
            usvg::Node::Group(g) => g.children().iter().find_map(walk),
            usvg::Node::Path(p) => match p.fill().map(|f| f.paint()) {
                Some(usvg::Paint::Color(c)) => Some((c.red, c.green, c.blue)),
                _ => None,
            },
            _ => None,
        }
    }
    walk(&usvg::Node::Group(Box::new(tree.root().clone())))
}

fn svg_tree(dom: &DomHandle, svg: u32) -> usvg::Tree {
    let handles = dom.node_handles.borrow();
    let id = handles.resolve(svg).expect("svg handle");
    drop(handles);
    let doc = dom.doc_for_test().borrow();
    let tree = doc.svgs.tree(id);
    let tree = usvg::Tree::clone(tree.expect("svg tree"));
    drop(doc);
    tree
}

#[test]
fn background_image_changed_by_class_requests_image() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><style>.pic { background-image: url(https://example.com/bg.png); }</style><div id="t"></div>"#,
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let t = dom.query_selector("#t").expect("#t") as u32;
    assert!(dom.set_attribute(t, "class", "pic"));
    dom.computed_style_value(t, "background-image");
    let doc = dom.doc_for_test().borrow();
    assert!(doc
        .pending_background_images
        .contains("https://example.com/bg.png"));
    drop(doc);
}

#[test]
fn background_image_changed_by_class_in_shadow_root_requests_image() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><div id="host"></div>"#,
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    let host = dom.query_selector("#host").expect("#host") as u32;
    let root = dom.attach_shadow(host, "open") as u32;
    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{root},"html":"<style>.pic {{ background-image: url(https://example.com/shadow-bg.png); }}</style><div id=\"t\"></div>"}}]"#
    );
    dom.apply_ops(&ops).expect("innerHTML applied");
    dom.resolve_layout();
    let t = dom
        .query_selector_all_in_subtree(root, "#t")
        .expect("#t selector")
        .first()
        .copied()
        .expect("#t exists") as u32;
    assert!(dom.set_attribute(t, "class", "pic"));
    dom.computed_style_value(t, "background-image");
    let doc = dom.doc_for_test().borrow();
    assert!(doc
        .pending_background_images
        .contains("https://example.com/shadow-bg.png"));
    drop(doc);
}

#[test]
fn inline_svg_fill_changed_by_inherited_color_updates_snapshot() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><div id="wrap" style="color: rgb(10, 20, 30)"><svg class="icon" width="20" height="20" viewBox="0 0 20 20" style="fill: currentcolor"><path d="M0 0h20v20H0z"/></svg></div>"#,
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let wrap = dom.query_selector("#wrap").expect("#wrap") as u32;
    let svg = dom.query_selector("svg.icon").expect("svg.icon") as u32;
    assert_eq!(first_fill_rgb(&svg_tree(&dom, svg)), Some((10, 20, 30)));
    assert!(dom.set_attribute(wrap, "style", "color: rgb(200, 30, 40)"));
    dom.computed_style_value(svg, "color");
    dom.resolve_layout();
    assert_eq!(first_fill_rgb(&svg_tree(&dom, svg)), Some((200, 30, 40)));
}

#[test]
fn inline_svg_fill_changed_by_inherited_color_in_shadow_root_updates_snapshot() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><div id="host" style="color: rgb(10, 20, 30)"></div>"#,
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    let host = dom.query_selector("#host").expect("#host") as u32;
    let root = dom.attach_shadow(host, "open") as u32;
    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{root},"html":"<svg class=\"icon\" width=\"20\" height=\"20\" viewBox=\"0 0 20 20\" style=\"fill: currentcolor\"><path d=\"M0 0h20v20H0z\"/></svg>"}}]"#
    );
    dom.apply_ops(&ops).expect("innerHTML applied");
    dom.resolve_layout();
    let svg = dom
        .query_selector_all_in_subtree(root, ".icon")
        .expect(".icon selector")
        .first()
        .copied()
        .expect(".icon exists") as u32;
    assert_eq!(first_fill_rgb(&svg_tree(&dom, svg)), Some((10, 20, 30)));
    assert!(dom.set_attribute(host, "style", "color: rgb(40, 180, 90)"));
    dom.computed_style_value(svg, "color");
    dom.resolve_layout();
    assert_eq!(first_fill_rgb(&svg_tree(&dom, svg)), Some((40, 180, 90)));
}
