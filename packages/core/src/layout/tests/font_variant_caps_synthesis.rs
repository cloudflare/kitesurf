// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A caps variant the font has no feature for synthesizes the uppercase form at 0.7x size.

use crate::test_support::query_selector_id;
use crate::DomHandle;

const ARIMO: &[u8] = include_bytes!("../../../../engine/public/fonts/Arimo.ttf");

fn laid_out() -> DomHandle {
    let html = "<!DOCTYPE html><style>html,body{margin:0}\
        @font-face{font-family:plain;src:url(\"/plain.ttf\")}\
        span{display:inline-block;font-family:plain;font-size:100px;line-height:100px}\
        </style>\
        <span id=normal_lower>a</span>\
        <span id=normal_upper>A</span>\
        <span id=small_lower style=\"font-variant-caps:small-caps\">a</span>\
        <span id=small_upper style=\"font-variant-caps:small-caps\">A</span>\
        <span id=all_small_lower style=\"font-variant-caps:all-small-caps\">a</span>\
        <span id=all_small_upper style=\"font-variant-caps:all-small-caps\">A</span>\
        <span id=petite_lower style=\"font-variant-caps:petite-caps\">a</span>\
        <span id=all_petite_lower style=\"font-variant-caps:all-petite-caps\">a</span>\
        <span id=all_petite_upper style=\"font-variant-caps:all-petite-caps\">A</span>\
        <span id=unicase_lower style=\"font-variant-caps:unicase\">a</span>\
        <span id=unicase_upper style=\"font-variant-caps:unicase\">A</span>\
        <span id=tilting_lower style=\"font-variant-caps:titling-caps\">a</span>\
        <span id=tilting_upper style=\"font-variant-caps:titling-caps\">A</span>";
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(2000, 400);
    dom.doc_for_test()
        .borrow_mut()
        .deliver_font("plain", ARIMO.to_vec());
    dom.layout_dirty.set(true);
    dom.resolve_layout();
    dom
}

fn width(dom: &DomHandle, selector: &str) -> f32 {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
        .2
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.05
}

#[test]
fn synthetic_small_caps_scale_by_seven_tenths() {
    let dom = laid_out();
    let normal_lower = width(&dom, "#normal_lower");
    let normal_upper = width(&dom, "#normal_upper");
    let small_lower = width(&dom, "#small_lower");
    let small_upper = width(&dom, "#small_upper");
    let ratio = small_lower / normal_upper;
    assert!(
        (ratio - 0.700).abs() <= 0.001,
        "small-caps lowercase is 0.7 of the uppercase form: {ratio} ({small_lower} / {normal_upper})"
    );
    assert!(
        close(small_upper, normal_upper),
        "small-caps leaves uppercase alone: {small_upper} vs {normal_upper}"
    );

    let all_small_lower = width(&dom, "#all_small_lower");
    let all_small_upper = width(&dom, "#all_small_upper");
    let petite_lower = width(&dom, "#petite_lower");
    let all_petite_lower = width(&dom, "#all_petite_lower");
    let all_petite_upper = width(&dom, "#all_petite_upper");
    for (name, value) in [
        ("all-small-caps lowercase", all_small_lower),
        ("all-small-caps uppercase", all_small_upper),
        ("petite-caps lowercase", petite_lower),
        ("all-petite-caps lowercase", all_petite_lower),
        ("all-petite-caps uppercase", all_petite_upper),
    ] {
        assert!(
            close(value, small_lower),
            "{name} equals small-caps lowercase: {value} vs {small_lower}"
        );
    }

    let unicase_lower = width(&dom, "#unicase_lower");
    let unicase_upper = width(&dom, "#unicase_upper");
    assert!(
        close(unicase_upper, small_lower),
        "unicase scales uppercase only: {unicase_upper} vs {small_lower}"
    );
    assert!(
        close(unicase_lower, normal_lower),
        "unicase leaves lowercase alone: {unicase_lower} vs {normal_lower}"
    );

    let titling_lower = width(&dom, "#tilting_lower");
    let titling_upper = width(&dom, "#tilting_upper");
    assert!(
        close(titling_lower, normal_lower),
        "titling-caps leaves lowercase alone: {titling_lower} vs {normal_lower}"
    );
    assert!(
        close(titling_upper, normal_upper),
        "titling-caps leaves uppercase alone: {titling_upper} vs {normal_upper}"
    );
}

const NOTO_SERIF: &[u8] = include_bytes!("../../../../engine/public/fonts/NotoSerif.ttf");

fn laid_out_serif() -> DomHandle {
    let html = "<!DOCTYPE html><style>html,body{margin:0}\
        @font-face{font-family:plain;src:url(\"/plain.ttf\")}\
        span{display:inline-block;font-family:plain;font-size:16px;line-height:20px}\
        </style>\
        <span id=small style=\"font-variant-caps:small-caps\">alpha beta</span>\
        <span id=all_small style=\"font-variant-caps:all-small-caps\">alpha beta</span>\
        <span id=petite style=\"font-variant-caps:petite-caps\">alpha beta</span>\
        <span id=all_petite style=\"font-variant-caps:all-petite-caps\">alpha beta</span>\
        <span id=unicase_upper style=\"font-variant-caps:unicase\">ALPHA</span>\
        <span id=unicase_lower style=\"font-variant-caps:unicase\">alpha</span>\
        <span id=normal_lower>alpha</span>\
        <span id=small_lower style=\"font-variant-caps:small-caps\">alpha</span>\
        <span id=unicase_mixed style=\"font-variant-caps:unicase\">ALPHA beta</span>";
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(2000, 400);
    dom.doc_for_test()
        .borrow_mut()
        .deliver_font("plain", NOTO_SERIF.to_vec());
    dom.layout_dirty.set(true);
    dom.resolve_layout();
    dom
}

#[test]
fn petite_caps_falls_back_to_small_caps_and_unicase_uses_smcp() {
    let dom = laid_out_serif();
    let small = width(&dom, "#small");
    let petite = width(&dom, "#petite");
    let all_small = width(&dom, "#all_small");
    let all_petite = width(&dom, "#all_petite");
    assert!(
        close(petite, small),
        "petite-caps uses small-caps: {petite} vs {small}"
    );
    assert!(
        close(all_petite, all_small),
        "all-petite-caps uses all-small-caps: {all_petite} vs {all_small}"
    );
    assert!(close(small, 85.23), "small-caps reference width: {small}");
    assert!(
        close(all_petite, 85.23),
        "all-petite reference width: {all_petite}"
    );
    let unicase_upper = width(&dom, "#unicase_upper");
    let small_lower = width(&dom, "#small_lower");
    let unicase_lower = width(&dom, "#unicase_lower");
    let normal_lower = width(&dom, "#normal_lower");
    assert!(
        close(unicase_upper, small_lower),
        "unicase uppercase is a small cap: {unicase_upper} vs {small_lower}"
    );
    assert!(
        close(unicase_lower, normal_lower),
        "unicase leaves lowercase alone: {unicase_lower} vs {normal_lower}"
    );
    let mixed = width(&dom, "#unicase_mixed");
    assert!(close(mixed, 83.7), "unicase reference width: {mixed}");
}
