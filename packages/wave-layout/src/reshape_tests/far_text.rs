// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text that was on screen loses its lines again far from it, and gets the same ones back. No page
//! can tell that they were gone.

use super::containers::{cases, describe_lines, evicted, first_difference, fragments, STYLE};
use super::{Page, HEAD, PARAGRAPH};
use crate::far_text::TEXT_BUDGET;
use crate::fc::inline::{reset_shape_calls, shape_calls};
use crate::lookup_steps::during;
use crate::fragment::{Fragment, FragmentPayload};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::query::absolute_border_rect;
use crate::FragmentId;
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::NodeId;

const SCREEN: f32 = 600.0;
const SCREENS: usize = 400;
const PARAGRAPHS_PER_SCREEN: usize = 4;

impl Page {
    fn layout(&mut self) {
        let Self { doc, text, engine } = self;
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(doc, text);
    }

    /// Bring the text below the spacer on screen, and drop its lines once it is far away. No page
    /// here is large enough for the engine to do that on its own.
    fn visit_and_leave(&mut self) {
        self.scroll_to(5000.0);
        self.engine.set_page_scroll(0.0, 0.0);
        self.engine.drop_far_lines();
    }

    /// What the host does for a frame at `y`, which returns the bytes of the lines that were left
    /// before the frame shaped its own.
    fn frame_at(&mut self, y: f32) -> usize {
        self.engine.evict_far_text();
        let bytes = self.engine.fragments().text_bytes();
        self.scroll_to(y);
        bytes
    }

    fn lines(&self, node: NodeId) -> Vec<String> {
        describe_lines(self.engine.fragments(), self.fragment(node))
    }

    fn set_style(&mut self, node: NodeId, style: &str) {
        let name = LocalName::from("style");
        assert!(self
            .doc
            .set_attr(node, name, NamespaceId::None, None, style));
        self.layout();
    }

    fn set_width(&mut self, width: f32) {
        let viewport = wave_dom::Viewport {
            width,
            height: 720.0,
            ..self.doc.viewport()
        };
        self.doc.set_viewport(viewport);
        self.layout();
    }
}

fn large_paragraphs() -> String {
    let plain = "<p>some words that wrap onto several lines at a narrow width</p>";
    let marked =
        "<p>some <a>linked words</a> and <strong>bold words</strong><br>more words that wrap</p>";
    format!("{}{}", plain.repeat(4200), marked.repeat(4))
}

#[test]
fn resize_replays_far_paragraphs_without_shaping() {
    let body = large_paragraphs();
    let mut page = Page::new(&body, true);
    page.set_width(800.0);
    for width in [800.0, 400.0, 1000.0] {
        if width != 800.0 {
            reset_shape_calls();
        }
        page.set_width(width);
        if width != 800.0 {
            assert_eq!(shape_calls(), 0, "far text shaped at {width}");
        }
        let mut fresh = Page::new(&body, false);
        fresh.set_width(width);
        let nodes = page.select("p");
        for (node, fresh_node) in nodes.into_iter().zip(fresh.select("p")) {
            assert_eq!(
                page.engine.client_rects(node),
                fresh.engine.client_rects(fresh_node),
                "{width} {node:?}"
            );
        }
    }
}

fn mutate_far_inputs(page: &mut Page) {
    let paragraphs = page.select("p");
    let style = LocalName::from("style");
    assert!(page.doc.set_attr(
        paragraphs[0],
        style.clone(),
        NamespaceId::None,
        None,
        "font-size:20px",
    ));
    let text = page
        .doc
        .links(paragraphs[1])
        .and_then(|links| links.first_child())
        .expect("text");
    assert!(page
        .doc
        .set_text(text, "edited words that wrap onto more than one line here"));
    let float = page
        .doc
        .create_element(LocalName::from("div"), NamespaceId::Html, None);
    assert!(page.doc.set_attr(
        float,
        style,
        NamespaceId::None,
        None,
        "float:left;width:100px;height:20px",
    ));
    let text = page
        .doc
        .links(paragraphs[2])
        .and_then(|links| links.first_child())
        .expect("text");
    assert!(page.doc.insert_before(text, float));
}

