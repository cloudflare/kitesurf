// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::*;

fn start(url: &str) {
    assert_eq!(rt_init(800.0, 600.0), 0);
    assert_eq!(unsafe { rt_parse_begin(url.as_ptr(), url.len()) }, 0);
}
fn chunk(bytes: &[u8]) -> i32 {
    unsafe { rt_parse_chunk(bytes.as_ptr(), bytes.len()) }
}
fn write(text: &str) -> i32 {
    unsafe { rt_parse_write(text.as_ptr(), text.len()) }
}
fn live_has(id: &str) -> bool {
    WASM_PARSE_STREAM.with(|slot| {
        let mut slot = slot.borrow_mut();
        let pending = slot.as_mut().expect("pending parse");
        let stream = &mut pending.stream;
        stream.with_document(|doc| doc.get_element_by_id(id).is_some())
    })
}
fn with_installed<R>(f: impl FnOnce(&wave_dom::Document) -> R) -> R {
    WASM_ENGINE.with(|cell| {
        let b = cell.borrow();
        f(&b.as_ref().expect("engine").state.borrow().page.doc)
    })
}
fn installed_text(id: &str) -> Option<String> {
    with_installed(|doc| doc.get_element_by_id(id).map(|n| doc.text_content(n)))
}

#[test]
fn paused_script_sees_only_the_prefix_and_resume_parses_the_rest() {
    start("https://example.test/");
    let script = chunk(b"<div id=one>1</div><script id=s>1</script><div id=two>2</div>");
    assert!(script > 0, "paused at script, got {script}");
    assert!(live_has("one") && live_has("s") && !live_has("two"));
    assert!(rt_parse_resume() == 0 && live_has("two"));
    assert!(rt_parse_finish(0, 0) > 0);
}

#[test]
fn write_inserts_nodes_before_the_next_parsed_one_and_writes_a_script() {
    start("https://example.test/");
    assert!(chunk(b"<div id=one></div><script id=s></script>") > 0);
    assert_eq!(write("<p id=w>w</p>"), 1);
    assert_eq!(chunk(b"<div id=two></div>"), 0);
    assert!(rt_parse_finish(0, 0) > 0);
    with_installed(|doc| {
        let html = doc.inner_html(doc.root());
        let w = html.find("id=\"w\"").expect("write");
        assert!(html.find("id=\"s\"").unwrap() < w && w < html.find("id=\"two\"").unwrap());
    });
    start("https://example.test/");
    let first = chunk(b"<script id=one>1</script>");
    assert_eq!(write("<script id=w>2</script>"), 1);
    let written = rt_parse_resume();
    assert!(first > 0 && written > 0 && written != first);
    assert!(rt_parse_finish(0, 0) > 0);
    assert_eq!(installed_text("w"), Some("2".to_owned()));
}
#[test]
fn abort_drops_the_parse_and_keeps_the_previous_page() {
    start("https://example.test/");
    assert_eq!(chunk(b"<div id=before>keep</div>"), 0);
    assert!(rt_parse_finish(0, 0) > 0);
    start("https://example.test/next");
    assert!(chunk(b"<div id=after>new</div><script id=s></script>") > 0);
    assert_eq!(rt_parse_abort(), 0);
    with_installed(|doc| {
        assert!(doc.get_element_by_id("before").is_some());
        assert!(doc.get_element_by_id("after").is_none());
    });
}
#[test]
fn finish_after_a_mid_stream_error_keeps_the_prefix_and_split_chars_stay_whole() {
    start("https://example.test/");
    assert_eq!(chunk(b"<div id=one>kept</div>"), 0);
    assert!(rt_parse_finish(0, 0) > 0);
    assert_eq!(installed_text("one"), Some("kept".to_owned()));
    start("https://example.test/");
    assert_eq!(chunk(b"<p id=one>caf\xc3"), 0);
    assert_eq!(chunk(b"\xa9</p>"), 0);
    assert!(rt_parse_finish(0, 0) > 0);
    assert_eq!(installed_text("one"), Some("caf\u{e9}".to_owned()));
}
