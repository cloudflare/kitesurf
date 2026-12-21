// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A `position: fixed` box's `offsetParent` is its nearest ancestor that establishes its
//! containing block, and `position: relative` alone does not.
//! <https://www.w3.org/TR/css-position-3/#fixed-cb>,
//! <https://github.com/w3c/csswg-drafts/issues/12352>.

#![cfg(test)]

use crate::DomHandle;
use crate::layout::geometry::OffsetMetrics;
use crate::test_support::query_selector_id;

/// The ancestor sits at `(50, 40)` with a 5px border; the fixed child's insets are its
/// offsets from that ancestor's padding edge.
const CONTAINING_BLOCKS: [(&str, &str); 8] = [
    ("transform", "transform: translateX(10px)"),
    ("perspective", "perspective: 10px"),
    ("filter", "filter: opacity(25%)"),
    ("backdrop-filter", "backdrop-filter: blur(2px)"),
    ("contain: paint", "contain: paint"),
    ("contain: layout", "contain: layout"),
    ("will-change", "will-change: transform"),
    ("translate", "translate: 5px 0"),
];

fn offset_metrics(html: &str, selector: &str) -> OffsetMetrics {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = query_selector_id(&dom, selector);
    dom.offset_metrics_for(id)
        .expect("the element should have offset metrics")
}

fn offset_parent(html: &str, selector: &str) -> f64 {
    offset_metrics(html, selector).parent
}

fn fixed_in_ancestor(declaration: &str) -> String {
    format!(
        r#"<!DOCTYPE html><body style="margin:0">
        <div id="cb" style="margin:40px 0 0 50px;width:200px;height:120px;border:5px solid blue;{declaration}">
          <div id="t" style="position:fixed;left:12px;top:8px;width:20px;height:20px"></div>
        </div></body>"#
    )
}

#[test]
fn a_block_keeps_its_positioned_inline_offset_parent() {
    let dom = DomHandle::new(
        r#"<!doctype html><section style="padding:20px 35px;border:4px solid">
           <span id="parent" style="position:relative"><div id="target"
           style="width:110px;height:26px;margin:10px 0 0 12px"></div></span></section>"#,
        "https://example.test/",
    );
    dom.resolve_layout();
    let parent = query_selector_id(&dom, "#parent");
    let target = query_selector_id(&dom, "#target");
    let metrics = dom.offset_metrics_for(target).unwrap();
    assert_eq!(metrics.parent, f64::from(parent));
    assert_eq!((metrics.left, metrics.top), (12.0, 10.0));
    assert_eq!((metrics.width, metrics.height), (110.0, 26.0));
}

#[test]
fn vertical_inline_offsets_use_the_physical_run_dimensions() {
    for mode in ["vertical-lr", "vertical-rl"] {
        let html = format!(
            r#"<!doctype html><div style="writing-mode:{mode};height:180px;line-height:24px">
            <br><span id="text">Test</span></div>"#
        );
        let dom = DomHandle::new(&html, "https://example.test/");
        dom.resolve_layout();
        let id = query_selector_id(&dom, "#text");
        let (_, _, width, height) = dom.test_bounding_rect(id);
        let metrics = dom.offset_metrics_for(id).unwrap();
        assert!(width > 0.0 && height > 0.0);
        assert_eq!(
            (metrics.width, metrics.height),
            (f64::from(width), f64::from(height)),
            "{mode}"
        );
    }
}

