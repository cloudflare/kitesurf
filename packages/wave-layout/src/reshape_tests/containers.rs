// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text that scrolls into view has the lines that its container would have given it at once.
//! Every kind of container finds the width of its text, or moves the text, in its own way.

use super::Page;
use crate::fragment::{FragmentPayload, FragmentTree, LineItem};
use crate::geometry::PhysicalRect;
use crate::query::absolute_layout_rect;
use crate::FragmentId;

pub(super) const STYLE: &str =
    "<style>table { border-spacing: 0; } td { padding: 0; } u { padding: 0 3px; }\
    .collapse { border-collapse: collapse; } .collapse td { border: 6px solid; }\
    .first::first-line { font-size: 24px; } .letter::first-letter { font-size: 30px; }\
    .flex { display: flex; } .grid { display: grid; grid-template-columns: 90px 1fr; }\
    .left { float: left; } .rel { position: relative; height: 120px; } .abs { position: absolute; }\
    .port { overflow: auto; width: 150px; height: 60px; } .down { writing-mode: vertical-rl; }\
    .break { white-space: pre-wrap; overflow-wrap: break-word; }\
    .small { font: 10px/20px monospace; } .wrap { display: flex; flex-wrap: wrap; margin: -4px; }\
    .wrap > div { margin: 4px; }</style>";

