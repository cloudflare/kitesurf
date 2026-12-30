// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slotted text takes inherited values from its slot, and opacity, decorations and effects from
//! the boxes around that slot. Nothing comes from the light-tree parent it is written in.

use super::pseudo_boxes::{pixels, HEIGHT, WIDTH};
use crate::DomHandle;

fn page(content: &str) -> DomHandle {
    let html = format!(
        "<!doctype html><style>body{{margin:0;background:#fff}}#h{{color:#00f;opacity:.5;\
         font:16px/20px monospace}}</style><div id=h>{content}</div>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom
}

fn attach(dom: &DomHandle, html: &str) -> u32 {
    let host = dom.query_selector("#h").unwrap() as u32;
    let root = dom.attach_shadow(host, "open") as u32;
    let ops = serde_json::json!([{ "kind": "setInnerHtml", "node": root, "html": html }]);
    dom.apply_ops(&ops.to_string()).unwrap();
    root
}

fn set_in_shadow(dom: &DomHandle, root: u32, target: &str, name: &str, value: &str) {
    let found = dom.query_selector_all_in_subtree(root, target).unwrap();
    assert!(
        dom.set_attribute(found[0] as u32, name, value),
        "{target} {name}={value}"
    );
}

fn painted(dom: &DomHandle) -> Vec<u8> {
    dom.resolve_layout();
    pixels(dom)
}

#[test]
fn slotted_content_paints_like_content_written_in_its_place() {
    let text = "slotted";
    let unstyled = painted(&page("<div>slotted</div>"));
    for (around, slot, content) in [
        ("<div style='color:red'>@</div>", "", text),
        ("<div>@</div>", "color:red", text),
        ("<div style='text-shadow:3px 3px red'>@</div>", "", text),
        ("<div style='visibility:hidden'>@</div>", "", text),
        (
            "<div style='text-decoration:underline red'>@</div>",
            "",
            text,
        ),
        (
            "<div><span style='opacity:.4'>@</span></div>",
            "",
            "<b style='background:red'>slotted</b>",
        ),
        ("<div><span style='opacity:.4'>@</span></div>", "", text),
        (
            "<div><span style='filter:hue-rotate(90deg)'>@</span></div>",
            "",
            text,
        ),
        (
            "<div style='background:linear-gradient(90deg,red,lime);background-clip:text;\
             color:transparent'>@</div>",
            "",
            text,
        ),
    ] {
        let in_place = if slot.is_empty() {
            content.to_string()
        } else {
            format!("<span style='{slot}'>{content}</span>")
        };
        let plain = painted(&page(&around.replace('@', &in_place)));
        assert!(plain != unstyled, "{around} changes nothing");
        let slotted = page(content);
        attach(
            &slotted,
            &around.replace('@', &format!("<slot style='{slot}'></slot>")),
        );
        assert!(
            painted(&slotted) == plain,
            "{content} in {around}, slot {{{slot}}}"
        );
    }
}

#[test]
fn a_slot_without_a_box_does_not_fade_or_underline_its_text() {
    let with_slot = |style: &str| {
        let dom = page("slotted");
        attach(&dom, &format!("<div><slot style='{style}'></slot></div>"));
        painted(&dom)
    };
    let unstyled = with_slot("");
    let boxless = with_slot("opacity:.3;text-decoration:underline;filter:hue-rotate(90deg)");
    assert!(boxless == unstyled, "display: contents");
    let inline = with_slot("display:inline;opacity:.3");
    assert!(inline != unstyled, "display: inline");
}

#[test]
fn changes_around_a_slot_after_layout_match_a_fresh_page() {
    let shadow = "<style>.on{color:red}</style><div id=wrap><slot id=first></slot></div>\
        <div style='color:#0a0'><slot></slot></div>";
    for (target, name, value) in [
        ("#wrap", "class", "on"),
        ("#first", "class", "on"),
        ("#first", "name", "unused"),
    ] {
        let fresh = page("slotted");
        set_in_shadow(&fresh, attach(&fresh, shadow), target, name, value);
        let live = page("slotted");
        let root = attach(&live, shadow);
        let before = painted(&live);
        set_in_shadow(&live, root, target, name, value);
        let after = painted(&live);
        assert!(after != before, "{target} {name}={value} changes the page");
        assert!(after == painted(&fresh), "{target} {name}={value}");
    }
}
