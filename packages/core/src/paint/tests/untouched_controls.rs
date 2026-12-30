// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checkboxes and radio buttons paint before any script has touched them.

use super::pseudo_boxes::{dom, pixels};

fn painted(control: &str) -> usize {
    let html = format!("<!DOCTYPE html><body style=\"margin:0\">{control}");
    pixels(&dom(&html))
        .chunks_exact(4)
        .filter(|pixel| pixel[..3] != [255, 255, 255])
        .count()
}

#[test]
fn untouched_checkboxes_and_radio_buttons_paint_their_state() {
    for kind in ["checkbox", "radio"] {
        let off = painted(&format!("<input type={kind}>"));
        let on = painted(&format!("<input type={kind} checked>"));
        assert!(off > 0, "an unchecked {kind} painted nothing");
        assert!(
            on > off,
            "{kind}: checked painted {on} pixels, unchecked {off}"
        );
    }
    assert_eq!(
        painted("<input type=checkbox style=\"visibility:hidden\">"),
        0
    );
}