#[test]
fn changed_far_inputs_shape_again() {
    let body = large_paragraphs();
    let mut page = Page::new(&body, true);
    let mut fresh = Page::new(&body, false);
    page.set_width(800.0);
    fresh.set_width(800.0);
    mutate_far_inputs(&mut page);
    mutate_far_inputs(&mut fresh);
    reset_shape_calls();
    page.set_width(400.0);
    assert!(shape_calls() > 0, "changed inputs shaped nothing");
    fresh.set_width(400.0);
    let nodes: Vec<_> = page.select("p").into_iter().take(3).collect();
    for (node, fresh_node) in nodes.into_iter().zip(fresh.select("p")) {
        assert_eq!(
            page.engine.client_rects(node),
            fresh.engine.client_rects(fresh_node),
            "{node:?}"
        );
    }
}

#[test]
fn line_records_are_small_and_go_with_their_boxes() {
    let paragraph = "word ".repeat(48);
    let body = format!("<p>{paragraph}</p>").repeat(4200);
    let mut page = Page::new(&body, true);
    let big = page.engine.cache.line_records.bytes();
    let chars = paragraph.len() * 4200;
    assert!(big > 0, "no records");
    assert!(
        big <= chars * 8,
        "records took {big} bytes for {chars} chars"
    );
    let small_body = format!("<p>{paragraph}</p>").repeat(10);
    let small = Page::new(&small_body, true);
    let small_bytes = small.engine.cache.line_records.bytes();
    assert!(small_bytes > 0 && small_bytes < big);
    let mut doc = wave_dom::Document::from_html(&format!("{HEAD}<p>{paragraph}</p></body></html>"));
    let mut viewport = doc.viewport();
    viewport.height = 6000.0;
    doc.set_viewport(viewport);
    doc.resolve_styles();
    let (mut text, mut engine) = (wave_text::TextContext::new(), crate::LayoutEngine::new());
    engine.set_inline_eviction_enabled(true);
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_eq!(
        engine.cache.line_records.bytes(),
        0,
        "near page holds records"
    );
    let body_node = page.select("body")[0];
    let _ = page.doc.detach_all_children(body_node);
    page.layout();
    assert_eq!(page.engine.cache.line_records.bytes(), 0, "records stay");
    assert!(big <= chars * 4, "big={big} small={small_bytes}");
}

#[test]
fn a_size_from_the_old_width_is_not_used_at_the_new_one() {
    let body = "<section id='far'><p>one two three four five six seven eight nine ten</p>\
        <p>more words that wrap over lines at a narrow width</p></section>";
    let mut page = Page::new(body, true);
    let mut fresh = Page::new(body, false);
    page.set_width(800.0);
    fresh.set_width(800.0);
    page.set_width(400.0);
    fresh.set_width(400.0);
    let nodes = page.select("p");
    for (node, fresh_node) in nodes.into_iter().zip(fresh.select("p")) {
        let Page { doc, text, engine } = &mut page;
        engine.ensure_block_materialized(doc, text, node);
        assert_eq!(
            page.engine.client_rects(node),
            fresh.engine.client_rects(fresh_node),
            "{node:?}"
        );
    }
}

