// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A rect read of offscreen text shapes the paragraph it needs and leaves the others evicted.
//! A paragraph's own rect needs no text at all.

use super::inline_eviction::{is_evicted, page, setup_with};
use crate::layout::client_rects::{element_rects, range_rects};
use crate::layout::geometry::{
    bounding_rect_for_node, content_rects, ensure_node_inline_shaped, push_rect_numbers, Rect,
};
use crate::test_support::{intersection, query_selector_id};
use crate::wave_doc::WaveDoc;
use crate::DomHandle;
use wave_layout::far_text::TEXT_BUDGET;

const PARAGRAPHS: usize = 120;

fn setup() -> (DomHandle, DomHandle) {
    let html = page(PARAGRAPHS);
    (setup_with(&html, None), setup_with(&html, Some(2.0)))
}

/// Reads the rect the way IntersectionObserver does and then the way `getBoundingClientRect`
/// does, whose own export needs a JS host to build its result.
fn read(dom: &DomHandle, id: &str) -> (f32, f32, f32, f32) {
    let node = dom.query_selector(&format!("#{id}"));
    let node = node.expect("selector parses") as u32;
    let read = intersection(dom, node, -1, [[0.0; 8]; 2]);
    assert!(read["target"]["width"] != 0.0, "{id} has no geometry");
    let node = dom.resolve_node_id(node).expect("live element");
    let mut doc = dom.doc_for_test().borrow_mut();
    ensure_node_inline_shaped(&mut doc, node);
    let rect = bounding_rect_for_node(&doc, node);
    (rect.x, rect.y, rect.width, rect.height)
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

#[test]
fn reading_every_link_of_a_long_page_keeps_few_lines() {
    let words = "some words around a link ".repeat(24);
    let paragraphs = (0..400).map(|i| format!("<p>{words}<a id=a{i}>link</a> {words}</p>"));
    let html = format!("<!DOCTYPE html><body>{}", paragraphs.collect::<String>());
    let (keep, evict) = (setup_with(&html, None), setup_with(&html, Some(2.0)));
    let bytes = |dom: &DomHandle| {
        let doc = dom.doc_for_test().borrow();
        doc.layout.fragments().text_bytes()
    };
    let all = bytes(&keep);
    assert!(all > 2 * TEXT_BUDGET, "the page has only {all} bytes");
    let paragraph = all / 400;
    for i in 0..400 {
        assert_same_rect(&keep, &evict, &format!("a{i}"));
        let kept = bytes(&evict);
        assert!(kept <= TEXT_BUDGET + 2 * paragraph, "{kept} bytes at {i}");
    }
}

const FAR_BELOW: &str = "<!DOCTYPE html><style>\
    body { margin: 0; font: 16px/18px serif } p { margin: 0 }\
    .columns { columns: 2; column-gap: 0; column-fill: auto; width: 200px; height: 50px }\
    .narrow { width: 60px } span { display: block }</style><div style='height: 5000px'></div>\
    <div class=columns><span style='position:absolute;width:0;height:0'></span>\
    <p id=cut>some words that wrap in a column and <b id=bold>bold</b> ones \
    before <a id=cut-link>a link that is on several lines</a> of it</p><p id=after>after it</p>\
    <div id=box><p>nested</p></div></div>\
    <p class=narrow>see <a id=wrapped>a link on <i id=nested>many lines</i> of text</a> here</p>\
    <p>one <b id=single>line</b> only</p>\
    <p class=narrow><a id=split>before the block <span>block</span> and after it</a></p>";

const PLACES: [&str; 9] = [
    "#cut",
    "#bold",
    "#cut-link",
    "#after",
    "#box",
    "#wrapped",
    "#nested",
    "#single",
    "#split",
];

type Read = fn(&DomHandle, u32) -> String;

fn numbers(rects: &[Rect]) -> String {
    let rects = rects.iter().map(|r| (r.x, r.y, r.width, r.height));
    format!("{:?}", rects.collect::<Vec<_>>())
}

const READS: [(&str, Read); 5] = [
    ("intersection", |dom, node| {
        intersection(dom, node, -1, [[0.0; 8]; 2]).to_string()
    }),
    ("offset", |dom, node| {
        let offset = dom.offset_metrics_for(node).expect("offset metrics");
        format!("{offset:?}")
    }),
    ("content rects", |dom, node| {
        let node = dom.resolve_node_id(node).expect("live element");
        let mut doc = dom.doc_for_test().borrow_mut();
        numbers(&content_rects(&mut doc, node))
    }),
    ("client rects", |dom, node| {
        let node = dom.resolve_node_id(node).expect("live element");
        let mut doc = dom.doc_for_test().borrow_mut();
        numbers(&element_rects(&mut doc, node))
    }),
    ("range", |dom, node| {
        let children = dom.child_ids(node).len();
        let node = dom.resolve_node_id(node).expect("live element");
        let mut doc = dom.doc_for_test().borrow_mut();
        numbers(&range_rects(&mut doc, (node, 0), (node, children)))
    }),
];

fn shape_all_text(dom: &DomHandle) {
    let mut doc = dom.doc_for_test().borrow_mut();
    let WaveDoc {
        dom: document,
        layout,
        text,
        ..
    } = &mut *doc;
    layout.set_inline_eviction_enabled(false);
    assert!(layout.ensure_visible_inline_shaped(document, text) > 0);
}

#[test]
fn a_read_far_below_gives_what_it_gives_once_all_text_is_shaped() {
    let keep = setup_with(FAR_BELOW, None);
    for selector in PLACES {
        for (name, read) in READS {
            let evict = setup_with(FAR_BELOW, Some(2.0));
            assert!(is_evicted(&evict, "cut"), "the columns are out of sight");
            let node = query_selector_id(&evict, selector);
            let before = read(&evict, node);
            shape_all_text(&evict);
            assert_eq!(before, read(&evict, node), "{name} of {selector}");
            assert_eq!(before, read(&keep, node), "{name} of {selector}: kept");
        }
    }
}

#[test]
fn a_range_in_an_offscreen_sticky_box_has_the_rects_of_its_text() {
    let html = "<!DOCTYPE html><style>body { margin: 0; font: 16px/18px serif }\
        #pin { position: sticky; top: 0; width: 60px }</style><div style='height: 5000px'></div>\
        <div id=pin>some text that wraps</div>";
    let [keep, evict] = [None, Some(2.0)].map(|eviction| {
        let dom = setup_with(html, eviction);
        let text = dom.child_ids(query_selector_id(&dom, "#pin"))[0];
        let text = dom.resolve_node_id(text).expect("live text");
        let mut doc = dom.doc_for_test().borrow_mut();
        let rects = range_rects(&mut doc, (text, 0), (text, 20));
        assert!(rects.len() > 1, "one rect for each line");
        numbers(&rects)
    });
    assert_eq!(keep, evict);
}

#[test]
fn text_that_scrolls_into_view_has_one_rect_for_each_line_of_an_element() {
    let keep = setup_with(FAR_BELOW, None);
    let evict = setup_with(FAR_BELOW, Some(2.0));
    for dom in [&keep, &evict] {
        dom.set_page_scroll(0.0, 4900.0);
        dom.render_scene(0, 4900, 0, 0, false, true);
    }
    for selector in PLACES {
        let node = query_selector_id(&evict, selector);
        let rects = evict.test_client_rects(node);
        assert_eq!(rects, keep.test_client_rects(node), "{selector}");
    }
    let count = |selector| {
        let node = query_selector_id(&evict, selector);
        evict.test_client_rects(node).len()
    };
    assert_eq!(count("#single"), 1);
    assert!(count("#wrapped") > 1 && count("#cut-link") > 1);
}

const LINK_PAGE: &str = "<!DOCTYPE html><style>\
    body { margin: 0; font: 16px/18px serif } p { margin: 0 }\
    .narrow { width: 120px } .rel { position: relative } .bordered { border: 1px solid }\
    </style><div style='height: 5000px'></div>\
    <p id=p-plain class=narrow><a id=plain-link>a plain link over two lines</a></p>\
    <p id=p-border class=narrow><a id=border-link class=bordered>a bordered link on two lines</a></p>\
    <p id=p-rel class=narrow><a id=rel-link class=rel>a relative link on two lines</a></p>\
    <p id=p-img class=narrow><a id=img-link>text <img id=pic width=8 height=8></a></p>\
    <p id=p-empty class=narrow><a id=empty-link></a> after the empty link</p>";

const LINK_CASES: [(&str, &str); 5] = [
    ("p-plain", "plain-link"),
    ("p-border", "border-link"),
    ("p-rel", "rel-link"),
    ("p-img", "img-link"),
    ("p-empty", "empty-link"),
];

/// Scroll `node` to the top as `scrollIntoView` does, then hit the middle of its rect.
fn scroll_to_and_hit(dom: &DomHandle, node: u32) -> String {
    let _ = intersection(dom, node, -1, [[0.0; 8]; 2]);
    let (x, y, width, height) = dom.test_get_inline_aware_rect(node);
    let scroll = y.max(0.0) as i32;
    dom.set_page_scroll(0.0, f64::from(scroll));
    dom.render_scene(0, scroll, 0, 0, false, true);
    let hit = dom.element_from_point(x + width / 2.0, y + height / 2.0);
    format!("scroll {scroll}, hit {hit}")
}

type LinkRead = fn(&DomHandle, u32) -> String;

const LINK_READS: [(&str, LinkRead); 5] = [
    ("client rects", |dom, node| {
        let node = dom.resolve_node_id(node).expect("live element");
        let mut doc = dom.doc_for_test().borrow_mut();
        numbers(&element_rects(&mut doc, node))
    }),
    ("bounding rect", |dom, node| {
        let _ = intersection(dom, node, -1, [[0.0; 8]; 2]);
        format!("{:?}", dom.test_get_inline_aware_rect(node))
    }),
    ("offset", |dom, node| {
        let offset = dom.offset_metrics_for(node).expect("offset metrics");
        format!("{offset:?}")
    }),
    ("scroll into view", scroll_to_and_hit),
    ("resize observer", |dom, node| {
        format!("{:?}", dom.resize_observer_boxes(node, true))
    }),
];

#[test]
fn a_link_far_below_reads_like_one_without_eviction() {
    for (paragraph_id, link_id) in LINK_CASES {
        for (name, read) in LINK_READS {
            let keep = setup_with(LINK_PAGE, None);
            let evict = setup_with(LINK_PAGE, Some(2.0));
            assert!(
                is_evicted(&evict, paragraph_id),
                "{paragraph_id} starts evicted"
            );
            let selector = format!("#{link_id}");
            let node = query_selector_id(&evict, &selector);
            let keep_node = query_selector_id(&keep, &selector);
            let want = read(&keep, keep_node);
            let got = read(&evict, node);
            assert_eq!(want, got, "{name} of {selector}");
        }
    }
}

#[test]
fn rect_numbers_keep_the_f32_values_and_has_box() {
    let rects = [
        Rect {
            x: -0.0,
            y: 1.5,
            width: f32::INFINITY,
            height: f32::NAN,
            has_box: None,
        },
        Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            has_box: Some(false),
        },
        Rect::resolved(1.0, 2.0, 3.0, 4.0),
    ];
    let mut numbers = Vec::new();
    for rect in &rects {
        push_rect_numbers(rect, &mut numbers);
    }
    assert_eq!(numbers.len(), rects.len() * 5);
    assert!(
        numbers[0] == 0.0 && numbers[0].is_sign_negative(),
        "keeps -0"
    );
    assert_eq!(numbers[1], 1.5);
    assert_eq!(numbers[2], f64::INFINITY);
    assert!(numbers[3].is_nan());
    assert_eq!(numbers[4], 0.0, "no hasBox");
    assert_eq!(&numbers[5..10], &[0.0, 0.0, 0.0, 0.0, 1.0]);
    assert_eq!(&numbers[10..15], &[1.0, 2.0, 3.0, 4.0, 2.0]);
}