#[test]
fn a_fixed_box_returns_the_ancestor_that_establishes_its_containing_block() {
    for (label, declaration) in CONTAINING_BLOCKS {
        let html = fixed_in_ancestor(declaration);
        let dom = DomHandle::new(&html, "https://example.com/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let cb_id = query_selector_id(&dom, "#cb");
        let t_id = query_selector_id(&dom, "#t");
        let metrics = dom.offset_metrics_for(t_id).expect("fixed child metrics");

        assert_eq!(metrics.parent, f64::from(cb_id), "{label}: offsetParent");
        assert_eq!(
            (metrics.left, metrics.top),
            (12.0, 8.0),
            "{label}: offsets are measured from the containing block's padding edge"
        );
    }
}

#[test]
fn inline_filters_capture_fixed_and_absolute_descendants() {
    for filter in ["brightness(100%)", "blur(0px)"] {
        let html = format!(
            r#"<!doctype html><div style="margin:40px;padding:12px">
            <span id="f" style="filter:{filter}">ABC<span id="a"
            style="position:absolute;left:1px;top:3px;width:10px;height:10px"></span><span id="b"
            style="position:fixed;left:5px;top:7px;width:10px;height:10px"></span></span></div>"#
        );
        let dom = DomHandle::new(&html, "https://example.test/");
        dom.resolve_layout();
        let rect = |selector| dom.test_bounding_rect(query_selector_id(&dom, selector));
        let (x, y, _, _) = rect("#f");
        for (child, dx, dy) in [("#a", 1.0, 3.0), ("#b", 5.0, 7.0)] {
            let (left, top, _, _) = rect(child);
            assert!((left - x - dx).abs() < 1.0, "{filter} {child}: {left} {x}");
            assert!((top - y - dy).abs() < 1.0, "{filter} {child}: {top} {y}");
        }
    }
}

#[test]
fn a_fixed_box_directly_in_body_has_no_offset_parent() {
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div id="t" style="position:fixed;left:12px;top:8px;width:20px;height:20px"></div>
    </body>"#;
    assert_eq!(offset_parent(html, "#t"), -1.0);
}

#[test]
fn a_fixed_box_ignores_margin_and_positioned_ancestors() {
    for (label, declaration) in [
        ("margin only", "margin:10px;width:100px;height:40px"),
        (
            "position: relative",
            "position:relative;width:100px;height:40px",
        ),
    ] {
        let html = format!(
            r#"<!DOCTYPE html><body style="margin:0">
            <div style="{declaration}">
              <div id="t" style="position:fixed;left:12px;top:8px;width:20px;height:20px"></div>
            </div></body>"#
        );
        assert_eq!(offset_parent(&html, "#t"), -1.0, "{label}");
    }
}

#[test]
fn a_fixed_box_under_a_transformed_root_uses_the_root_element() {
    let html = r#"<!DOCTYPE html><html style="transform: translateX(10px)"><body style="margin:0">
      <div id="t" style="position:fixed;left:12px;top:8px;width:20px;height:20px"></div>
    </body></html>"#;
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let root = query_selector_id(&dom, "html");
    let t = query_selector_id(&dom, "#t");
    let metrics = dom.offset_metrics_for(t).expect("fixed child metrics");
    assert_eq!(
        metrics.parent,
        f64::from(root),
        "the transformed root establishes the fixed containing block"
    );
}

#[test]
fn a_fixed_box_skips_a_display_contents_ancestor() {
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div style="display:contents;transform:translateX(10px)">
        <div id="t" style="position:fixed;left:12px;top:8px;width:20px;height:20px"></div>
      </div></body>"#;
    assert_eq!(offset_parent(html, "#t"), -1.0);
}

#[test]
fn an_absolute_box_still_returns_a_positioned_ancestor() {
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div id="cb" style="position:relative;width:100px;height:40px">
        <div id="t" style="position:absolute;left:12px;top:8px;width:20px;height:20px"></div>
      </div></body>"#;
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let cb_id = query_selector_id(&dom, "#cb");
    let t_id = query_selector_id(&dom, "#t");
    let metrics = dom
        .offset_metrics_for(t_id)
        .expect("absolute child metrics");
    assert_eq!(metrics.parent, f64::from(cb_id));
}

/// A slotted child whose containing block lives in the shadow tree still
/// reports a shadow-including ancestor, since CSSOM excludes shadow content
/// from `offsetParent`.
#[test]
fn a_fixed_slotted_box_uses_the_light_dom_ancestor() {
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div id="container" style="position:relative;width:200px;height:120px">
        <div id="host"></div>
      </div></body>"#;
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    let host = query_selector_id(&dom, "#host");
    let root = u32::try_from(dom.attach_shadow(host, "open")).expect("shadow root attached");
    let shadow_html = r#"<div style="transform: translateX(10px)"><slot></slot></div>"#;
    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{root},"html":"{}"}}]"#,
        shadow_html.replace('"', "\\\""),
    );
    dom.apply_ops(&ops).expect("shadow content parsed");
    let child = dom.create_element("div");
    assert!(dom.set_attribute(child, "id", "t"));
    assert!(dom.set_attribute(
        child,
        "style",
        "position:fixed;left:12px;top:8px;width:20px;height:20px"
    ));
    assert!(dom.append_child_node(host, child));
    dom.resolve_layout();

    let container = query_selector_id(&dom, "#container");
    let t = query_selector_id(&dom, "#t");
    let metrics = dom.offset_metrics_for(t).expect("fixed slotted metrics");
    assert_eq!(
        metrics.parent,
        f64::from(container),
        "the shadow-tree transform cannot be the offsetParent"
    );
}

