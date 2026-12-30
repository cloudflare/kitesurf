// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A closed select with `appearance: base-select` is a container for its label and an icon.

use crate::DomHandle;

const STYLE: &str = "<!DOCTYPE html><style>body{margin:0;font:10px/20px Ahem}\
    div{display:flow-root}i{display:inline-block;width:4px;height:4px}\
    .base{appearance:base-select}</style>";

fn laid_out(body: &str) -> DomHandle {
    let dom = DomHandle::new(&format!("{STYLE}{body}"), "https://test.example/");
    dom.set_viewport(800, 600);
    super::form_control_baseline::deliver_ahem(&dom);
    dom.resolve_layout();
    dom
}

fn node(dom: &DomHandle, id: &str) -> u32 {
    let node = dom.query_selector(&format!("#{id}")).expect("query");
    assert!(node > 0, "no element with id {id}");
    node as u32
}

#[track_caller]
fn assert_rect(dom: &DomHandle, id: &str, want: [f32; 4]) {
    let (x, y, width, height) = dom.test_get_inline_aware_rect(node(dom, id));
    let got = [x, y, width, height];
    let is_close = got.iter().zip(&want).all(|(a, b)| (a - b).abs() <= 0.05);
    assert!(is_close, "{id}: got {got:?}, want {want:?}");
}

#[test]
fn a_base_select_holds_its_label_and_an_icon() {
    let dom = laid_out(
        "<div><i id=r1></i><select class=base id=empty style='width:100px;line-height:30px'>\
         <option></select></div>\
         <div><i id=r2></i><select class=base id=tall style='width:100px;height:80px'>\
         <option></select></div>\
         <div><select class=base id=small style='font-size:4px;line-height:4px'>\
         <option></select></div>\
         <div><select class=base id=narrow style='width:5px'><option></select></div>\
         <div><select class=base id=text><option>XXX<option>XXXXXXXX</select></div>\
         <div style='display:flex;width:20px'><select class=base id=item>\
         <option>XXXXX</select></div>\
         <div style='display:flex;width:20px'><select class=base id=item0 style='min-width:0'>\
         <option>XXXXX</select></div>\
         <div><select class=base id=bare style='padding:0;border:0;min-height:0'>\
         <option>XXX</select></div>\
         <div><select class=base id=own style='width:200px'>\
         <button><b id=x style='display:block;width:30px;height:40px'></b></button>\
         <option>A</select></div>\
         <div style='font-size:20px'><select class=base id=big><option>XXX</select></div>\
         <div><select class=base id=block style='display:block'><option>XXX</select></div>",
    );
    for (id, want) in [
        ("r1", [0.0, 29.5, 4.0, 4.0]),
        ("empty", [4.0, 0.0, 100.0, 37.0]),
        ("r2", [0.0, 113.0, 4.0, 4.0]),
        ("tall", [4.0, 40.5, 100.0, 80.0]),
        ("small", [0.0, 124.0, 24.0, 24.0]),
        ("narrow", [0.0, 153.0, 24.0, 27.0]),
        ("text", [0.0, 183.5, 53.59, 27.0]),
        ("item", [0.0, 210.5, 73.59, 27.0]),
        ("item0", [0.0, 237.5, 20.0, 27.0]),
        ("bare", [0.0, 264.5, 41.59, 20.0]),
        ("own", [0.0, 284.5, 200.0, 47.0]),
        ("x", [6.0, 288.0, 30.0, 40.0]),
        ("big", [0.0, 335.0, 105.19, 32.0]),
        ("block", [0.0, 367.0, 800.0, 47.0]),
    ] {
        assert_rect(&dom, id, want);
    }
}

#[test]
fn a_base_select_follows_its_label_and_its_appearance() {
    let dom = laid_out("<div><select id=s style='display:block'><option>XXX</select></div>");
    let select = node(&dom, "s");
    dom.set_attribute(select, "class", "base");
    dom.resolve_layout();
    assert_rect(&dom, "s", [0.0, 0.0, 800.0, 47.0]);
    dom.set_attribute(select, "style", "");
    dom.resolve_layout();
    assert_rect(&dom, "s", [0.0, 0.0, 53.59, 27.0]);
    assert!(dom.set_select_label(select, Some("XXXXX".to_owned())));
    dom.resolve_layout();
    assert_rect(&dom, "s", [0.0, 0.0, 73.59, 27.0]);
}

#[test]
fn the_page_can_style_the_picker_icon() {
    let dom = laid_out(
        "<style>.none::picker-icon{display:none}.wide::picker-icon{width:20px;height:40px}\
         select, ::picker(select){appearance:base-select}</style>\
         <div><select id=s class=none><option>XXX</select></div>",
    );
    assert_rect(&dom, "s", [0.0, 0.0, 42.0, 27.0]);
    dom.set_attribute(node(&dom, "s"), "class", "wide");
    dom.resolve_layout();
    assert_rect(&dom, "s", [0.0, 0.0, 67.0, 47.0]);
    dom.set_attribute(node(&dom, "s"), "class", "");
    dom.resolve_layout();
    assert_rect(&dom, "s", [0.0, 0.0, 53.59, 27.0]);
}

#[test]
fn a_listbox_keeps_its_own_look_with_base_select() {
    let size = |class: &str| {
        let dom = laid_out(&format!(
            "<select class='{class}' id=s size=3><option>XXX</select>"
        ));
        let (_, _, width, height) = dom.test_get_inline_aware_rect(node(&dom, "s"));
        (width, height)
    };
    assert_eq!(size("base"), size(""));
}
