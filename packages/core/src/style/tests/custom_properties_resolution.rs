// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;

fn computed(dom: &DomHandle, sel: &str, prop: &str) -> String {
    let id = crate::test_support::query_selector_id(dom, sel);
    dom.computed_style_value(id, prop).unwrap_or_default()
}

#[test]
fn custom_property_aliases_leaf_substitution_and_cycles() {
    let html = r##"<!DOCTYPE html>
    <html><head><style>
        :root {
            --base: rgb(10, 20, 30);
            --alias: var(--base);
            --composed: var(--base);
            --fallback-hit: var(--missing, rgb(40, 50, 60));
            --cyc-a: var(--cyc-b);
            --cyc-b: var(--cyc-a);
        }
        #deep {
            --d1: 1px;
        }
        #deep > div { --d2: 2px; }
        #deep > div > div { --d3: 3px; }
        #deep > div > div > div {
            --d4: var(--alias);
            color: var(--d4);
            background-color: var(--fallback-hit);
            border-color: var(--cyc-a, rgb(70, 80, 90));
        }
    </style></head><body>
        <div id="deep"><div><div><div id="leaf">ok</div></div></div></div>
    </body></html>"##;

    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    assert_eq!(computed(&dom, "#leaf", "color"), "rgb(10, 20, 30)");
    assert_eq!(
        computed(&dom, "#leaf", "background-color"),
        "rgb(40, 50, 60)"
    );
    // Cyclic `--cyc-a` / `--cyc-b` must become IACVT and fall back to the var() fallback.
    assert_eq!(
        computed(&dom, "#leaf", "border-top-color"),
        "rgb(70, 80, 90)"
    );
    assert_eq!(computed(&dom, "#leaf", "--alias"), "rgb(10, 20, 30)");
    assert_eq!(computed(&dom, "#leaf", "--d1"), "1px");
    assert_eq!(computed(&dom, "#leaf", "--d2"), "2px");
    assert_eq!(computed(&dom, "#leaf", "--d3"), "3px");
}