#[test]
fn a_static_box_inside_a_shadow_root_uses_its_host_ancestor() {
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div id="container" style="position:relative;width:200px;height:120px">
        <div id="host"></div>
      </div></body>"#;
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    let host = query_selector_id(&dom, "#host");
    let root = u32::try_from(dom.attach_shadow(host, "open")).expect("shadow root attached");
    let target = dom.create_element("div");
    assert!(dom.set_attribute(target, "id", "t"));
    assert!(dom.set_attribute(target, "style", "width:20px;height:20px"));
    assert!(dom.append_child_node(root, target));
    dom.resolve_layout();

    let container = query_selector_id(&dom, "#container");
    let metrics = dom
        .offset_metrics_for(target)
        .expect("the shadow target has offset metrics");
    assert_eq!(
        metrics.parent,
        f64::from(container),
        "a box inside a shadow root reaches its host's positioned ancestor"
    );
}

#[test]
fn a_static_box_slotted_into_a_shadow_fixed_box_has_no_offset_parent() {
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div id="container" style="position:relative;width:200px;height:120px">
        <div id="host"></div>
      </div></body>"#;
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    let host = query_selector_id(&dom, "#host");
    let root = u32::try_from(dom.attach_shadow(host, "open")).expect("shadow root attached");
    let shadow_html = r#"<div style="position:fixed;width:100px;height:50px"><slot></slot></div>"#;
    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{root},"html":"{}"}}]"#,
        shadow_html.replace('"', "\\\""),
    );
    dom.apply_ops(&ops).expect("shadow content parsed");
    let child = dom.create_element("span");
    assert!(dom.set_attribute(child, "id", "t"));
    assert!(dom.set_attribute(child, "style", "width:20px;height:20px"));
    assert!(dom.append_child_node(host, child));
    dom.resolve_layout();

    let t = query_selector_id(&dom, "#t");
    let metrics = dom.offset_metrics_for(t).expect("static slotted metrics");
    assert_eq!(
        metrics.parent, -1.0,
        "a shadow-tree fixed box is not a shadow-including ancestor, and no light ancestor establishes its containing block"
    );
}

#[test]
fn a_static_box_slotted_into_a_shadow_relative_box_uses_the_light_dom_ancestor() {
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div id="container" style="position:relative;width:200px;height:120px">
        <div id="host"></div>
      </div></body>"#;
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    let host = query_selector_id(&dom, "#host");
    let root = u32::try_from(dom.attach_shadow(host, "open")).expect("shadow root attached");
    let shadow_html = r#"<div style="position:relative"><slot></slot></div>"#;
    let ops = format!(
        r#"[{{"kind":"setInnerHtml","node":{root},"html":"{}"}}]"#,
        shadow_html.replace('"', "\\\""),
    );
    dom.apply_ops(&ops).expect("shadow content parsed");
    let child = dom.create_element("span");
    assert!(dom.set_attribute(child, "id", "t"));
    assert!(dom.set_attribute(child, "style", "width:20px;height:20px"));
    assert!(dom.append_child_node(host, child));
    dom.resolve_layout();

    let container = query_selector_id(&dom, "#container");
    let t = query_selector_id(&dom, "#t");
    let metrics = dom.offset_metrics_for(t).expect("static slotted metrics");
    assert_eq!(
        metrics.parent,
        f64::from(container),
        "the shadow-tree relative box is skipped in favour of the light ancestor"
    );
}