const CASES: &[(&str, &str)] = &[
    ("block", "<p>one two three four <u>five six</u></p>"),
    (
        "block, margins and percentages",
        "<div style='width:300px'><p style='margin:0 10%;padding:5px 5%;text-indent:20%'>one two \
         three four five six</p></div>",
    ),
    (
        "block, auto margins",
        "<p style='max-width:150px;margin:0 auto'>one two three four five</p>",
    ),
    (
        "block, fit-content",
        "<p style='width:fit-content;padding:4px'>one two <u>three</u></p>",
    ),
    (
        "block, other direction",
        "<div style='width:200px'><p style='direction:rtl'>one two three four five</p></div>",
    ),
    (
        "block, fixed height",
        "<div style='height:200px'><p style='height:50%'>one two</p></div>",
    ),
    (
        "first line",
        "<p class='first' style='width:200px'>one two three four five six</p>",
    ),
    (
        "first letter",
        "<p class='letter' style='width:200px'>one two three four five six</p>",
    ),
    (
        "cell, middle",
        "<table style='width:400px'><tr><td style='height:150px'>one two three <u>four</u> five\
         <td style='width:300px'>six</table>",
    ),
    (
        "cell, bottom",
        "<table style='width:400px'><tr><td style='height:150px;vertical-align:bottom'>one <b>two\
         </b> three four<td style='width:300px'>five</table>",
    ),
    (
        "cell, baseline",
        "<table style='width:400px'><tr><td style='vertical-align:baseline'>one two three\
         <td style='width:300px;vertical-align:baseline;font-size:40px'>four</table>",
    ),
    (
        "cell, top",
        "<table style='width:400px'><tr><td style='vertical-align:top;padding:2px 10px'>one two \
         three<td style='width:300px;height:90px'>four</table>",
    ),
    (
        "cell, collapsed borders",
        "<table class='collapse' style='width:400px'><tr><td>one two three four<td>five<tr>\
         <td>six<td style='height:90px'>seven</table>",
    ),
    (
        "cell, percentage height",
        "<table style='width:300px'><tr><td style='height:120px'><p style='height:50%'>one two\
         </p><td>three</table>",
    ),
    (
        "cell, anonymous",
        "<div style='display:table;width:150px'>one two three <u>four</u><p>five</p></div>",
    ),
    (
        "cell, vertical",
        "<table style='width:400px'><tr><td class='down' style='height:90px'>one two three four\
         <td style='width:300px'>five</table>",
    ),
    (
        "caption",
        "<table style='width:120px;border:10px solid'><caption style='padding:0 9px'>one two \
         three four</caption><tr><td>five</table>",
    ),
    (
        "flex item, stretched",
        "<div class='flex'><div>one two</div><div style='height:120px'>three</div></div>",
    ),
    (
        "flex item, grown and shrunk",
        "<div class='flex' style='width:200px'><p style='flex:1;padding:0 5%'>one two three</p>\
         <p style='flex:2'>four five six seven eight nine</p></div>",
    ),
    (
        "flex item, column",
        "<div class='flex' style='flex-direction:column;height:200px;width:120px'>\
         <p style='flex:1'>one two three</p><p style='align-self:flex-end'>four</p></div>",
    ),
    (
        "flex item, percentage height",
        "<div class='flex' style='height:120px'><div><p style='height:50%'>one two</p></div></div>",
    ),
    (
        "grid item, stretched",
        "<div class='grid'><div>one two three four</div><div style='height:120px'>five</div></div>",
    ),
    (
        "grid item, aligned",
        "<div class='grid' style='height:120px;align-items:end;justify-items:center'><p>one</p>\
         <p>two three</p></div>",
    ),
    (
        "inline block",
        "<div>one <b style='padding:3px'>two three</b> <b style='width:60px'>four five</b></div>",
    ),
    (
        "inline block, with blocks",
        "<div>one <b style='text-align:left'><p>two three</p><p>four</p></b></div>",
    ),
    (
        "float",
        "<div class='left' style='padding:2px 5px'>one <u>two</u></div><p style='clear:both'>x</p>",
    ),
    (
        "float, in blocks",
        "<div class='left'><p>one two</p><p>three</p></div><p style='clear:both'>four</p>",
    ),
    (
        "beside a float",
        "<div style='width:200px'><div class='left' style='width:100px;height:90px'></div>\
         <div style='overflow:hidden'>one two three four</div></div>",
    ),
    (
        "absolute, as wide as its text",
        "<div class='rel'><p class='abs' style='right:9px;top:5px;padding:3px'>one two</p></div>",
    ),
    (
        "absolute, between insets",
        "<div class='rel' style='width:200px'><div class='abs' style='left:20px;right:60px;top:0;\
         bottom:9px'>one two three four</div></div>",
    ),
    (
        "relative",
        "<p style='position:relative;left:9px;top:4px;width:90px'>one two three</p>",
    ),
    (
        "transformed",
        "<p style='transform:translate(50%,10px);width:90px'>one two three</p>",
    ),
    (
        "list items",
        "<ul style='width:120px'><li>one two three four</li><li><p>five six seven</p></li></ul>",
    ),
    (
        "columns",
        "<div class='columns cards'><p>one two</p><p>three four</p><p>five</p></div>",
    ),
    (
        "columns, padded",
        "<div style='width:300px'><div class='columns' style='width:auto;padding:0 30px'><p>one \
         two three four five</p><p>six seven eight nine ten</p></div></div>",
    ),
    ("vertical, own height", "<p class='down'>one two three</p>"),
    (
        "vertical, fixed height",
        "<div class='down' style='height:90px'><p>one two three</p><p>four <u>five</u></p></div>",
    ),
    (
        "vertical, in a flex item",
        "<div class='flex' style='height:90px'><p class='down'>one two three</p><p>four</p></div>",
    ),
    (
        "scroller",
        "<div class='port'>one two three four five six</div>",
    ),
    (
        "scroller, with blocks",
        "<div class='port'><p>one two three four five</p><p>six</p></div>",
    ),
    (
        "legend",
        "<fieldset style='width:300px'><legend>one two</legend><p>three four</p></fieldset>",
    ),
    (
        "sticky",
        "<div style='width:200px'><div class='pin'>one two three <u>four</u></div></div>",
    ),
    (
        "sticky, padded",
        "<div style='width:300px'><div class='pin' style='padding:9px 50px'>one two three four \
         <u>five</u></div></div>",
    ),
    (
        "sticky, with an inline block",
        "<div class='pin' style='padding:0 9px'>one <b>two</b> three</div>",
    ),
    (
        "sticky, cell",
        "<table style='width:400px'><tr><td class='pin' style='height:150px;padding:0 9px'>one \
         <b>two</b> three<td style='width:300px'>four</table>",
    ),
    (
        "kept newlines",
        "<p class='break' style='width:90px'>onetwothreefour\nfive  \nsix</p>",
    ),
];

