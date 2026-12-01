// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM View offset and IntersectionObserver geometry that does not depend on a vendor patch
//! outside `geometry.rs`: padding-edge offsets, a target's own clip-path, table roots, document
//! scroll margins, SVG stroke and ancestor clips, and a non-root `<html>` offsetParent.

#![cfg(test)]

use crate::DomHandle;
use crate::layout::geometry::OffsetMetrics;
use crate::test_support::query_selector_id;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn offset(dom: &DomHandle, selector: &str) -> OffsetMetrics {
    dom.offset_metrics_for(query_selector_id(dom, selector))
        .unwrap_or_else(|| panic!("{selector} has offset metrics"))
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.01
}

#[test]
fn a_block_offset_is_measured_from_the_offset_parents_padding_edge() {
    let dom = laid_out(
        r#"<!DOCTYPE html><style>
        * { margin: 0; padding: 0 }
        .container {
          position: relative;
          width: 150px;
          height: 100px;
          padding: 2px 10px;
          border-width: 3px 6px;
          border-style: solid;
          box-sizing: border-box;
        }
        </style><div class="container"><div id="t">x</div></div>"#,
    );
    let target = offset(&dom, "#t");
    assert!(close(target.left, 10.0), "{target:?}");
    assert!(close(target.top, 2.0), "{target:?}");
}

fn geometry_json(
    dom: &DomHandle,
    target: &str,
    root: Option<&str>,
    root_margin: Vec<f32>,
    scroll_margin: Vec<f32>,
) -> serde_json::Value {
    let target = query_selector_id(dom, target);
    let root = root
        .map(|selector| query_selector_id(dom, selector) as i32)
        .unwrap_or(-1);
    let json = dom
        .intersection_geometry(target, root, root_margin, scroll_margin, 0.0, 0.0, true)
        .unwrap_or_else(|_| panic!("intersection geometry failed"));
    serde_json::from_str(&json).expect("geometry is JSON")
}

const CLIP_TARGET: &str = r#"<!DOCTYPE html><style>
* { margin: 0 }
#container { margin: 20px; position: relative; padding: 8px; width: 0; height: 0 }
#target { position: absolute; top: 0; left: 0; width: 100px; height: 100px }
</style><div id="container"><div id="target"></div></div>"#;

#[test]
fn a_targets_own_clip_path_clips_its_intersection() {
    let dom = laid_out(CLIP_TARGET);
    let before = geometry_json(
        &dom,
        "#target",
        Some("#container"),
        vec![0.0; 8],
        vec![0.0; 8],
    );
    assert_eq!(before["isIntersecting"], true, "{before}");

    let target = query_selector_id(&dom, "#target");
    assert!(dom.set_attribute(
        target,
        "style",
        "position:absolute;top:0;left:0;width:100px;height:100px;clip-path:inset(30%)"
    ));
    dom.resolve_layout();
    let clipped = geometry_json(
        &dom,
        "#target",
        Some("#container"),
        vec![0.0; 8],
        vec![0.0; 8],
    );
    assert_eq!(clipped["isIntersecting"], false, "{clipped}");
}

#[test]
fn an_overflow_scroll_table_root_uses_its_border_box() {
    // WPT's target is out of flow; here it is in flow, so `line-height: 0` keeps the cell at
    // the inline-block's 20px instead of a font strut, leaving the table's border box at 120px.
    let dom = laid_out(
        r#"<!DOCTYPE html><body style="margin:0">
        <table id="root" style="box-sizing:border-box;overflow:scroll;border:50px solid black;
               border-spacing:0"><tr><td style="padding:0;line-height:0">
          <span id="target" style="display:inline-block;width:20px;height:20px"></span>
        </td></tr></table></body>"#,
    );
    let geometry = geometry_json(&dom, "#target", Some("#root"), vec![0.0; 8], vec![0.0; 8]);
    let bounds = &geometry["rootBounds"];
    assert_eq!(bounds["left"], 0.0, "{geometry}");
    assert_eq!(bounds["top"], 0.0, "{geometry}");
    assert_eq!(bounds["width"], 120.0, "{geometry}");
    assert_eq!(bounds["height"], 120.0, "{geometry}");
}

#[test]
fn scroll_margin_grows_the_document_scroller_with_the_root_margin() {
    let dom = laid_out(
        r#"<!DOCTYPE html><style>
        #spacer { width: 50px; height: calc(100vh + 10px) }
        #target { width: 50px; height: 50px }
        </style><div id="spacer"></div><div id="target"></div>"#,
    );
    let geometry = geometry_json(
        &dom,
        "#target",
        None,
        vec![10.0, 0.0, 10.0, 0.0, 10.0, 0.0, 10.0, 0.0],
        vec![10.0, 0.0, 10.0, 0.0, 10.0, 0.0, 10.0, 0.0],
    );
    assert_eq!(geometry["isIntersecting"], true, "{geometry}");
    let ratio = geometry["intersectionRatio"].as_f64().unwrap_or(0.0);
    assert!((ratio - 0.04).abs() < 0.001, "{geometry}");
}

