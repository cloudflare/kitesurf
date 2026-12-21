// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The UA sheet gives both text controls `display: inline-block`; the HTML
//! rendering section states it for `<textarea>` as well as `<input>`.
//! https://html.spec.whatwg.org/multipage/rendering.html#the-textarea-element-rendering

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;

const PAGE: &str = concat!(
    "<!DOCTYPE html><body style=\"margin:0\">",
    "<textarea id=textarea></textarea><input id=input>",
    "<div id=div></div><span id=span></span>",
);

fn laid_out() -> DomHandle {
    let dom = DomHandle::new(PAGE, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn computed_display(dom: &DomHandle, selector: &str) -> String {
    let id = query_selector_id(dom, selector);
    dom.computed_style_value(id, "display")
        .expect("display longhand serializes")
}

#[test]
fn a_textarea_is_an_inline_block() {
    assert_eq!(computed_display(&laid_out(), "#textarea"), "inline-block");
}

// Negative controls: the neighbouring UA defaults stay put.
#[test]
fn other_ua_displays_are_unchanged() {
    let dom = laid_out();
    assert_eq!(computed_display(&dom, "#input"), "inline-block");
    assert_eq!(computed_display(&dom, "#div"), "block");
    assert_eq!(computed_display(&dom, "#span"), "inline");
}
