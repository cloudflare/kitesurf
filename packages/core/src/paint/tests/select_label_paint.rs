// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A dropdown shows the label of its selected option.

use crate::paint::screenshot::ks_render_html_to_png;

fn dropdown(options: &str) -> Vec<u8> {
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0}}select{{width:120px;height:24px}}</style>\
         <select>{options}</select>"
    );
    ks_render_html_to_png(&html, "https://test.example/", 140, 40)
}

#[test]
fn a_dropdown_paints_the_selected_label() {
    let first = dropdown("<option>Apple<option>Banana");
    let second = dropdown("<option>Apple<option selected>Banana");
    assert_ne!(first, second, "each label has its own picture");
    assert_eq!(second, dropdown("<option>Banana"));
    assert_ne!(first, dropdown("<option>"), "a label is painted");
}
