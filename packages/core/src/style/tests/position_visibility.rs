// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! position-visibility's singular keywords (vendor patch stylo-0.24.0/0028).

use crate::DomHandle;
use crate::style::cssom::{init_style_prefs, ks_get_property_value};

fn specified(value: &str) -> String {
    init_style_prefs();
    ks_get_property_value(
        &format!("position-visibility: {value}"),
        "position-visibility",
    )
}

fn computed(style: &str) -> String {
    let html = format!(r#"<!DOCTYPE html><div id="t" style="{style}"></div>"#);
    let dom = DomHandle::new(&html, "https://test.example/");
    let id = dom.query_selector("#t").expect("query parses");
    assert!(id > 0, "#t not found");
    dom.computed_style_value(id as u32, "position-visibility")
        .unwrap_or_default()
}

#[test]
fn initial_value_is_anchor_visible() {
    assert_eq!(computed(""), "anchor-visible");
}

#[test]
fn keywords_serialize_in_canonical_order() {
    assert_eq!(specified("anchor-valid"), "anchor-valid");
    assert_eq!(
        specified("no-overflow anchor-visible anchor-valid"),
        "anchor-valid anchor-visible no-overflow"
    );
    assert_eq!(
        computed("position-visibility: no-overflow anchor-valid"),
        "anchor-valid no-overflow"
    );
}

#[test]
fn anchors_visible_is_a_legacy_alias_and_anchors_valid_is_gone() {
    // As in Chrome: the old plural `anchors-visible` still parses; `anchors-valid` does not.
    assert_eq!(specified("anchors-visible"), "anchor-visible");
    assert_eq!(specified("anchors-visible anchor-visible"), "");
    assert_eq!(specified("anchors-valid"), "");
    assert_eq!(specified("always anchor-valid"), "");
}