const STROKE_SVG: &str = r#"<!DOCTYPE html><style>body { margin: 0 }</style>
<svg width="200" height="200">
  <rect id="t" x="10" y="10" width="50" height="50" fill="none" stroke="green" stroke-width="20"/>
</svg>"#;

#[test]
fn an_svg_target_rect_excludes_its_stroke() {
    let dom = laid_out(STROKE_SVG);
    let rect = dom.test_get_inline_aware_rect(query_selector_id(&dom, "#t"));
    assert_eq!(rect, (10.0, 10.0, 50.0, 50.0));
}

const CLIPPED_SVG: &str = r#"<!DOCTYPE html><style>body { margin: 0 }</style>
<svg viewBox="0 0 200 100" width="400">
  <clipPath id="clip"><circle cx="75" cy="50" r="20"/></clipPath>
  <g clip-path="url(#clip)">
    <rect id="t" x="50" y="25" width="100" height="50" fill="blue"/>
  </g>
</svg>"#;

const TRANSFORMED_CLIPPED_SVG: &str = r#"<!DOCTYPE html><style>
body { margin: 0 }
svg { display: block }
</style>
<div style="transform: translateX(50px)">
  <svg width="200" height="200">
    <clipPath id="clip"><rect width="100" height="100"/></clipPath>
    <g clip-path="url(#clip)">
      <rect id="t" x="20" y="20" width="50" height="50" fill="blue"/>
    </g>
  </svg>
</div>"#;

#[test]
fn an_svg_target_inside_a_transformed_ancestor_keeps_its_intersection() {
    let dom = laid_out(TRANSFORMED_CLIPPED_SVG);
    let geometry = geometry_json(&dom, "#t", None, vec![0.0; 8], vec![0.0; 8]);
    let intersection = &geometry["intersectionRect"];
    assert_eq!(intersection["left"], 70.0, "{geometry}");
    assert_eq!(intersection["top"], 20.0, "{geometry}");
    assert_eq!(intersection["width"], 50.0, "{geometry}");
    assert_eq!(intersection["height"], 50.0, "{geometry}");
    assert_eq!(geometry["isIntersecting"], true, "{geometry}");
}

#[test]
fn an_svg_target_is_clipped_by_its_ancestors_clip_path() {
    let dom = laid_out(CLIPPED_SVG);
    // CSSOM View: `getBoundingClientRect` reports the border box, which clipping never
    // moves. Only the intersection rect narrows to the clip.
    let rect = dom.test_get_inline_aware_rect(query_selector_id(&dom, "#t"));
    assert_eq!(rect, (100.0, 50.0, 200.0, 100.0));
    let geometry = geometry_json(&dom, "#t", None, vec![0.0; 8], vec![0.0; 8]);
    let intersection = &geometry["intersectionRect"];
    assert_eq!(intersection["left"], 110.0, "{geometry}");
    assert_eq!(intersection["top"], 60.0, "{geometry}");
    assert_eq!(intersection["width"], 80.0, "{geometry}");
    assert_eq!(intersection["height"], 80.0, "{geometry}");
    assert_eq!(geometry["isIntersecting"], true, "{geometry}");
}

/// A non-root `<html>` is an ordinary element: CSSOM View special-cases only the
/// root element and `body`. A positioned root is therefore a valid
/// `offsetParent` for it, while a static root is not.
/// <https://drafts.csswg.org/cssom-view-1/#dom-htmlelement-offsetparent>
#[test]
fn a_non_root_html_uses_a_positioned_root_as_its_offset_parent() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html style="position: relative"><body style="margin: 0"></body></html>"#,
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    let root = query_selector_id(&dom, "html");
    let other_html = dom.create_element("html");
    assert!(dom.set_attribute(other_html, "id", "t"));
    assert!(dom.append_child_node(root, other_html));
    dom.resolve_layout();

    assert_eq!(offset(&dom, "#t").parent, f64::from(root));

    // The root element itself still has no offsetParent.
    let root_metrics = dom
        .offset_metrics_for(root)
        .expect("the root element has offset metrics");
    assert_eq!(root_metrics.parent, -1.0);
}

#[test]
fn a_non_root_html_under_a_static_root_has_no_offset_parent() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><body style="margin: 0"></body></html>"#,
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    let root = query_selector_id(&dom, "html");
    let other_html = dom.create_element("html");
    assert!(dom.set_attribute(other_html, "id", "t"));
    assert!(dom.append_child_node(root, other_html));
    dom.resolve_layout();

    assert_eq!(offset(&dom, "#t").parent, -1.0);
}