#[test]
fn text_in_every_container_gets_its_lines_back() {
    let mut wrong = Vec::new();
    for (name, body) in cases() {
        let body = format!("{STYLE}{body}");
        let (mut page, mut kept) = (Page::new(&body, true), Page::new(&body, false));
        kept.scroll_to(5000.0);
        let before = evicted(&page);
        // The lines in columns depend on each other, and those of a sticky box are not in the box
        // that has their space, so both stay until the next layout.
        let stays = name.starts_with("columns") || name.starts_with("sticky");
        for copied in ["nothing", "the lines", "the text without lines"] {
            if copied == "the lines" {
                page.layout();
            }
            page.visit_and_leave();
            if evicted(&page) < before && !stays {
                wrong.push(format!("{name}, copied {copied}: the lines stay"));
            }
            if copied == "the text without lines" {
                page.layout();
            }
            page.scroll_to(5000.0);
            let difference = first_difference(&page, &kept);
            wrong.extend(difference.map(|found| format!("{name}, copied {copied}: {found}")));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn scrolling_400_screens_down_and_up_keeps_few_lines() {
    let words = "some words that fill a line ".repeat(5);
    let paragraph = format!("<p style='height:150px'>{words}<span>more</span></p>");
    let paragraphs = paragraph.repeat(SCREENS * PARAGRAPHS_PER_SCREEN);
    let body = format!("<div style='width:400px'>{paragraphs}</div>");
    let (mut page, mut kept) = (Page::new(&body, true), Page::new(&body, false));
    let all = kept.engine.fragments().text_bytes();
    assert!(all > 2 * TEXT_BUDGET, "the page has only {all} bytes");
    let nodes = page.select("p");
    let screens = nodes.chunks(PARAGRAPHS_PER_SCREEN);
    let down = screens.enumerate();
    let up = down.clone().rev();
    for (screen, visible) in down.chain(up) {
        let left = page.frame_at(5000.0 + SCREEN * screen as f32);
        assert!(left <= TEXT_BUDGET, "{left} bytes left at screen {screen}");
        for &node in visible {
            let lines = page.lines(node);
            assert!(!lines.is_empty(), "no lines at screen {screen}");
            assert_eq!(lines, kept.lines(node), "screen {screen}");
        }
    }
    kept.scroll_to(5000.0);
    for (&node, span) in nodes.iter().zip(page.select("span")) {
        page.engine.evict_far_text();
        page.shape(node);
        for node in [node, span] {
            let rects = page.engine.client_rects(node);
            assert!(!rects.is_empty(), "{node:?}");
            assert_eq!(rects, kept.engine.client_rects(node), "{node:?}");
        }
    }
}

/// A wheel through a long page and back to the top leaves no more text than the budget, and no
/// more room for lines than the text it holds.
#[test]
fn a_round_trip_drops_far_text_and_gives_back_its_room() {
    let words = "some words that fill a line ".repeat(3);
    let paragraph = format!("<p>{words}<i>it</i> <a>a link</a> {words}</p>");
    let paragraphs = paragraph.repeat(3000);
    let body = format!(
        "<div style='margin:0 10%;text-align:justify'>{paragraphs}</div><pre>pre text</pre>\
         <table><tr><td>cell text</td></tr></table>"
    );
    let mut doc = wave_dom::Document::from_html(&format!("{HEAD}{body}</body></html>"));
    let viewport = wave_dom::Viewport {
        width: 1280.0,
        height: 720.0,
        ..doc.viewport()
    };
    doc.set_viewport(viewport);
    doc.resolve_styles();
    let (mut text, mut engine) = (wave_text::TextContext::new(), crate::LayoutEngine::new());
    engine.set_inline_eviction_enabled(true);
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let mut page = Page { doc, text, engine };
    let (start_bytes, start_room) = page.engine.fragments().text_capacity();
    let end: f32 = 3000.0 * 60.0;
    let mut y: f32 = 0.0;
    for _ in 0..60 {
        y += 100.0;
        page.frame_at(y.min(end));
    }
    for _ in 0..60 {
        y -= 100.0;
        page.frame_at(y.max(0.0));
    }
    let counts = page.engine.far_text_counts();
    let (bytes, room) = page.engine.fragments().text_capacity();
    let left = page.engine.text_left;
    let budget = TEXT_BUDGET;
    let allowed = 2 * bytes.max(start_room);
    println!(
        "counts {counts:?} bytes {bytes} room {room} start {start_bytes} {start_room} left {left}"
    );
    assert!(bytes <= budget, "{bytes} bytes of text stay, over {budget}");
    assert!(room <= allowed, "{room} bytes of room for {bytes} of text");
}

#[test]
fn layouts_between_frames_do_not_make_far_text_stay() {
    let words = "some words that fill a line ".repeat(5);
    let paragraph = format!("<p style='height:150px'>{words}</p>");
    let paragraphs = paragraph.repeat(SCREENS * PARAGRAPHS_PER_SCREEN);
    let body = format!("<div style='width:400px'>{paragraphs}</div><p id='last'>text</p>");
    let mut page = Page::new(&body, true);
    let last = page.select("#last")[0];
    for screen in 0..SCREENS {
        let left = page.frame_at(5000.0 + SCREEN * screen as f32);
        assert!(left <= TEXT_BUDGET, "{left} bytes left at screen {screen}");
        if screen % 40 == 0 {
            let before = page.engine.fragments().text_bytes();
            page.set_style(last, &format!("height:{}px", 50 + screen));
            let copied = page.engine.fragments().text_bytes();
            assert!(copied > before / 2, "{before} -> {copied} bytes");
        }
    }
}

#[test]
fn going_back_and_forth_leaves_nothing_behind() {
    let mut page = Page::new(&PARAGRAPH.repeat(20), true);
    let mut trips = Vec::new();
    for _ in 0..12 {
        page.visit_and_leave();
        trips.push(page.engine.fragments().table_sizes());
    }
    let settled = trips[3];
    assert!(
        trips[3..].iter().all(|sizes| *sizes == settled),
        "{trips:?}"
    );
}

/// Dropping far lines keeps the evicted-inline cache right: later scrolls reshape the text it
/// holds, and live text stays under the budget across more than twenty viewports.
#[test]
fn cached_evicted_inlines_stay_right_after_dropping_far_lines() {
    let words = "some words that fill a line ".repeat(5);
    let paragraph = format!("<p style='height:150px'>{words}<span>more</span></p>");
    let paragraphs = paragraph.repeat(24 * PARAGRAPHS_PER_SCREEN);
    let body = format!("<div style='width:400px'>{paragraphs}</div>");
    let (mut page, kept) = (Page::new(&body, true), Page::new(&body, false));
    let nodes = page.select("p");
    let screens = nodes.chunks(PARAGRAPHS_PER_SCREEN);
    for (screen, visible) in screens.clone().enumerate() {
        if screen % 3 == 0 {
            page.engine.set_page_scroll(0.0, 0.0);
            page.engine.drop_far_lines();
            let last = nodes[nodes.len() - 1];
            assert!(page.is_evicted(last), "far text stays at screen {screen}");
        }
        let y = 5000.0 + SCREEN * screen as f32;
        page.frame_at(y);
        for &node in visible {
            let lines = page.lines(node);
            assert!(!lines.is_empty(), "no lines at screen {screen}");
            assert_eq!(lines, kept.lines(node), "screen {screen}");
        }
        let (bytes, room) = page.engine.fragments().text_capacity();
        assert!(bytes <= TEXT_BUDGET, "{bytes} bytes at screen {screen}");
        assert!(
            room <= bytes.saturating_mul(2) + 65536,
            "{room} bytes of room for {bytes} at screen {screen}"
        );
    }
    for (screen, visible) in screens.enumerate().rev() {
        page.frame_at(5000.0 + SCREEN * screen as f32);
        for &node in visible {
            assert_eq!(page.lines(node), kept.lines(node), "up screen {screen}");
        }
    }
}

#[test]
fn a_layout_after_lines_were_dropped_matches_a_page_without_eviction() {
    let body = PARAGRAPH.repeat(20);
    let (mut page, mut kept) = (Page::new(&body, true), Page::new(&body, false));
    // The second visit gives the ids that the first one freed to other fragments, which a cached
    // layout must not take for its own.
    page.visit_and_leave();
    page.visit_and_leave();
    page.scroll_to(5000.0);
    for page in [&mut page, &mut kept] {
        let paragraph = page.select("p")[4];
        let text = page
            .doc
            .links(paragraph)
            .and_then(|links| links.first_child());
        assert!(page
            .doc
            .set_text(text.expect("text"), "other and longer words "));
        page.layout();
        page.scroll_to(5000.0);
    }
    assert_eq!(first_difference(&page, &kept), None);
}

#[test]
fn a_cell_that_lost_its_lines_is_centered_when_only_its_row_grows() {
    let body = format!("{STYLE}<table><tr><td>text</td><td id='tall'>text</td></tr></table>");
    let (mut page, mut kept) = (Page::new(&body, true), Page::new(&body, false));
    page.visit_and_leave();
    for page in [&mut page, &mut kept] {
        let tall = page.select("#tall")[0];
        page.set_style(tall, "height:300px");
        page.scroll_to(5000.0);
    }
    assert_eq!(first_difference(&page, &kept), None);
}

#[test]
fn text_that_stays_on_screen_keeps_its_lines() {
    let mut page = Page::new(
        "<div style='position:fixed;top:0'><p>fixed</p></div><div class='pin'><p>pinned</p></div>\
         <p>far</p><div style='height:9000px'></div>",
        true,
    );
    page.scroll_to(5000.0);
    page.scroll_to(12_000.0);
    page.engine.drop_far_lines();
    let lost: Vec<bool> = page
        .select("p")
        .iter()
        .map(|&p| page.is_evicted(p))
        .collect();
    assert_eq!(lost, [false, false, true]);
}

#[test]
fn text_that_sticks_to_the_screen_has_its_lines_wherever_it_comes_from() {
    let body = "<section style='height:4000px'><div class='pin'><p>top</p></div></section>\
        <section><div style='height:4000px'></div>\
        <div style='position:sticky;bottom:0'><p>bottom</p></div></section>\
        <table><tr><th style='position:sticky;top:0'>head</th></tr>\
        <tr><td style='height:4000px'>cell</td></tr></table>\
        <div style='height:4000px'></div>\
        <div style='position:sticky;bottom:0'><p id='last'>last</p></div>";
    let mut page = Page::new(body, true);
    let last = page.select("#last")[0];
    for y in (0..20_000).step_by(700) {
        page.engine.drop_far_lines();
        page.scroll_to(y as f32);
        let missing = evicted_on_screen(&page);
        assert!(missing.is_empty(), "at {y}: {missing:?}");
        assert!(!page.is_evicted(last), "it is at the bottom at {y}");
    }
}

fn evicted_on_screen(page: &Page) -> Vec<PhysicalRect> {
    let (tree, scroll) = (page.engine.fragments(), page.engine.scroll());
    let is_evicted = |id: &FragmentId| {
        let payload = tree.get(*id).map(Fragment::payload);
        matches!(payload, Some(FragmentPayload::EvictedInline { .. }))
    };
    let evicted = fragments(tree).into_iter().filter(is_evicted);
    let rects = evicted.filter_map(|id| absolute_border_rect(tree, id, scroll));
    rects
        .filter(|rect| rect.y < SCREEN && rect.y + rect.height > 0.0)
        .collect()
}

#[test]
fn text_that_reaches_out_of_its_box_keeps_its_lines_while_they_are_near() {
    let words = "line<br>".repeat(400);
    let mut page = Page::new(&format!("<p style='height:20px'>{words}</p>"), true);
    let paragraph = page.select("p")[0];
    page.scroll_to(5000.0);
    page.scroll_to(8000.0);
    page.engine.drop_far_lines();
    assert!(!page.is_evicted(paragraph), "its lines are on screen");
    page.engine.set_page_scroll(0.0, 0.0);
    page.engine.drop_far_lines();
    assert!(page.is_evicted(paragraph));
    page.scroll_to(8000.0);
    assert!(!page.is_evicted(paragraph), "its lines are on screen again");
}

#[test]
fn text_that_a_transform_moves_on_screen_gets_its_lines_back() {
    let body = "<div id='bar'><p>bar</p></div><div style='height:9000px'></div>";
    let mut page = Page::new(body, true);
    let (bar, text) = (page.select("#bar")[0], page.select("p")[0]);
    page.scroll_to(5000.0);
    page.scroll_to(12_000.0);
    page.engine.drop_far_lines();
    assert!(page.is_evicted(text));
    page.set_style(bar, "transform:translateY(7000px)");
    page.scroll_to(12_000.0);
    assert!(!page.is_evicted(text));
    page.engine.drop_far_lines();
    assert!(!page.is_evicted(text), "it is on screen");
    page.set_style(bar, "transform:scale(2)");
    page.scroll_to(5000.0);
    page.engine.set_page_scroll(0.0, 12_000.0);
    page.engine.drop_far_lines();
    assert!(!page.is_evicted(text), "nothing says which rows it is on");
}

#[test]
fn an_inline_block_stays_scrolled_when_its_text_is_far_away() {
    let body = "<p>text <b id='port'><i style='display:block;height:900px'>tall</i></b></p>";
    let mut page = Page::new(body, true);
    page.scroll_to(5000.0);
    let place = |page: &Page| -> FragmentId { page.fragment(page.select("#port")[0]) };
    let port = place(&page);
    let scrolled = PhysicalPoint { x: 0.0, y: 50.0 };
    page.engine.scroll_mut().set(port, scrolled);
    page.engine.set_page_scroll(0.0, 0.0);
    page.engine.drop_far_lines();
    page.scroll_to(5000.0);
    assert_eq!(page.engine.scroll().get(place(&page)), scrolled);
}

fn tall_paragraphs(count: usize) -> String {
    let words = "some words that fill a line ".repeat(5);
    let paragraph = format!("<p style='height:150px'>{words}<span>more</span></p>");
    format!("<div style='width:400px'>{}</div>", paragraph.repeat(count))
}

/// A drop that tests only the shaped text gives the same page as one that walks every fragment.
#[test]
fn drops_of_shaped_text_match_full_walks() {
    let body = tall_paragraphs(80);
    let (mut page, mut walked) = (Page::new(&body, true), Page::new(&body, true));
    let nodes = page.select("p");
    let spans = page.select("span");
    let (walked_nodes, walked_spans) = (walked.select("p"), walked.select("span"));
    for (round, chunk) in nodes.chunks(6).enumerate() {
        for (offset, &node) in chunk.iter().enumerate() {
            let shaped = page.shape(node);
            assert_eq!(shaped, walked.shape(walked_nodes[round * 6 + offset]));
        }
        walked.engine.force_full_far_walk();
        page.engine.drop_far_lines();
        walked.engine.drop_far_lines();
        let bytes = page.engine.fragments().text_bytes();
        assert_eq!(bytes, walked.engine.fragments().text_bytes());
        for (&node, &other) in nodes.iter().zip(&walked_nodes) {
            assert_eq!(
                page.engine.client_rects(node),
                walked.engine.client_rects(other)
            );
            assert_eq!(
                page.engine.fragments().fragments_for_node(node),
                walked.engine.fragments().fragments_for_node(other)
            );
        }
        for (&node, &other) in spans.iter().zip(&walked_spans) {
            assert_eq!(
                page.engine.client_rects(node),
                walked.engine.client_rects(other)
            );
            assert_eq!(
                page.engine.fragments().fragments_for_node(node),
                walked.engine.fragments().fragments_for_node(other)
            );
        }
    }
}

/// The fragments a second drop visits depend on what was read, not on the length of the page.
#[test]
fn a_second_drop_visits_only_what_was_read() {
    let counts = [40usize, 160].map(|count| {
        let body = tall_paragraphs(count);
        let mut page = Page::new(&body, true);
        let nodes = page.select("p");
        for &node in nodes.iter().take(4) {
            page.shape(node);
        }
        page.engine.drop_far_lines();
        for &node in nodes.iter().skip(4).take(4) {
            page.shape(node);
        }
        during(|| page.engine.drop_far_lines())
    });
    assert!(counts[0] > 0, "{counts:?}");
    assert!(
        counts[1] * 2 <= counts[0] * 3,
        "4x the page visited {counts:?}"
    );
}

/// A scroll moves the kept band, so a drop still evicts the text that the scroll left behind.
#[test]
fn a_drop_after_a_scroll_evicts_text_left_behind() {
    let body = tall_paragraphs(PARAGRAPHS_PER_SCREEN * 30);
    let mut page = Page::new(&body, true);
    let nodes = page.select("p");
    let left_behind = nodes[PARAGRAPHS_PER_SCREEN * 5];
    page.scroll_to(5000.0 + SCREEN * 5.0);
    assert!(!page.is_evicted(left_behind), "its lines are on screen");
    page.engine.drop_far_lines();
    assert!(!page.is_evicted(left_behind), "it is still on screen");
    page.engine.set_page_scroll(0.0, 5000.0 + SCREEN * 20.0);
    page.engine.drop_far_lines();
    assert!(
        page.is_evicted(left_behind),
        "the scroll left its lines behind"
    );
}
