// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! css-align-3 keywords that Stylo 0.24 lacks (vendor patch stylo-0.24.0/0027).

use crate::DomHandle;
use crate::style::cssom::{init_style_prefs, ks_get_property_value};

fn specified(property: &str, value: &str) -> String {
    init_style_prefs();
    ks_get_property_value(&format!("{property}: {value}"), property)
}

fn computed(property: &str, value: &str) -> String {
    let html = format!(r#"<!DOCTYPE html><div id="t" style="{property}: {value}"></div>"#);
    let dom = DomHandle::new(&html, "https://test.example/");
    let id = dom.query_selector("#t").expect("query parses");
    assert!(id > 0, "#t not found");
    dom.computed_style_value(id as u32, property)
        .unwrap_or_default()
}

#[test]
fn flow_start_and_flow_end_parse_for_every_alignment_property() {
    for property in [
        "align-content",
        "justify-content",
        "align-items",
        "justify-items",
        "align-self",
        "justify-self",
    ] {
        for value in [
            "flow-start",
            "flow-end",
            "safe flow-start",
            "unsafe flow-end",
        ] {
            assert_eq!(specified(property, value), value, "{property}: {value}");
            assert_eq!(computed(property, value), value, "{property}: {value}");
        }
    }
    assert_eq!(
        specified("place-content", "flow-start flow-end"),
        "flow-start flow-end"
    );
    assert_eq!(specified("align-content", "flow-start safe"), "");
}

#[test]
fn flex_start_and_flex_end_compute_to_flow_start_and_flow_end() {
    assert_eq!(specified("align-content", "flex-start"), "flex-start");
    assert_eq!(computed("align-content", "flex-start"), "flow-start");
    assert_eq!(computed("justify-content", "flex-end"), "flow-end");
    assert_eq!(computed("align-items", "safe flex-end"), "safe flow-end");
    assert_eq!(
        computed("justify-items", "unsafe flex-start"),
        "unsafe flow-start"
    );
    assert_eq!(computed("align-self", "flex-start"), "flow-start");
    assert_eq!(computed("justify-self", "flex-end"), "flow-end");
    assert_eq!(
        specified("place-content", "normal flex-start"),
        "normal flex-start"
    );
}