/// Text that fits exactly, with letters of 6px, in or beside a negative margin. Both pages would
/// agree on a wrong wrap, so each case also says how many lines its texts have, in tree order.
const COUNTED: &[(&str, &str, &[usize])] = &[
    (
        "flex item, grown around a wrapping flex",
        "<div class='flex small' style='flex-wrap:wrap;justify-content:flex-end;width:660px'>\
         <div style='flex:1 auto;width:96px;margin-right:16px'><div class='wrap'><div>Share</div>\
         <div><a>Improve this question</a></div><div>Follow</div></div></div>\
         <div style='width:200px'>signature</div></div>",
        &[1, 1, 1, 1],
    ),
    (
        "flex item, shrunk around a wrapping flex",
        "<div class='flex small' style='width:200px'><div style='flex:0 1 300px'>\
         <div class='wrap'><div>Improve this question</div><div><a>one two three</a></div></div>\
         </div><div style='flex:0 0 100px'>fixed</div></div>",
        &[2, 1, 1],
    ),
    (
        "grid item, in a track that grows",
        "<div class='small' style='display:grid;grid-template-columns:minmax(60px,1fr) 100px;\
         width:400px'><div><div class='wrap'><div>Share</div><div><a>Improve this question</a>\
         </div></div></div><div>end</div></div>",
        &[1, 1, 1],
    ),
    (
        "flex item, stretched in a column",
        "<div style='width:300px'><div class='flex small' style='flex-direction:column;\
         margin:-4px'><p>one two three four five six seven eight nine eleven</p>\
         <p style='align-self:flex-start'><a>Improve this question</a></p></div></div>",
        &[1, 1],
    ),
    (
        "block, negative margins",
        "<div class='small' style='width:96px'><p>one</p><p style='margin:0 -4px'>\
         <a>Improve questions</a></p></div>",
        &[1, 1],
    ),
];

pub(super) fn cases() -> impl Iterator<Item = (&'static str, &'static str)> {
    let counted = COUNTED.iter().map(|&(name, body, _)| (name, body));
    CASES.iter().copied().chain(counted)
}

fn units(rect: PhysicalRect) -> [i32; 4] {
    [rect.x, rect.y, rect.width, rect.height].map(|value| (value * 64.0).round() as i32)
}

fn describe_item(tree: &FragmentTree, item: &LineItem, origin: PhysicalRect) -> String {
    let at = |x: f32, y: f32, width: f32, height: f32| {
        units(PhysicalRect {
            x: origin.x + x,
            y: origin.y + y,
            width,
            height,
        })
    };
    match item {
        LineItem::TextRun {
            node_id,
            glyph_start,
            glyph_len,
            source_start,
            source_end,
            font_size_px,
            x,
            y,
            width,
            ..
        } => {
            let glyphs = *glyph_start as usize..(*glyph_start + *glyph_len) as usize;
            let all_glyphs = tree.glyphs();
            let letters = all_glyphs[glyphs].iter();
            let text: String = letters
                .filter_map(|glyph| char::from_u32(glyph.glyph_id))
                .collect();
            let (place, source) = (at(*x, *y, *width, *font_size_px), source_start..source_end);
            format!("  {text:?} {place:?} of {node_id:?} {source:?}")
        }
        LineItem::AtomicBox { fragment_id, x, y } => {
            let node = tree.get(*fragment_id).and_then(|atom| atom.node_id);
            format!("  box {:?} {node:?}", at(*x, *y, 0.0, 0.0))
        }
        LineItem::InlineBoxDecoration { node_id, rect, .. } => {
            let place = at(rect.x, rect.y, rect.width, rect.height);
            format!("  inline {place:?} {node_id:?}")
        }
    }
}

