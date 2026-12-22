// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

//! Inline SVG reaches usvg as serialized source, so a value only the document
//! knows (a CSS transform) has to be baked into that source or usvg measures
//! the shape without it.

use crate::DomHandle;

fn rect_of(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id >= 0, "{selector} not found");
    dom.test_get_inline_aware_rect(id as u32)
}

fn assert_rect(got: (f32, f32, f32, f32), want: (f32, f32, f32, f32), what: &str) {
    let close = |a: f32, b: f32| (a - b).abs() <= 0.5;
    assert!(
        close(got.0, want.0)
            && close(got.1, want.1)
            && close(got.2, want.2)
            && close(got.3, want.3),
        "{what}: got {got:?}, want {want:?}"
    );
}

#[test]
fn stylesheet_transform_moves_the_shape_and_its_bounds() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><style>body { margin: 0 }
        .moved { transform: translate(10px, 20px) }</style>
        <svg width="100" height="100">
          <rect class="moved" x="5" y="5" width="10" height="10"/>
        </svg>"#,
        "https://test.example/",
    );
    dom.resolve_layout();
    assert_rect(
        rect_of(&dom, "rect"),
        (15.0, 25.0, 10.0, 10.0),
        "stylesheet transform",
    );
}

#[test]
fn inline_transform_reaches_usvg_as_a_transform_attribute() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><style>body { margin: 0 }</style>
        <svg width="100" height="100">
          <g style="transform: translate(10px, 20px)">
            <rect x="5" y="5" width="10" height="10"/>
          </g>
        </svg>"#,
        "https://test.example/",
    );
    dom.resolve_layout();
    assert_rect(
        rect_of(&dom, "g"),
        (15.0, 25.0, 10.0, 10.0),
        "inline transform on the group",
    );
    assert_rect(
        rect_of(&dom, "rect"),
        (15.0, 25.0, 10.0, 10.0),
        "shape inside the transformed group",
    );
}

#[test]
fn authored_transform_attribute_survives_the_stamp() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><style>body { margin: 0 }</style>
        <svg width="100" height="100">
          <rect transform="translate(0, 5)" x="5" y="5" width="10" height="10"/>
        </svg>"#,
        "https://test.example/",
    );
    dom.resolve_layout();
    assert_rect(
        rect_of(&dom, "rect"),
        (5.0, 10.0, 10.0, 10.0),
        "authored transform attribute",
    );
}

#[test]
fn css_transform_overrides_authored_transform_attribute() {
    // CSS Transforms 1 §12: the SVG `transform` attribute is a presentation
    // attribute, so an author CSS `transform` rule overrides it rather than
    // composing with it.
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><style>body { margin: 0 }
        .moved { transform: translate(10px, 20px) }</style>
        <svg width="100" height="100">
          <rect class="moved" transform="translate(0, 5)" x="5" y="5" width="10" height="10"/>
        </svg>"#,
        "https://test.example/",
    );
    dom.resolve_layout();
    assert_rect(
        rect_of(&dom, "rect"),
        (15.0, 25.0, 10.0, 10.0),
        "css transform overrides presentation attribute",
    );
}

#[test]
fn pixel_geometry_without_a_transform_is_unchanged() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><style>body { margin: 0 }</style>
        <svg width="100" height="100">
          <rect x="20" y="30" width="10" height="12"/>
        </svg>"#,
        "https://test.example/",
    );
    dom.resolve_layout();
    assert_rect(
        rect_of(&dom, "rect"),
        (20.0, 30.0, 10.0, 12.0),
        "untransformed shape",
    );
}

#[test]
fn identity_transform_is_not_stamped() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><style>body { margin: 0 }
        .zero { transform: translate(0px, 0px) }
        .none { transform: none }</style>
        <svg width="100" height="100">
          <rect class="zero" x="20" y="30" width="10" height="12"/>
          <rect class="none" x="40" y="50" width="10" height="12"/>
        </svg>"#,
        "https://test.example/",
    );
    dom.resolve_layout();
    assert_rect(
        rect_of(&dom, "rect:first-of-type"),
        (20.0, 30.0, 10.0, 12.0),
        "zero translate",
    );
    assert_rect(
        rect_of(&dom, "rect:last-of-type"),
        (40.0, 50.0, 10.0, 12.0),
        "transform none",
    );
}

#[test]
fn a_resolve_reads_the_document_at_most_once_to_pick_ids_for_every_svg() {
    use crate::svg_snapshot::PREFIX_CHOICES;
    let choices = |id: &str, width: u32| {
        let icon =
            format!(r#"<svg width="10" height="10"><rect {id} width="5" height="5"/></svg>"#);
        let dom = DomHandle::new(&icon.repeat(12), "https://test.example/");
        dom.set_viewport(400, 300);
        dom.resolve_layout();
        // Lengths in attributes can follow the viewport, so another width renews the snapshots
        // of all of them, while the same one renews none.
        dom.set_viewport(width, 300);
        let before = PREFIX_CHOICES.get();
        let _ = dom.doc_for_test().borrow_mut().resolve_style(0.0);
        assert_eq!(dom.doc_for_test().borrow().svg_snapshots.len(), 12);
        PREFIX_CHOICES.get() - before
    };
    assert_eq!(choices("", 500), 0, "no author id is in the way");
    let reserved = r#"id="__ks_n_1""#;
    assert_eq!(choices(reserved, 500), 1, "one choice serves all");
    assert_eq!(choices(reserved, 400), 0, "nothing changed");
}
