// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;

const PAGE: &str = r#"<!DOCTYPE html><html><head><style>
form { display: block; width: 10px; height: 5px; border: 0; margin: 0; padding: 0; }
form:valid { width: 80px; }
form:invalid { width: 50px; }
input { display: none; }
</style></head><body><form id="f"><input id="i" required></form></body></html>"#;

#[test]
fn form_invalid_width_follows_an_edit_after_resolve_layout() {
    let dom = DomHandle::new(PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let form = dom.query_selector("#f").expect("form selector") as u32;
    let input = dom.query_selector("#i").expect("input selector") as u32;
    assert_eq!(dom.test_bounding_rect(form).2, 50.0);

    assert!(dom.set_input_text(input, "x"));
    dom.resolve_layout();
    assert_eq!(dom.test_bounding_rect(form).2, 80.0);

    assert!(dom.set_input_text(input, ""));
    dom.resolve_layout();
    assert_eq!(dom.test_bounding_rect(form).2, 50.0);
}
