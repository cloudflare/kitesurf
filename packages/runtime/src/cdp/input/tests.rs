// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Input tests for UTF-16 selection offsets over UTF-8 storage.
use crate::WaveWindEngine;
use crate::traits::WaveDocument;
use super::super::dispatch_cdp;

fn page(value: &str) -> WaveWindEngine {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = format!(r#"<input id=i value="{value}">"#);
    let metrics = engine.load_page("https://example.test/", &html, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    eval(&mut engine, "document.getElementById('i').focus()");
    engine
}
fn call(engine: &mut WaveWindEngine, method: &str, params: &str) {
    let response = dispatch_cdp(engine, method, params);
    assert!(!response.contains("\"error\""), "{method}: {response}");
}
fn eval(engine: &mut WaveWindEngine, source: &str) -> String {
    engine.eval_js(source).expect("eval")
}
fn field(engine: &mut WaveWindEngine, expr: &str) -> String {
    eval(
        engine,
        &format!("(function(){{var i=document.getElementById('i'); return {expr};}})()"),
    )
}
fn key(engine: &mut WaveWindEngine, key: &str, code: &str, vk: i32) {
    for event_type in ["rawKeyDown", "keyUp"] {
        let params = format!(
            r#"{{"type":"{event_type}","key":"{key}","code":"{code}","windowsVirtualKeyCode":{vk}}}"#
        );
        call(engine, "Input.dispatchKeyEvent", &params);
    }
}
fn mouse(engine: &mut WaveWindEngine, event_type: &str, x: f64, y: f64, extra: &str) {
    let params = format!(r#"{{"type":"{event_type}","x":{x},"y":{y},"button":"left"{extra}}}"#);
    call(engine, "Input.dispatchMouseEvent", &params);
}
fn drag_all(engine: &mut WaveWindEngine) {
    let (left, right, y) = {
        let mut state = engine.state.borrow_mut();
        let node = state.page.doc.get_element_by_id("i").expect("input");
        let rect = crate::cdp::dom::client_rect_for_node(&mut state.page, node);
        let (x, y) = (f64::from(rect.x), f64::from(rect.y));
        (
            x,
            x + f64::from(rect.width),
            y + f64::from(rect.height) / 2.0,
        )
    };
    let click = r#","clickCount":1"#;
    mouse(engine, "mousePressed", left + 1.0, y, click);
    mouse(engine, "mouseMoved", right - 1.0, y, r#","buttons":1"#);
    mouse(engine, "mouseReleased", right - 1.0, y, click);
}

#[test]
fn arrow_keys_step_over_surrogate_pairs_in_utf16_units() {
    let mut engine = page("aé😀b");
    field(&mut engine, "(i.setSelectionRange(0,0), 1)");
    let mut right = vec![field(&mut engine, "String(i.selectionStart)")];
    for _ in 0..5 {
        key(&mut engine, "ArrowRight", "ArrowRight", 39);
        right.push(field(&mut engine, "String(i.selectionStart)"));
    }
    assert_eq!(right.join(","), "0,1,2,4,5,5");
    field(&mut engine, "(i.setSelectionRange(5,5), 1)");
    let mut left = vec![field(&mut engine, "String(i.selectionStart)")];
    for _ in 0..5 {
        key(&mut engine, "ArrowLeft", "ArrowLeft", 37);
        left.push(field(&mut engine, "String(i.selectionStart)"));
    }
    assert_eq!(left.join(","), "5,4,2,1,0,0");
}

#[test]
fn typing_uses_the_selected_code_points() {
    let mut engine = page("aé😀b");
    field(&mut engine, "(i.setSelectionRange(2,4), 1)");
    call(&mut engine, "Input.insertText", r#"{"text":"X"}"#);
    assert_eq!(field(&mut engine, "i.value"), "aéXb");
    let mut engine = page("aé😀b");
    field(&mut engine, "(i.setSelectionRange(3,3), 1)");
    assert_eq!(field(&mut engine, "String(i.selectionStart)"), "3");
    call(&mut engine, "Input.insertText", r#"{"text":"X"}"#);
    assert_eq!(field(&mut engine, "i.value"), "aé😀Xb");
    let mut engine = page("aé😀b");
    field(&mut engine, "(i.setSelectionRange(3,3), 1)");
    key(&mut engine, "ArrowRight", "ArrowRight", 39);
    assert_eq!(field(&mut engine, "String(i.selectionStart)"), "5");
    field(&mut engine, "(i.setSelectionRange(3,3), 1)");
    key(&mut engine, "ArrowLeft", "ArrowLeft", 37);
    assert_eq!(field(&mut engine, "String(i.selectionStart)"), "2");
}

#[test]
fn mouse_drag_selects_in_utf16_units() {
    let mut engine = page("aé😀b");
    drag_all(&mut engine);
    assert_eq!(
        field(&mut engine, "i.selectionStart + ',' + i.selectionEnd"),
        "0,5"
    );
    call(&mut engine, "Input.insertText", r#"{"text":"X"}"#);
    assert_eq!(field(&mut engine, "i.value"), "X");
    let mut ascii = page("ab");
    drag_all(&mut ascii);
    assert_eq!(
        field(&mut ascii, "i.selectionStart + ',' + i.selectionEnd"),
        "0,2"
    );
}