pub(super) fn fragments(tree: &FragmentTree) -> Vec<FragmentId> {
    let (mut found, mut stack) = (Vec::new(), vec![tree.root().expect("root")]);
    while let Some(id) = stack.pop() {
        found.push(id);
        let children: Vec<FragmentId> = tree.children(id).collect();
        stack.extend(children.into_iter().rev());
    }
    found
}

pub(super) fn describe_lines(tree: &FragmentTree, id: FragmentId) -> Vec<String> {
    let mut out = Vec::new();
    let origin = absolute_layout_rect(tree, id).expect("place");
    for line in tree.lines_for(tree.get(id).expect("fragment")) {
        let place = PhysicalRect {
            x: origin.x + line.rect.x,
            y: origin.y + line.rect.y,
            ..line.rect
        };
        out.push(format!("line {:?}", units(place)));
        let items = tree.line_items(line).iter();
        out.extend(items.map(|item| describe_item(tree, item, origin)));
    }
    out
}

/// Every line with its runs, and then the rects of every element. How fragments nest is left out,
/// because no page can tell.
fn describe(page: &Page) -> Vec<String> {
    let tree = page.engine.fragments();
    let ids = fragments(tree).into_iter();
    let mut out: Vec<String> = ids.flat_map(|id| describe_lines(tree, id)).collect();
    for node in page.select("body *") {
        let rects = page.engine.client_rects(node).into_iter();
        let rects: Vec<[i32; 4]> = rects.map(units).collect();
        out.push(format!("{node:?} {rects:?}"));
    }
    out
}

pub(super) fn evicted(page: &Page) -> usize {
    let tree = page.engine.fragments();
    let payloads = fragments(tree).into_iter().filter_map(|id| tree.get(id));
    payloads
        .filter(|fragment| matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }))
        .count()
}

/// The first difference from a page that never evicts, once the text is in view. With `copies`
/// an update that changes nothing comes first, which copies the text while it is evicted.
fn difference(body: &str, copies: bool) -> Option<String> {
    let body = format!("{STYLE}{body}");
    let (mut page, mut kept) = (Page::new(&body, true), Page::new(&body, false));
    for page in [&mut page, &mut kept].into_iter().filter(|_| copies) {
        let Page { doc, text, engine } = page;
        let _ = engine.layout_document_incremental(doc, text);
    }
    page.scroll_to(5000.0);
    kept.scroll_to(5000.0);
    first_difference(&page, &kept)
}

pub(super) fn first_difference(page: &Page, kept: &Page) -> Option<String> {
    if evicted(page) > 0 {
        return Some("some text has no lines".into());
    }
    let (found, wanted) = (describe(page), describe(kept));
    assert!(wanted[1].contains("\""), "the page has text: {wanted:#?}");
    let mut pairs = found.iter().zip(&wanted);
    let first = pairs.find(|(found, wanted)| found != wanted);
    let first = first.map(|(found, wanted)| format!("found {found}, wanted {wanted}"));
    let count = format!("found {}, wanted {} parts", found.len(), wanted.len());
    first.or((found.len() != wanted.len()).then_some(count))
}

