// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A rect read of offscreen text shapes the paragraph it needs and leaves the others evicted.
//! A paragraph's own rect needs no text at all.

use super::inline_eviction::{is_evicted, page, setup_with};
use crate::DomHandle;

const PARAGRAPHS: usize = 120;

fn setup() -> (DomHandle, DomHandle) {
    let html = page(PARAGRAPHS);
    (setup_with(&html, None), setup_with(&html, Some(2.0)))
}

/// Reads the rect the way IntersectionObserver does, which shapes evicted text on demand like
/// `getBoundingClientRect`, whose own export needs a JS host to build its result.
fn read(dom: &DomHandle, id: &str) -> (f32, f32, f32, f32) {
    let node = dom.query_selector(&format!("#{id}"));
    let node = node.expect("selector parses") as u32;
    let read = dom.intersection_geometry(node, -1, Vec::new(), Vec::new(), 0.0, 0.0, true);
    assert!(read.is_ok(), "{id} has no geometry");
    dom.test_get_inline_aware_rect(node)
}

fn assert_same_rect(keep: &DomHandle, evict: &DomHandle, id: &str) {
    let (want, got) = (read(keep, id), read(evict, id));
    let close = |a: f32, b: f32| (a - b).abs() < 0.05;
    let same = close(want.0, got.0) && close(want.1, got.1);
    let same = same && close(want.2, got.2) && close(want.3, got.3);
    assert!(want.2 > 0.0 && same, "{id}: want {want:?}, got {got:?}");
}

#[test]
fn reading_every_paragraph_shapes_none_of_the_offscreen_ones() {
    let (keep, evict) = setup();
    let ids: Vec<String> = (0..PARAGRAPHS).map(|i| format!("p{i}")).collect();
    let evicted = |id: &&String| is_evicted(&evict, id);
    let before = ids.iter().filter(evicted).count();
    assert!(before > PARAGRAPHS / 2, "most paragraphs start evicted");
    for id in &ids {
        assert_same_rect(&keep, &evict, id);
    }
    assert_eq!(ids.iter().filter(evicted).count(), before);
}

#[test]
fn reading_a_span_shapes_only_its_paragraph() {
    let (keep, evict) = setup();
    for id in ["p56", "p57", "p65"] {
        assert!(is_evicted(&evict, id), "{id} starts evicted");
    }
    assert_same_rect(&keep, &evict, "s57");
    assert!(!is_evicted(&evict, "p57"), "its own paragraph");
    assert!(is_evicted(&evict, "p56") && is_evicted(&evict, "p65"));
    for i in (1..PARAGRAPHS).step_by(8) {
        assert_same_rect(&keep, &evict, &format!("s{i}"));
    }
}