#[test]
fn text_in_every_container_gets_the_lines_it_would_have_had() {
    let mut wrong = Vec::new();
    for (name, body) in cases() {
        for (copies, label) in [(false, "first layout"), (true, "copied")] {
            let difference = difference(body, copies);
            wrong.extend(difference.map(|found| format!("{name}, {label}: {found}")));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The rects of every element and of what is directly in it, and the box that each of them is
/// linked to as long as it has no lines.
fn links(page: &Page) -> Vec<String> {
    let tree = page.engine.fragments();
    let elements = page.select("body *").into_iter();
    let nodes = elements.flat_map(|node| std::iter::once(node).chain(page.doc.children(node)));
    let describe = |node| {
        let rects = page.engine.client_rects(node).into_iter().map(units);
        let rects: Vec<[i32; 4]> = rects.collect();
        let text = tree.inline_fragment_for_node(node);
        let text = text.and_then(|id| tree.get(id)).map(|text| text.box_id);
        format!("{node:?} {rects:?} in {text:?}")
    };
    nodes.map(describe).collect()
}

#[test]
fn a_copy_of_text_without_lines_keeps_the_links_of_what_is_in_it() {
    for (name, body) in cases() {
        let mut page = Page::new(&format!("{STYLE}{body}"), true);
        let before = links(&page);
        let Page { doc, text, engine } = &mut page;
        let _ = engine.layout_document_incremental(doc, text);
        assert_eq!(links(&page), before, "{name}");
    }
}

#[test]
fn text_in_most_containers_starts_without_lines() {
    // The boxes of an anonymous cell can be gone after the layout, and an absolute box is laid out
    // before its place is known, so these keep their lines. Others would prove nothing with them.
    let keeps_lines = |name: &str| name == "cell, anonymous" || name.starts_with("absolute, ");
    let cases = cases().filter(|(name, _)| !keeps_lines(name));
    let shaped = cases.filter(|(_, body)| {
        let page = Page::new(&format!("{STYLE}{body}"), true);
        evicted(&page) == 0
    });
    let shaped: Vec<&str> = shaped.map(|(name, _)| name).collect();
    assert!(shaped.is_empty(), "nothing to reshape: {shaped:?}");
}

fn line_counts(page: &Page) -> Vec<usize> {
    let tree = page.engine.fragments();
    let found = fragments(tree).into_iter().filter_map(|id| tree.get(id));
    let counts = found.map(|fragment| tree.lines_for(fragment).len());
    counts.filter(|&count| count > 0).collect()
}

fn assert_link_on_one_line(page: &Page, name: &str) {
    let link = page.select("a")[0];
    let text = page.doc.links(link).and_then(|links| links.first_child());
    let text = text.and_then(|text| page.doc.text(text)).expect("text");
    let rects = page.engine.client_rects(link).into_iter();
    let widths: Vec<i32> = rects.map(|rect| units(rect)[2]).collect();
    assert_eq!(widths, [text.len() as i32 * 6 * 64], "{name}");
}

#[test]
fn text_that_fits_exactly_does_not_wrap_in_a_box_with_negative_margins() {
    for &(name, body, lines) in COUNTED {
        let body = format!("{STYLE}{body}");
        let kept = Page::new(&body, false);
        assert_eq!(line_counts(&kept), lines, "{name}, never evicted");
        assert_link_on_one_line(&kept, name);

        let mut page = Page::new(&body, true);
        let link = page.doc.links(page.select("a")[0]);
        let around = link.and_then(|links| links.parent).expect("parent");
        assert!(page.shape(around), "{name}: the text has no lines yet");
        assert_link_on_one_line(&page, name);
        page.scroll_to(5000.0);
        assert_eq!(line_counts(&page), lines, "{name}, scrolled into view");
        assert_link_on_one_line(&page, name);
    }
}

#[test]
fn an_absolute_box_after_text_in_columns_stays_below_it() {
    let body = "<div class='columns' style='columns:2;width:240px'>\
        <p>one<br>two<br>three<br>four</p><p>five<br>six<br>seven</p>\
        <div class='abs'>box</div></div>";
    let body = format!("{STYLE}{body}");
    let mut page = Page::new(&body, true);
    let mut kept = Page::new(&body, false);
    let rect = |page: &Page| -> Vec<[i32; 4]> {
        let node = page.select(".abs")[0];
        let rects = page.engine.client_rects(node);
        rects.into_iter().map(units).collect()
    };
    assert!(evicted(&page) > 0, "the text starts without lines");
    assert_eq!(rect(&page), rect(&kept), "before scrolling");
    page.scroll_to(5000.0);
    kept.scroll_to(5000.0);
    assert_eq!(evicted(&page), 0, "the text has its lines in view");
    assert_eq!(rect(&page), rect(&kept), "after scrolling");
}
