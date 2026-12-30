use super::{BoxId, FragmentId, LayoutCacheEntry, LayoutEngine};
use crate::box_tree::BoxKind;
use crate::evict::{ReshapeCandidate, BAND_MIN_ENTRIES, BAND_QUERY_MIN};
use crate::fc::{CACHE_FLAG_EVICTED, CACHE_FLAG_SHAPED};
use crate::fragment::{Fragment, FragmentPayload, SubtreeFlags};
use crate::geometry::PhysicalRect;
use crate::query;
use crate::style_extract::PositionKind;
use wave_dom::element::{ImageResourceState, ReplacedData};
use wave_dom::{Document, NaturalSize, NodeId};
use wave_text::TextContext;
use std::mem::size_of;
use crate::incremental_random_tests::compare;

fn layout_html(html: &str) -> (Document, LayoutEngine) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut text);
    (doc, engine)
}

fn node_id(doc: &Document, id: &str) -> NodeId {
    doc.query_selector(doc.root(), &format!("#{id}"))
        .expect("valid selector")
        .expect("element found")
}

fn rect_of(doc: &Document, engine: &LayoutEngine, id: &str) -> PhysicalRect {
    engine
        .bounding_client_rect(node_id(doc, id))
        .expect("node rect")
}

fn close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-2,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn direct_text_keeps_inherited_rare_style_like_a_span() {
    let style = "letter-spacing:3px;word-spacing:5px;tab-size:12px;text-indent:7px";
    let (doc, engine) = layout_html(&format!(
        "<!doctype html><style>body,p{{margin:0}}</style>\
             <p id=direct style='{style}'>a b\tc</p>\
             <p id=wrapped style='{style}'><span>a b\tc</span></p>"
    ));
    let text_rects = |id: &str| {
        let element = node_id(&doc, id);
        let node = doc
            .links(element)
            .and_then(|links| links.first_child())
            .expect("text");
        query::client_rects(engine.fragments(), node, engine.scroll())
    };
    let shape = |rects: Vec<PhysicalRect>| -> Vec<(f32, f32, f32)> {
        rects
            .into_iter()
            .map(|r| (r.x, r.width, r.height))
            .collect()
    };
    assert_eq!(shape(text_rects("direct")), shape(text_rects("wrapped")));
}

#[test]
fn size_budgets_hold() {
    assert_eq!(size_of::<BoxId>(), 4);
    assert_eq!(size_of::<Option<BoxId>>(), 4);
    assert_eq!(size_of::<FragmentId>(), 4);
    assert_eq!(size_of::<Option<FragmentId>>(), 4);
    assert_eq!(size_of::<LayoutCacheEntry>(), 24);
}

#[test]
fn band_query_finds_the_same_texts_as_a_full_scan() {
    let paragraphs: String = (0..400)
        .map(|i| format!("<p style='height:{}px'>para {i}</p>", 12 + (i % 7) * 8))
        .collect();
    let html = format!("<!doctype html><style>body,p{{margin:0}}</style>{paragraphs}");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let (mut cut, mut candidates) = (rustc_hash::FxHashSet::default(), Vec::new());
    let mut cache = engine.collect_tree_evicted(None, &mut cut, &mut candidates);
    let first = cache.simple.first().expect("entries").id;
    let height = |id| {
        let tree = engine.fragments();
        super::height_with_overflow(tree.get(id).expect("fragment"), tree)
    };
    assert!(cache.simple.len() > BAND_MIN_ENTRIES);
    assert!(cache
        .simple
        .iter()
        .any(|entry| height(entry.id) != height(first)));
    let (mut full, mut banded) = (Vec::new(), Vec::new());
    engine.collect_cached_candidates(&mut cache, &mut cut, &mut full);
    cache.simple_queries = BAND_QUERY_MIN;
    engine.collect_cached_candidates(&mut cache, &mut cut, &mut banded);
    let ids = |list: &[ReshapeCandidate]| {
        let mut ids: Vec<FragmentId> = list.iter().map(|candidate| candidate.id).collect();
        ids.sort();
        ids
    };
    assert!(cache.band_valid);
    assert_eq!(ids(&full), ids(&banded));
}

#[test]
fn layout_ids_round_trip_indices() {
    let box_id = BoxId::from_index(0).expect("zero index maps to a box id");
    assert_eq!(box_id.index(), 0);
    assert_eq!(box_id.raw(), 1);
    let fragment_id = FragmentId::from_index(9).expect("index maps to a fragment id");
    assert_eq!(fragment_id.index(), 9);
    assert_eq!(fragment_id.raw(), 10);
    assert!(BoxId::from_index(u32::MAX).is_none());
    assert!(FragmentId::from_index(u32::MAX).is_none());
}

#[test]
fn layout_cache_entry_defaults_are_zeroed() {
    let entry = LayoutCacheEntry::default();
    assert_eq!(entry.constraint_hash, 0);
    assert_eq!(entry.prev_frag_id, None);
    assert_eq!(entry.flags, 0);
}

#[test]
fn end_to_end_html_resolves_and_lays_out_blocks() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>\
             body { margin: 0; } \
             #card { width: 200px; height: 80px; padding: 10px; box-sizing: border-box; }\
             </style></head><body><div id='card'>Hello Kitesurf</div></body></html>",
    );
    doc.resolve_styles();
    let card = doc
        .query_selector(doc.root(), "#card")
        .expect("selector valid")
        .expect("card exists");
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _frags = engine.layout_document(&doc, &mut text);
    let rect = engine.bounding_client_rect(card).expect("card has rect");
    assert!((rect.width - 200.0).abs() < 1e-2, "width={}", rect.width);
    assert!((rect.height - 80.0).abs() < 1e-2, "height={}", rect.height);
}

#[test]
fn oof_cb_offset_is_not_double_counted() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='cb' style='margin:20px;padding:10px;width:200px;height:100px;position:relative'>\
             <div id='abs' style='position:absolute;left:7px;top:5px;width:30px;height:20px'></div></div></body></html>",
        );
    let abs = rect_of(&doc, &engine, "abs");
    close(abs.x, 27.0);
    close(abs.y, 25.0);
    close(abs.width, 30.0);
    close(abs.height, 20.0);
}

#[test]
fn abspos_shrink_to_fit_min_max_and_percent_bases() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='cb' style='position:relative;width:200px;height:100px'>\
             <div id='fit' style='position:absolute;left:0;top:0'>hello</div>\
             <div id='pct' style='position:absolute;left:0;top:30px;width:50%;height:20px'></div>\
             <div id='cap' style='position:absolute;left:0;top:60px;max-width:50px'>hello world hello world</div>\
             <div id='hpct' style='position:absolute;left:0;top:0;width:20px;height:50%'></div>\
             </div></body></html>",
        );
    let fit = rect_of(&doc, &engine, "fit");
    assert!(
        fit.width > 0.0 && fit.width < 200.0,
        "fit width={}",
        fit.width
    );
    assert!(fit.height > 0.0);
    let pct = rect_of(&doc, &engine, "pct");
    close(pct.width, 100.0);
    close(pct.height, 20.0);
    let cap = rect_of(&doc, &engine, "cap");
    assert!(cap.width <= 50.0 + 1e-2, "cap width={}", cap.width);
    let hpct = rect_of(&doc, &engine, "hpct");
    close(hpct.height, 50.0);
}

#[test]
fn a_final_forced_break_finishes_a_line_without_starting_another() {
    for content in ["x<br>", "<br>", "x\n", "x<br><br>", "x\n\n", "x<br>y"] {
        let html = format!(
            r#"<!doctype html><div id="inner"
                style="display:inline-block;white-space:pre;line-height:24px">{content}</div>"#
        );
        let (doc, engine) = layout_html(&html);
        let height = rect_of(&doc, &engine, "inner").height;
        let two_lines = matches!(content, "x<br><br>" | "x\n\n" | "x<br>y");
        assert_eq!(height, if two_lines { 48.0 } else { 24.0 }, "{content:?}");
    }
}

#[test]
fn block_level_image_auto_margins_center() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'>\
             <img id='pic' width='40' height='20' style='display:block;margin:0 auto'></div></body></html>",
        );
    let pic = rect_of(&doc, &engine, "pic");
    close(pic.x, 80.0);
    close(pic.width, 40.0);
    close(pic.height, 20.0);
}

#[test]
fn br_creates_a_mandatory_line_break() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'>a<br>b</div></body></html>",
    );
    let root_node = node_id(&doc, "root");
    let frag = engine.fragments().fragments_for_node(root_node)[0];
    let lines = engine
        .fragments()
        .lines_for(engine.fragments().get(frag).expect("root frag"));
    assert!(lines.len() >= 2, "lines={}", lines.len());
}

#[test]
fn button_children_lay_out_as_normal_content() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <button id='btn' style='width:80px;height:30px'><span>Click</span></button></body></html>",
        );
    let btn = rect_of(&doc, &engine, "btn");
    close(btn.width, 80.0);
    close(btn.height, 30.0);
    assert!(!engine.fragments().glyphs().is_empty());
    let node = node_id(&doc, "btn");
    let has_non_replaced = engine
        .boxes()
        .children(engine.boxes().root().expect("root"))
        .any(|id| {
            let mut stack = vec![id];
            while let Some(current) = stack.pop() {
                if let Some(box_node) = engine.boxes().get(current) {
                    if box_node.node_id == Some(node) {
                        return box_node.kind != BoxKind::Replaced;
                    }
                    stack.extend(engine.boxes().children(current));
                }
            }
            false
        });
    assert!(has_non_replaced);
}

#[test]
fn block_inside_anchor_is_not_dropped() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'><a href='#'><div id='inner' style='display:block;height:25px'>block</div></a>tail</div></body></html>",
        );
    let inner = rect_of(&doc, &engine, "inner");
    close(inner.height, 25.0);
    let root = rect_of(&doc, &engine, "root");
    assert!(root.height >= 25.0);
    assert!(!engine.fragments().glyphs().is_empty());
}

#[test]
fn inline_flex_beside_text_is_laid_out() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:300px'>before \
             <span id='flex' style='display:inline-flex;width:60px;height:20px'><span>A</span></span> after</div></body></html>",
        );
    let flex = rect_of(&doc, &engine, "flex");
    close(flex.width, 60.0);
    close(flex.height, 20.0);
    let root = rect_of(&doc, &engine, "root");
    assert!(root.height > 0.0);
    assert!(!engine.fragments().glyphs().is_empty());
}

#[test]
fn centered_inline_only_block_with_min_height() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:300px'>\
             <div id='card' style='width:100px;min-height:50px;margin:0 auto'>hi</div></div></body></html>",
        );
    let card = rect_of(&doc, &engine, "card");
    close(card.x, 100.0);
    close(card.width, 100.0);
    assert!(card.height >= 50.0 - 1e-2, "height={}", card.height);
}

#[test]
fn empty_inline_span_padding_is_preserved() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'><span id='sp' style='padding:0 5px'></span>after</div></body></html>",
        );
    let node = node_id(&doc, "sp");
    let rects = query::client_rects(engine.fragments(), node, engine.scroll());
    assert!(!rects.is_empty(), "expected decoration rects");
    let x0 = rects.iter().map(|r| r.x).fold(f32::INFINITY, f32::min);
    let x1 = rects
        .iter()
        .map(|r| r.x + r.width)
        .fold(f32::NEG_INFINITY, f32::max);
    close(x1 - x0, 10.0);
}

#[test]
fn inline_relative_offset_shifts_text() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'><span style='position:relative;left:5px'>hi</span></div></body></html>",
        );
    let root_node = node_id(&doc, "root");
    let frag = engine.fragments().fragments_for_node(root_node)[0];
    let line = &engine
        .fragments()
        .lines_for(engine.fragments().get(frag).expect("root frag"))[0];
    let x = engine
        .fragments()
        .line_items(line)
        .iter()
        .find_map(|item| {
            if let crate::fragment::LineItem::TextRun { x, .. } = item {
                Some(*x)
            } else {
                None
            }
        })
        .expect("text run");
    close(x, 5.0);
}

#[test]
fn incremental_layout_reuses_clean_siblings_and_matches_full() {
    let mut html = String::from(
        "<!doctype html><html><head><style>body{margin:0} .b{width:80px}</style></head><body>",
    );
    for i in 0..100 {
        html.push_str(&format!("<div id='b{i}' class='b'>block {i}</div>"));
    }
    html.push_str("</body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let leaf = node_id(&doc, "b50");
    let text_node = doc
        .links(leaf)
        .and_then(|links| links.first_child())
        .expect("text child");
    let long = "word ".repeat(40);
    assert!(doc.set_text(text_node, &long));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_eq!(engine.last_cache_misses(), 0, "clean siblings stay");
    let mut fresh_text = TextContext::new();
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut fresh_text);
    for i in 0..100 {
        let id = node_id(&doc, &format!("b{i}"));
        let incremental = engine.bounding_client_rect(id).expect("incremental rect");
        let full = fresh.bounding_client_rect(id).expect("fresh rect");
        assert_eq!(incremental, full, "block {i}");
    }
}

#[test]
fn editing_one_text_lays_out_one_paragraph_among_links() {
    let paragraph = format!(
        "<p class='row'>text {} {}</p>",
        "<a>link</a> ".repeat(20),
        "<a>link</a>".repeat(20)
    );
    let html = format!(
        "<!doctype html><html><head><style>body,p{{margin:0}}</style></head><body>{}</body></html>",
        paragraph.repeat(200)
    );
    let (mut doc, mut text, mut engine) = incremental_layout(&html);
    let row = doc.query_selector_all(doc.root(), ".row").expect("rows")[100];
    let text_node = doc
        .children(row)
        .into_iter()
        .find(|&child| doc.text(child).is_some())
        .expect("direct text");
    assert!(doc.set_text(text_node, "a longer edited text"));
    doc.resolve_styles();
    let visits = crate::fragment_visits::during(|| {
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
    });
    assert!(visits.visited < 200, "{visits:?}");
    assert!(
        engine.last_cache_misses() <= 4,
        "{}",
        engine.last_cache_misses()
    );
}

#[test]
fn incremental_style_mutation_reuses_clean_siblings() {
    let mut html = String::from(
        "<!doctype html><html><head><style>body{margin:0} .b{width:80px}</style></head><body>",
    );
    for i in 0..100 {
        html.push_str(&format!("<div id='b{i}' class='b'>block {i}</div>"));
    }
    html.push_str("</body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let leaf = node_id(&doc, "b50");
    assert!(doc.set_attr(
        leaf,
        markup5ever::LocalName::from("style"),
        wave_dom::element::NamespaceId::None,
        None,
        "height:120px"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_eq!(engine.last_cache_hits(), 99, "cache hits");
    let mut fresh_text = TextContext::new();
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut fresh_text);
    for i in 0..100 {
        let id = node_id(&doc, &format!("b{i}"));
        let incremental = engine.bounding_client_rect(id).expect("incremental rect");
        let full = fresh.bounding_client_rect(id).expect("fresh rect");
        assert_eq!(incremental, full, "block {i}");
    }
}
fn layout_and_compare(doc: &mut Document, text: &mut TextContext, engine: &mut LayoutEngine) {
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(doc, text);
    assert!(compare(doc, engine).is_ok());
}

#[test]
fn moving_a_subtree_that_keeps_its_style_matches_a_fresh_layout() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><div id='a'></div><div id='m'><div>1</div><div>2</div></div>",
    );
    assert!(doc.insert_before(node_id(&doc, "a"), node_id(&doc, "m")));
    layout_and_compare(&mut doc, &mut text, &mut engine);
}
#[test]
fn moving_an_item_that_changes_nth_child_font_size_matches_a_fresh_layout() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><style>body,ul{margin:0} li:nth-child(2){font-size:30px}</style>\
         <body><ul id='a'><li id='x'>1</li><li id='y'>2</li></ul><ul id='b'><li>3</li></ul></body>",
    );
    assert!(doc.append_child(node_id(&doc, "b"), node_id(&doc, "x")));
    layout_and_compare(&mut doc, &mut text, &mut engine);
    assert!(rect_of(&doc, &engine, "y").height < 25.0);
}
#[test]
fn moving_a_cell_that_changes_table_auto_columns_matches_a_fresh_layout() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><style>body{margin:0}</style><body><table id='t1'><tr><td id='wide'>\
         wide wide wide</td></tr></table><table id='t2'><tr id='r'><td>x</td></tr></table></body>",
    );
    let (before, wide) = (rect_of(&doc, &engine, "t2").width, node_id(&doc, "wide"));
    assert!(doc.append_child(node_id(&doc, "r"), wide));
    layout_and_compare(&mut doc, &mut text, &mut engine);
    assert!(rect_of(&doc, &engine, "t2").width > before);
}
#[test]
fn moving_a_float_out_of_a_block_matches_a_fresh_layout() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><style>body{margin:0} #f{float:left;width:60px;height:20px}</style><body><div>\
         <div id='f'></div><div id='t'>w</div></div><div id='s'></div></body>",
    );
    assert!(doc.append_child(node_id(&doc, "s"), node_id(&doc, "f")));
    layout_and_compare(&mut doc, &mut text, &mut engine);
    assert!(rect_of(&doc, &engine, "t").x < 60.0);
}
fn item_fragment(engine: &LayoutEngine, item: NodeId) -> Fragment {
    let fragments = engine.fragments();
    let id = fragments.fragments_for_node(item)[0];
    *fragments.get(id).expect("item fragment")
}

fn outside_marker(engine: &LayoutEngine, item: NodeId) -> Fragment {
    let first = item_fragment(engine, item).first_child;
    let marker = first.and_then(|id| engine.fragments().get(id).copied());
    marker
        .filter(|marker| {
            let node = engine.boxes().get(marker.box_id);
            node.is_some_and(|node| node.is_outside_marker())
        })
        .expect("the list item lays out its outside marker below its content")
}

fn outside_marker_rect(engine: &LayoutEngine, item: NodeId) -> PhysicalRect {
    outside_marker(engine, item).border_rect
}

fn outside_marker_baseline(engine: &LayoutEngine, item: NodeId) -> f32 {
    let marker = outside_marker(engine, item);
    marker.border_rect.y + marker.first_baseline().expect("marker baseline")
}

#[test]
fn outside_markers_are_laid_out_by_their_list_item() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body { margin: 0; } \
             ol { width: 300px; margin: 0; list-style-type: 'foo'; }</style></head><body>\
             <ol style='direction:rtl;padding:0 40px 0 10px'><li id='rtl'>item</li></ol>\
             <ol style='padding:0 0 0 40px'><li id='ltr'>item</li></ol></body></html>",
    );
    for (id, expected_x) in [("rtl", 310.0), ("ltr", 11.1875)] {
        let item = node_id(&doc, id);
        let marker = outside_marker_rect(&engine, item);
        close(rect_of(&doc, &engine, id).x + marker.x, expected_x);
        close(marker.width, 28.8125);
    }
}

#[test]
fn outside_markers_end_on_the_content_edge_at_their_measured_width() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0} #spaced{letter-spacing:5px}\
             #styled::marker{font-size:40px;content:'(' counter(list-item) ') '}\
             #boxed{padding:7px 9px;border:3px solid;text-indent:30px;text-align:center}\
             #bidi{list-style-type:'א 1. '}</style></head><body><ol start='9'>\
             <li id='plain'>x</li><li id='wide'>x</li><li id='spaced'>x</li>\
             <li id='styled'>x</li><li id='boxed'>x</li><li id='bidi'>x</li></ol></body></html>",
    );
    for (id, edge, width) in [
        ("plain", 0.0, 28.8125),
        ("wide", 0.0, 38.4),
        ("spaced", 0.0, 58.4),
        ("styled", 0.0, 120.0),
        ("boxed", 12.0, 38.4),
        ("bidi", 0.0, 48.0),
    ] {
        let marker = outside_marker_rect(&engine, node_id(&doc, id));
        close(marker.width, width);
        close(marker.x + marker.width, edge);
    }
}

#[test]
fn outside_symbols_are_centred_in_the_marker_box() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0} #rtl{direction:rtl}\
             @counter-style dot{system:extends disc} #author{list-style-type:dot}\
             #open{list-style-type:disclosure-open} #text::marker{content:'\\2022'}</style></head>\
             <body><ul><li id='disc'>x</li><li id='rtl'>x</li><li id='open'>x</li>\
             <li id='text'>x</li><li id='author'>x</li></ul></body></html>",
    );
    let centre = |id: &str| {
        let marker = outside_marker_rect(&engine, node_id(&doc, id));
        marker.x + marker.width * 0.5
    };
    close(centre("disc"), -13.0);
    close(centre("rtl"), rect_of(&doc, &engine, "rtl").width + 13.0);
    close(centre("open"), -13.28);
    close(centre("text"), -4.8);
    close(centre("author"), -9.6);
}

#[test]
fn outside_markers_share_the_baseline_of_the_first_line() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body,p{margin:0} #tall span{font-size:40px}\
             #leading{line-height:50px} #big::marker{font-size:40px} #padded{padding-top:5.3px}\
             #block p{padding-top:20px} #moved p{position:relative;top:7px}\
             #image canvas{display:block;width:10px;height:50px}</style></head><body><ol>\
             <li id='tall'><span>x</span></li><li id='leading'>x</li><li id='big'>x</li>\
             <li id='padded'>x</li><li id='block'><p>x</p></li><li id='moved'><p>x</p></li>\
             <li id='image'><canvas></canvas>x</li></ol></body></html>",
    );
    for (id, baseline) in [
        ("tall", 32.0),
        ("leading", 30.0),
        ("big", 32.0),
        ("padded", 18.3),
        ("block", 33.0),
        ("moved", 13.0),
        ("image", 63.0),
    ] {
        let item = node_id(&doc, id);
        close(outside_marker_baseline(&engine, item), baseline);
    }
}

#[test]
fn outside_markers_stay_beside_a_first_line_that_a_float_narrows() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body,ol{margin:0} div{float:left;height:20px}\
             </style></head><body><div style='width:90px'></div><ol><li id='outer'>x</li>\
             <li id='own' style='clear:both'><div style='width:30px'></div>x</li></ol>\
             </body></html>",
    );
    for (id, edge) in [("outer", 50.0), ("own", 30.0)] {
        let marker = outside_marker_rect(&engine, node_id(&doc, id));
        close(marker.x + marker.width, edge);
    }
}

/// List items on 40px lines with their baseline at 25px.
fn line_items(rules: &str, items: &str) -> (Document, LayoutEngine) {
    layout_html(&format!(
        "<!doctype html><html><head><style>body,div,p,ul{{margin:0}} ul{{font-size:16px;\
             line-height:40px}} {rules}</style></head><body><ul>{items}</ul></body></html>"
    ))
}

/// The height of an item and its first baseline, which the marker must share. Without a line
/// the marker starts where the content of the item does.
fn item_line(doc: &Document, engine: &LayoutEngine, id: &str) -> (f32, Option<f32>) {
    let node = node_id(doc, id);
    let item = item_fragment(engine, node);
    match item.first_baseline() {
        Some(baseline) => close(outside_marker_baseline(engine, node), baseline),
        None => close(outside_marker_rect(engine, node).y, 0.0),
    }
    (item.border_rect.height, item.first_baseline())
}

/// Compare the items and their first fragments, which are markers unless the item has none,
/// with those of a page that was never edited.
fn assert_items_match_fresh(doc: &Document, engine: &LayoutEngine, ids: &[&str]) {
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(doc, &mut TextContext::new());
    let first = |engine: &LayoutEngine, id: &str| {
        let child = item_fragment(engine, node_id(doc, id)).first_child?;
        engine.fragments().get(child).map(|child| child.border_rect)
    };
    for id in ids {
        assert_eq!(rect_of(doc, engine, id), rect_of(doc, &fresh, id), "{id}");
        assert_eq!(first(engine, id), first(&fresh, id), "in {id}");
    }
}

#[test]
fn the_line_box_of_an_outside_marker_joins_the_first_line() {
    let (doc, engine) = line_items(
        "#large::marker,#tight::marker,#normal::marker,#lines::marker{font-size:40px}\
             #tight,#leading,#block div,#clip div{line-height:20px} #normal{line-height:normal}\
             #leading::marker{line-height:60px} #small::marker{font-size:8px}\
             #clip div{overflow:hidden}",
        "<li id='plain'>x</li><li id='large'>x</li><li id='tight'>x</li>\
             <li id='normal'>x</li><li id='leading'>x</li><li id='small'>x</li>\
             <li id='lines'>x<br>y</li><li id='block'><div id='child'>x</div></li>\
             <li id='clip'><div>x</div></li>",
    );
    for (id, height, baseline) in [
        ("plain", 40.0, 25.0),
        ("large", 47.0, 32.0),
        ("tight", 27.0, 22.0),
        ("normal", 35.0, 32.0),
        ("leading", 40.0, 35.0),
        ("small", 40.0, 25.0),
        ("lines", 87.0, 32.0),
        ("block", 30.0, 25.0),
        ("clip", 30.0, 25.0),
    ] {
        let line = item_line(&doc, &engine, id);
        assert_eq!(line, (height, Some(baseline)), "{id}");
    }
    let (item, child) = (
        rect_of(&doc, &engine, "block"),
        rect_of(&doc, &engine, "child"),
    );
    assert_eq!((child.y - item.y, child.height), (10.0, 20.0));
}

#[test]
fn an_item_without_a_line_is_as_tall_as_the_line_of_its_marker() {
    let (doc, engine) = line_items(
        "#tight{line-height:20px} #bare::marker{content:none} #none{list-style:none}\
             #hidden{display:none} #through p{margin:10px 0}",
        "<li id='empty'></li><li id='blank'> </li><li id='tight'></li>\
             <li id='low'><div style='height:20px'></div></li>\
             <li id='high'><div style='height:90px'></div></li>\
             <li id='none'></li><li id='bare'></li><li id='hidden'></li><li id='last'>x</li>\
             <li id='through'><p></p></li>",
    );
    for (id, height) in [
        ("empty", 40.0),
        ("blank", 40.0),
        ("tight", 20.0),
        ("low", 40.0),
        ("high", 90.0),
        ("through", 40.0),
    ] {
        assert_eq!(item_line(&doc, &engine, id), (height, None), "{id}");
    }
    let top = |id: &str| rect_of(&doc, &engine, id).y;
    close(top("none") - top("empty"), 40.0 + 40.0 + 20.0 + 40.0 + 90.0);
    close(top("last") - top("none"), 0.0);
    close(top("through") - top("last"), 50.0);
}

#[test]
fn terminal_rows_ignore_the_lines_of_markers() {
    let ids = ["plain", "empty", "large", "block", "last"];
    let rows = |list_style: &str| {
        let mut doc = Document::from_html(&format!(
            "<!doctype html><html><head><style>body,p,ul{{margin:0}} ul{{font-size:13.3333px;\
                 line-height:17px;list-style:{list_style}}} #large::marker{{font-size:40px}}\
                 </style></head><body><ul><li id='plain'>x</li><li id='empty'></li>\
                 <li id='large'>x</li><li id='block'><p>x</p></li><li id='last'>x</li></ul>\
                 </body></html>"
        ));
        doc.resolve_styles();
        let mut engine = LayoutEngine::new();
        engine.set_round_grid(Some((8.0, 17.0)));
        engine.layout_document(&doc, &mut TextContext::new());
        ids.map(|id| rect_of(&doc, &engine, id))
    };
    assert_eq!(rows("disc"), rows("none"));
}

#[test]
fn ordinary_markers_are_not_measured_and_no_marker_is_laid_out_twice() {
    let items = "<li>x</li><li><p>x</p></li>".repeat(20);
    let count = |rules: &str| {
        crate::fc::MARKER_STRUTS.with(|count| count.set(0));
        let (_, engine) = line_items(rules, &items);
        let measured = crate::fc::MARKER_STRUTS.with(|count| count.get());
        (engine.fragments().len(), measured)
    };
    let (bare, measured) = count("ul{list-style:none}");
    assert_eq!(measured, 0);
    assert_eq!(count(""), (bare + 40, 0), "one fragment for each marker");
    assert_eq!(count("li::marker{font-size:40px}"), (bare + 40, 40));
}

#[test]
fn editing_an_item_leaves_the_lines_of_other_markers_alone() {
    let mut html = String::from(
        "<!doctype html><html><head><style>body,p,ul{margin:0} ul{line-height:20px}\
             li::marker{font-size:40px}</style></head><body><ul>",
    );
    for i in (0..60).step_by(2) {
        let next = i + 1;
        html.push_str(&format!(
            "<li id='i{i}'>x</li><li id='i{next}'><p>x</p></li>"
        ));
    }
    html.push_str("</ul></body></html>");
    let (mut doc, mut text, mut engine) = incremental_layout(&html);
    let item = node_id(&doc, "i30");
    let child = doc.links(item).and_then(|links| links.first_child());
    assert!(doc.set_text(child.expect("text child"), "word"));
    doc.resolve_styles();
    crate::fc::MARKER_STRUTS.with(|count| count.set(0));
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_eq!(engine.last_cache_hits(), 0, "clean boxes are not looked at");
    let measured = crate::fc::MARKER_STRUTS.with(|count| count.get());
    assert_eq!(measured, 1, "only the edited item measures its marker");
    assert_items_match_fresh(&doc, &engine, &["i0", "i29", "i30", "i31", "i59"]);
}

#[test]
fn marker_lines_stay_fresh_through_edits() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body,p,ul{margin:0} ul{line-height:40px}\
             p{line-height:20px} li::marker{font-size:40px}</style></head><body><ul id='list'>\
             <li id='line'>x</li><li id='block'><p>x</p></li><li id='empty'></li>\
             <li id='last'>x</li></ul></body></html>",
    );
    let ids = ["line", "block", "empty", "last"];
    let height = |engine: &LayoutEngine, item: NodeId| {
        let item = item_fragment(engine, item);
        item.border_rect.height
    };
    let item = node_id(&doc, "line");
    close(height(&engine, item), 47.0);
    let child = doc.links(item).and_then(|links| links.first_child());
    assert!(doc.set_text(child.expect("text child"), ""));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_items_match_fresh(&doc, &engine, &ids);
    // The marker's line reaches 32 over the baseline, the item's own 15 under it.
    close(height(&engine, item), 47.0);
    for (style, expected) in [("line-height:20px", 27.0), ("list-style:none", 0.0)] {
        assert!(doc.set_attr(
            node_id(&doc, "list"),
            style_attr(),
            wave_dom::element::NamespaceId::None,
            None,
            style
        ));
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        assert_items_match_fresh(&doc, &engine, &ids);
        close(height(&engine, item), expected);
    }
}

#[test]
fn outside_markers_follow_vertical_lines() {
    for mode in ["vertical-rl", "vertical-lr"] {
        let (doc, engine) = layout_html(&format!(
            "<!doctype html><html><head><style>body{{margin:0}} #rtl{{direction:rtl}}\
                 ol{{writing-mode:{mode};height:300px;margin:0;padding:60px 0}}\
                 #big::marker{{font-size:48px}}</style></head><body><ol><li id='ltr'>x</li>\
                 <li id='rtl'>x</li><li id='big'>x</li></ol></body></html>"
        ));
        for id in ["ltr", "rtl", "big"] {
            let item = item_fragment(&engine, node_id(&doc, id)).border_rect;
            let marker = outside_marker_rect(&engine, node_id(&doc, id));
            assert!(marker.height > 20.0, "{mode} {id}: {marker:?}");
            close(item.width, if id == "big" { 32.0 } else { 16.0 });
            let is_from_left = mode == "vertical-lr";
            let centre = if is_from_left { item.width - 8.0 } else { 8.0 };
            close(marker.x + marker.width * 0.5, centre);
            if id == "rtl" {
                close(marker.y, item.height);
            } else {
                close(marker.y + marker.height, 0.0);
            }
        }
    }
}

fn natural(width: f32, height: f32) -> NaturalSize {
    NaturalSize {
        width: Some(width),
        height: Some(height),
        aspect_ratio: None,
    }
}

fn layout_images(html: &str, images: &[(&str, NaturalSize)]) -> (Document, LayoutEngine) {
    let mut doc = Document::from_html(html);
    for (url, size) in images {
        assert!(doc.set_marker_image_size(url, *size));
    }
    doc.resolve_styles();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut TextContext::new());
    (doc, engine)
}

#[test]
fn outside_images_stand_on_the_first_baseline_before_a_gap() {
    let (doc, engine) = layout_images(
        "<!doctype html><html><head><style>body,p{margin:0} #rtl{direction:rtl}\
             ul{list-style-image:url(https://test.example/a.png)} #tall{line-height:50px}\
             #boxed{padding:7px 9px;border:3px solid;text-align:center;text-indent:30px}\
             #block p{padding-top:20px}</style></head><body><ul><li id='ltr'>x</li>\
             <li id='rtl'>x</li><li id='tall'>x</li><li id='boxed'>x</li>\
             <li id='block'><p>x</p></li></ul></body></html>",
        &[("https://test.example/a.png", natural(10.0, 8.0))],
    );
    let rtl_x = rect_of(&doc, &engine, "rtl").width + 7.0;
    for (id, x, baseline) in [
        ("ltr", -17.0, 13.0),
        ("rtl", rtl_x, 13.0),
        ("tall", -17.0, 30.0),
        ("boxed", -5.0, 23.0),
        ("block", -17.0, 33.0),
    ] {
        let marker = outside_marker_rect(&engine, node_id(&doc, id));
        assert_eq!((marker.width, marker.height), (10.0, 8.0), "{id}");
        assert_eq!((marker.x, marker.y), (x, baseline - 8.0), "{id}");
    }
}

#[test]
fn outside_images_are_centred_on_vertical_lines() {
    let (doc, engine) = layout_images(
        "<!doctype html><html><head><style>body{margin:0} ul{writing-mode:vertical-rl;\
             height:300px;margin:0;padding:60px 0;line-height:20px;\
             list-style-image:url(https://test.example/a.png)}</style></head><body>\
             <ul><li id='item'>x</li></ul></body></html>",
        &[("https://test.example/a.png", natural(10.0, 8.0))],
    );
    let marker = outside_marker_rect(&engine, node_id(&doc, "item"));
    assert_eq!((marker.x, marker.y), (5.0, -15.0));
    assert_eq!((marker.width, marker.height), (10.0, 8.0));
}

const SHORT_IMAGE: &str = "https://test.example/short.png";
const TALL_IMAGE: &str = "https://test.example/tall.png";

/// List items with known metrics: a 40px line whose baseline is at 25px, and
/// images of 20x10 and 20x60. The class `tall` selects the second image.
fn image_items(items: &str) -> (Document, LayoutEngine) {
    layout_images(
        &format!(
            "<!doctype html><html><head><style>body,p,ul{{margin:0}} #rtl{{direction:rtl}}\
                 ul{{padding-left:150px;font-size:16px;line-height:40px;\
                 list-style-image:url({SHORT_IMAGE})}} .tall{{list-style-image:url({TALL_IMAGE})}}\
                 </style></head><body><ul>{items}</ul></body></html>"
        ),
        &[
            (SHORT_IMAGE, natural(20.0, 10.0)),
            (TALL_IMAGE, natural(20.0, 60.0)),
        ],
    )
}

/// The height of an item, the top of its marker image and the baseline of its first line. The
/// image must stand on that baseline, or on its own line in an item without one.
fn image_line(doc: &Document, engine: &LayoutEngine, id: &str) -> (f32, f32, Option<f32>) {
    let node = node_id(doc, id);
    let item = item_fragment(engine, node);
    let image = outside_marker_rect(engine, node);
    if let Some(baseline) = item.first_baseline() {
        assert_eq!(image.y + image.height, baseline, "{id}");
    }
    (item.border_rect.height, image.y, item.first_baseline())
}

#[test]
fn a_tall_outside_image_moves_the_first_line_down() {
    let (doc, engine) = image_items(
        "<li id='short'><span id='a'>x</span></li>\
             <li id='tall' class='tall'><span id='b'>x</span></li>\
             <li id='rtl' class='tall'>x</li><li id='lines' class='tall'>x<br>y</li>\
             <li id='padded' class='tall' style='padding:5px 0'>x</li>\
             <li id='fixed' class='tall' style='height:40px'>x</li><li id='last'>x</li>",
    );
    for (id, expected) in [
        ("short", (40.0, 15.0, Some(25.0))),
        ("tall", (75.0, 0.0, Some(60.0))),
        ("rtl", (75.0, 0.0, Some(60.0))),
        ("lines", (115.0, 0.0, Some(60.0))),
        ("padded", (85.0, 5.0, Some(65.0))),
        ("fixed", (40.0, 0.0, Some(60.0))),
        ("last", (40.0, 15.0, Some(25.0))),
    ] {
        assert_eq!(image_line(&doc, &engine, id), expected, "{id}");
    }
    let top = |id: &str| rect_of(&doc, &engine, id).y;
    close((top("b") - top("tall")) - (top("a") - top("short")), 35.0);
    close(top("last") - top("tall"), 75.0 + 75.0 + 115.0 + 85.0 + 40.0);
    let image = |id: &str| outside_marker_rect(&engine, node_id(&doc, id));
    assert_eq!(image("tall").x, -27.0);
    assert_eq!(image("rtl").x, rect_of(&doc, &engine, "rtl").width + 7.0);
}

#[test]
fn a_tall_outside_image_moves_the_child_that_has_the_first_line() {
    let (doc, engine) = image_items(
        "<li id='short'><p>x</p></li><li id='block' class='tall'><p id='p'>x</p><p>y</p></li>\
             <li id='lead' class='tall'><p style='padding-top:20px'>x</p></li>\
             <li id='margin' class='tall'><p style='margin-top:30px'>x</p></li>\
             <li id='later' class='tall'><div style='height:20px'></div>x<p>y</p></li>\
             <li id='list' class='tall'><ul><li>x</li></ul></li>\
             <li id='tight' class='tall'><div style='line-height:20px'>x</div></li>\
             <li id='low'><div style='line-height:20px'>x</div></li>",
    );
    for (id, expected) in [
        ("short", (40.0, 15.0, Some(25.0))),
        ("block", (115.0, 0.0, Some(60.0))),
        ("lead", (75.0, 0.0, Some(60.0))),
        ("margin", (75.0, 0.0, Some(60.0))),
        ("later", (135.0, 20.0, Some(80.0))),
        ("list", (75.0, 0.0, Some(60.0))),
        ("tight", (65.0, 0.0, Some(60.0))),
        ("low", (30.0, 15.0, Some(25.0))),
    ] {
        assert_eq!(image_line(&doc, &engine, id), expected, "{id}");
    }
    let (block, p) = (rect_of(&doc, &engine, "block"), rect_of(&doc, &engine, "p"));
    assert_eq!((p.y - block.y, p.height), (35.0, 40.0));
}

#[test]
fn an_outside_image_gives_an_item_without_lines_its_own_line() {
    let (doc, engine) = image_items(
        "<li id='short'></li><li id='tall' class='tall'></li>\
             <li id='blank' class='tall'> </li>\
             <li id='box' class='tall'><div style='height:20px'></div></li>\
             <li id='big' class='tall'><div style='height:90px'></div></li><li id='last'>x</li>",
    );
    for (id, height, top) in [
        ("short", 40.0, 15.0),
        ("tall", 75.0, 0.0),
        ("blank", 75.0, 0.0),
        ("box", 75.0, 0.0),
        ("big", 90.0, 0.0),
    ] {
        assert_eq!(image_line(&doc, &engine, id), (height, top, None), "{id}");
    }
    let top = |id: &str| rect_of(&doc, &engine, id).y;
    close(top("last") - top("short"), 40.0 + 75.0 * 3.0 + 90.0);
}

#[test]
fn a_wide_outside_image_moves_vertical_lines() {
    let (doc, engine) = layout_images(
        "<!doctype html><html><head><style>body,p{margin:0} ul{writing-mode:vertical-rl;\
             height:300px;margin:0;padding:60px 0;line-height:20px;\
             list-style-image:url(https://test.example/a.png)}</style></head><body><ul>\
             <li id='line'>x</li><li id='block'><p>x</p></li></ul></body></html>",
        &[("https://test.example/a.png", natural(60.0, 8.0))],
    );
    for id in ["line", "block"] {
        let node = node_id(&doc, id);
        let marker = outside_marker_rect(&engine, node);
        let width = item_fragment(&engine, node).border_rect.width;
        assert_eq!((width, marker.x, marker.width), (40.0, -20.0, 60.0), "{id}");
    }
}

#[test]
fn arriving_and_removed_tall_images_match_a_fresh_layout() {
    let (mut doc, mut text, mut engine) = incremental_layout(&format!(
        "<!doctype html><html><head><style>body,p{{margin:0}} ul{{line-height:40px;\
             list-style:square url({TALL_IMAGE})}}</style></head><body><ul id='list'>\
             <li id='line'>x</li><li id='block'><p>x</p></li><li id='empty'></li>\
             <li id='last'>x</li></ul></body></html>"
    ));
    let assert_fresh = |doc: &Document, engine: &LayoutEngine, height: f32| {
        assert_items_match_fresh(doc, engine, &["line", "block", "empty", "last"]);
        for id in ["line", "block", "empty"] {
            close(rect_of(doc, engine, id).height, height);
        }
    };
    assert_fresh(&doc, &engine, 40.0);
    assert!(doc.set_marker_image_size(TALL_IMAGE, natural(20.0, 60.0)));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_fresh(&doc, &engine, 75.0);
    assert!(doc.set_attr(
        node_id(&doc, "list"),
        style_attr(),
        wave_dom::element::NamespaceId::None,
        None,
        "list-style-image:none"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_fresh(&doc, &engine, 40.0);
}

#[test]
fn an_evicted_item_keeps_the_room_for_its_image() {
    let mut items = String::new();
    for i in 0..100 {
        items.push_str(&format!("<li id='i{i}' class='tall'>item {i}</li>"));
    }
    let (doc, mut engine) = image_items(&items);
    let item = node_id(&doc, "i80");
    let evicted = item_fragment(&engine, item).payload();
    assert!(matches!(evicted, FragmentPayload::EvictedInline { .. }));
    assert_eq!(image_line(&doc, &engine, "i80"), (75.0, 0.0, Some(60.0)));
    let root = engine.fragments().root().expect("root fragment");
    let scroll = crate::geometry::PhysicalPoint { x: 0.0, y: 6000.0 };
    engine.scroll_mut().set(root, scroll);
    assert!(engine.ensure_visible_inline_shaped(&doc, &mut TextContext::new()) > 0);
    let shaped = item_fragment(&engine, item).payload();
    assert!(matches!(shaped, FragmentPayload::LineRange { .. }));
    assert_eq!(image_line(&doc, &engine, "i80"), (75.0, 0.0, Some(60.0)));
}

#[test]
fn marker_images_fill_missing_dimensions_from_half_the_ascent() {
    let sized = |width, height, aspect_ratio| NaturalSize {
        width,
        height,
        aspect_ratio,
    };
    let cases = [
        ("none", sized(None, None, None), (8.0, 8.0)),
        ("wide", sized(None, None, Some(2.0)), (8.0, 4.0)),
        ("tall", sized(None, None, Some(0.5)), (4.0, 8.0)),
        ("width", sized(Some(20.0), None, None), (20.0, 8.0)),
        ("height", sized(None, Some(12.0), Some(2.0)), (24.0, 12.0)),
    ];
    let mut html = String::from(
        "<!doctype html><html><head><style>body{margin:0;font-size:20px}</style></head>\
             <body><ul><li id='gradient' style='list-style-image:linear-gradient(red,red)'>x</li>",
    );
    let urls = cases.map(|(id, ..)| format!("https://test.example/{id}"));
    for ((id, ..), url) in cases.iter().zip(&urls) {
        html.push_str(&format!(
            "<li id='{id}' style='list-style-image:url({url})'>x</li>"
        ));
    }
    html.push_str("</ul></body></html>");
    let images = urls.iter().zip(&cases);
    let images: Vec<_> = images.map(|(url, case)| (url.as_str(), case.1)).collect();
    let (doc, engine) = layout_images(&html, &images);
    let sizes = cases.iter().map(|(id, _, size)| (*id, *size));
    for (id, size) in sizes.chain([("gradient", (8.0, 8.0))]) {
        let marker = outside_marker_rect(&engine, node_id(&doc, id));
        assert_eq!((marker.width, marker.height), size, "{id}");
        assert_eq!(marker.x + marker.width, -7.0, "{id}");
    }
}

#[test]
fn inside_images_take_part_in_the_first_line() {
    let (doc, engine) = layout_images(
        "<!doctype html><html><head><style>body{margin:0} #rtl{direction:rtl}\
             ul{list-style:inside url(https://test.example/a.png)}</style></head><body><ul>\
             <li id='ltr'><span id='l'>x</span></li><li id='rtl'><span id='r'>x</span></li></ul>\
             </body></html>",
        &[("https://test.example/a.png", natural(10.0, 30.0))],
    );
    let (item, text) = (rect_of(&doc, &engine, "ltr"), rect_of(&doc, &engine, "l"));
    close(text.x - item.x, 17.0);
    assert!(item.height > 30.0, "the image grows the line: {item:?}");
    let (item, text) = (rect_of(&doc, &engine, "rtl"), rect_of(&doc, &engine, "r"));
    close(item.x + item.width - (text.x + text.width), 17.0);
}

#[test]
fn an_arriving_or_resized_image_relays_out_clean_list_items() {
    let url = "https://test.example/a.png";
    for position in ["outside", "inside"] {
        let mut doc = Document::from_html(&format!(
            "<!doctype html><html><head><style>body{{margin:0}}\
                 ul{{list-style:{position} square url({url})}}</style></head><body><ul>\
                 <li id='a'><span id='t'>x</span></li></ul></body></html>"
        ));
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut engine = LayoutEngine::new();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        for side in [10.0, 20.0] {
            assert!(doc.set_marker_image_size(url, natural(side, side)));
            assert!(!doc.set_marker_image_size(url, natural(side, side)));
            doc.resolve_styles();
            let _ = engine.layout_document_incremental(&mut doc, &mut text);
            let mut fresh = LayoutEngine::new();
            let _ = fresh.layout_document(&doc, &mut TextContext::new());
            let (incremental, full) = (rect_of(&doc, &engine, "t"), rect_of(&doc, &fresh, "t"));
            assert_eq!(incremental, full, "{position} {side}");
            if position == "outside" {
                let marker = outside_marker_rect(&engine, node_id(&doc, "a"));
                close(marker.width, side);
            } else {
                close(full.x - rect_of(&doc, &fresh, "a").x, side + 7.0);
            }
        }
    }
}

#[test]
fn outside_markers_keep_their_place_when_an_evicted_item_is_reshaped() {
    let mut html = String::from(
        "<!doctype html><html><head><style>body{margin:0} li{padding-top:5px}</style></head>\
             <body><ol>",
    );
    for i in 0..400 {
        html.push_str(&format!("<li id='i{i}'>item {i}</li>"));
    }
    html.push_str("</ol></body></html>");
    let (doc, mut engine) = layout_html(&html);
    let item = node_id(&doc, "i300");
    let evicted = item_fragment(&engine, item).payload();
    assert!(matches!(evicted, FragmentPayload::EvictedInline { .. }));
    let before = outside_marker_rect(&engine, item);
    close(outside_marker_baseline(&engine, item), 18.0);
    let root = engine.fragments().root().expect("root fragment");
    let scroll = crate::geometry::PhysicalPoint { x: 0.0, y: 6300.0 };
    engine.scroll_mut().set(root, scroll);
    let reshaped = engine.ensure_visible_inline_shaped(&doc, &mut TextContext::new());
    assert!(reshaped > 0, "reshaped={reshaped}");
    let shaped = item_fragment(&engine, item).payload();
    assert!(matches!(shaped, FragmentPayload::LineRange { .. }));
    assert_eq!(outside_marker_rect(&engine, item), before);
}

#[test]
fn outside_markers_neither_wrap_nor_widen_their_item() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0} ul{width:50px;padding-left:200px}\
             #words::marker{content:'aa bb cc dd '}</style></head><body>\
             <ul style=\"list-style-type:'XXXXXXXXXXXX'\"><li id='own'>x</li>\
             <li id='cb' style='position:relative'>x</li></ul>\
             <ul><li id='one'>x</li><li id='words'>x</li></ul></body></html>",
    );
    let fragments = engine.fragments();
    for id in ["own", "cb", "one", "words"] {
        let item = fragments.fragments_for_node(node_id(&doc, id))[0];
        let item = fragments.get(item).expect("item fragment");
        close(item.scroll_overflow(fragments).width, 50.0);
    }
    let height = |id| outside_marker_rect(&engine, node_id(&doc, id)).height;
    close(height("words"), height("one"));
}

#[test]
fn list_items_with_outside_markers_stay_cacheable() {
    let mut html =
        String::from("<!doctype html><html><head><style>body{margin:0}</style></head><body><ol>");
    for i in 0..100 {
        html.push_str(&format!("<li id='i{i}'>item {i}</li>"));
    }
    html.push_str("</ol></body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let item = node_id(&doc, "i50");
    let text_node = doc
        .links(item)
        .and_then(|links| links.first_child())
        .expect("text child");
    assert!(doc.set_text(text_node, &"word ".repeat(40)));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_eq!(engine.last_cache_misses(), 0, "clean list items stay");
    let mut fresh_text = TextContext::new();
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut fresh_text);
    for i in 0..100 {
        let id = node_id(&doc, &format!("i{i}"));
        let incremental = engine.bounding_client_rect(id).expect("incremental rect");
        let full = fresh.bounding_client_rect(id).expect("fresh rect");
        assert_eq!(incremental, full, "item {i}");
        let marker = outside_marker_rect(&engine, id);
        assert_eq!(marker, outside_marker_rect(&fresh, id), "marker {i}");
    }
}

#[test]
fn paragraphs_beside_a_float_stay_cacheable() {
    let mut html = String::from(
        "<!doctype html><style>body,p{margin:0}</style>\
         <div id='f' style='float:left;width:50px;height:4000px'></div>",
    );
    for i in 0..200 {
        html.push_str(&format!("<p id='p{i}'>word {i}</p>"));
    }
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let p = node_id(&doc, "p100");
    let text_node = doc
        .links(p)
        .and_then(|links| links.first_child())
        .expect("text child");
    assert!(doc.set_text(text_node, "changed"));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_eq!(
        engine.last_cache_misses(),
        0,
        "clean paragraphs beside a float stay"
    );
    assert!(
        engine.last_cache_hits() >= 199,
        "{} hits",
        engine.last_cache_hits()
    );
    // A changed float band must lay the clean paragraphs out again.
    let float = node_id(&doc, "f");
    assert!(doc.set_attr(
        float,
        markup5ever::LocalName::from("style"),
        wave_dom::element::NamespaceId::None,
        None,
        "float:left;width:50px;height:2000px"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert!(
        engine.last_cache_misses() >= 199,
        "{} misses",
        engine.last_cache_misses()
    );
}

fn mutate_float_band(
    html: &str,
    style: &str,
    ids: &[&str],
) -> (Vec<PhysicalRect>, Vec<PhysicalRect>, u32) {
    let (mut doc, mut text, mut engine) = incremental_layout(html);
    let before: Vec<_> = ids.iter().map(|id| rect_of(&doc, &engine, id)).collect();
    let node = node_id(&doc, "f");
    assert!(doc.set_attr(
        node,
        style_attr(),
        wave_dom::element::NamespaceId::None,
        None,
        style
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut TextContext::new());
    for id in ids {
        assert_eq!(
            rect_of(&doc, &engine, id),
            rect_of(&doc, &fresh, id),
            "{id} after {style}"
        );
    }
    let after: Vec<_> = ids.iter().map(|id| rect_of(&doc, &engine, id)).collect();
    (before, after, engine.last_cache_hits())
}

#[test]
fn float_band_controls_match_a_fresh_layout() {
    let page = |body: String| {
        format!(
            "<!doctype html><style>body,p{{margin:0;font:10px/10px monospace}}\
             #wrap{{width:300px}}</style><div id='wrap'>{body}</div>"
        )
    };
    // The float ends inside the box, above the later paragraph.
    let p = "word word word word word word word word word word word word word word \
             word word word word word word word word word word word word word word";
    let (before, after, _) = mutate_float_band(
        &page(format!(
            "<div id='f' style='float:left;width:100px;height:20px'></div>\
             <p id='p0'>{p}</p><p id='p1'>{p}</p>"
        )),
        "float:left;width:100px;height:60px",
        &["p0", "p1"],
    );
    assert_ne!(before, after, "a float that ends inside the box");
    // The float moves down with the same width and height.
    let (before, after, _) = mutate_float_band(
        &page(format!(
            "<div id='f' style='float:left;width:100px;height:40px'></div>\
             <p id='p0'>{p}</p><p id='p1'>{p}</p>"
        )),
        "float:left;width:100px;height:40px;margin-top:30px",
        &["p0", "p1"],
    );
    assert_ne!(before, after, "a float that moves with the same size");
    // A cleared box below the float moves with the float's end.
    let (before, after, _) = mutate_float_band(
        &page(format!(
            "<div id='f' style='float:left;width:100px;height:30px'></div>\
             <div id='c' style='clear:both'>clear</div><p id='p1'>{p}</p>"
        )),
        "float:left;width:100px;height:70px",
        &["c", "p1"],
    );
    assert_ne!(before, after, "clear");
    // A float in a later sibling leaves the earlier sibling's cache alone.
    let (before, after, hits) = mutate_float_band(
        &page(format!(
            "<div id='a'><p id='p0'>{p}</p></div>\
             <div id='b'><div id='f' style='float:left;width:100px;height:30px'></div>\
             <p id='p1'>{p}</p></div>"
        )),
        "float:left;width:100px;height:90px",
        &["p0", "p1"],
    );
    assert_eq!(before[0], after[0], "the earlier sibling stays put");
    assert_ne!(before[1], after[1], "the later sibling moves");
    assert!(hits > 0, "the earlier sibling is reused: {hits}");
}

#[test]
fn counter_changes_relay_out_the_markers_of_clean_list_items() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <ol id='list'><li id='a'>a</li><li id='b'>b</li><li id='c'>c</li></ol></body></html>",
    );
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let before = outside_marker_rect(&engine, node_id(&doc, "c")).width;
    assert!(doc.set_attr(
        node_id(&doc, "list"),
        markup5ever::LocalName::from("start"),
        wave_dom::element::NamespaceId::None,
        None,
        "100"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let mut fresh_text = TextContext::new();
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut fresh_text);
    let after = outside_marker_rect(&fresh, node_id(&doc, "c")).width;
    assert!(after > before, "the third marker grows from 3. to 102.");
    for id in ["a", "b", "c"] {
        let item = node_id(&doc, id);
        let marker = outside_marker_rect(&engine, item);
        assert_eq!(marker, outside_marker_rect(&fresh, item), "{id}");
    }
}

#[test]
fn structural_append_child_rebuilds_and_lays_out_new_child() {
    let (mut doc, mut engine) = {
        let mut doc = Document::from_html(
                "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
                 <div id='host' style='width:200px'><div id='first' style='height:50px'></div></div></body></html>",
            );
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut engine = LayoutEngine::new();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        (doc, engine)
    };
    let host = node_id(&doc, "host");
    let child = doc.create_element(
        markup5ever::LocalName::from("div"),
        wave_dom::element::NamespaceId::Html,
        None,
    );
    let child_text = doc.create_text("new child");
    assert!(doc.append_child(child, child_text));
    assert!(doc.append_child(host, child));
    doc.resolve_styles();
    let mut text = TextContext::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let rect = engine.bounding_client_rect(child).expect("new child rect");
    close(rect.width, 200.0);
    close(rect.y, 50.0);
    assert!(rect.height > 0.0);
}

#[test]
fn toggling_details_open_rebuilds_children_whose_display_is_unchanged() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <details id='d'><summary>More</summary><div style='display:contents'>\
             <p style='height:32px;margin:0'>body</p></div></details></body></html>",
    );
    let closed = rect_of(&doc, &engine, "d").height;
    assert!(closed > 0.0);
    let details = node_id(&doc, "d");
    let open = markup5ever::LocalName::from("open");
    let ns = wave_dom::element::NamespaceId::None;
    assert!(doc.set_attr(details, open.clone(), ns, None, ""));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let opened = rect_of(&doc, &engine, "d").height;
    close(opened - closed, 32.0);
    assert!(doc.remove_attr(details, &open, ns));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    close(rect_of(&doc, &engine, "d").height, closed);
}

#[test]
fn scroll_reshapes_newly_visible_evicted_inline_blocks() {
    let mut html = String::from(
            "<!doctype html><html><head><style>body{margin:0} p{margin:0;height:20px}</style></head><body>",
        );
    for i in 0..500 {
        html.push_str(&format!("<p id='p{i}'>para {i}</p>"));
    }
    html.push_str("</body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let frag_for = |eng: &LayoutEngine, node: NodeId| {
        *eng.fragments()
            .fragments_for_node(node)
            .first()
            .expect("fragment")
    };
    let p100 = node_id(&doc, "p100");
    let p400 = node_id(&doc, "p400");
    let p499 = node_id(&doc, "p499");
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p400))
            .expect("p400 frag")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    let glyphs_before = engine.fragments().glyphs().len();
    let root = engine.fragments().root().expect("root fragment");
    engine
        .scroll_mut()
        .set(root, crate::geometry::PhysicalPoint { x: 0.0, y: 8000.0 });
    let reshaped = engine.ensure_visible_inline_shaped(&doc, &mut text);
    assert!(reshaped > 0, "reshaped={reshaped}");
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p400))
            .expect("p400 frag")
            .payload(),
        FragmentPayload::LineRange { .. }
    ));
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p100))
            .expect("p100 frag")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p499))
            .expect("p499 frag")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    assert!(engine.fragments().glyphs().len() > glyphs_before);
}

#[test]
fn sticky_fragment_records_constraint() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='scroll' style='width:200px;height:100px;overflow:auto'>\
             <div id='sticky' style='position:sticky;top:10px;height:20px'>x</div></div></body></html>",
        );
    let node = node_id(&doc, "sticky");
    let frag = engine.fragments().fragments_for_node(node)[0];
    let fragment = engine.fragments().get(frag).expect("sticky fragment");
    let crate::fragment::FragmentPayload::Sticky(index) = fragment.payload() else {
        panic!("sticky payload missing");
    };
    let constraint = engine.fragments().sticky(index).expect("sticky constraint");
    assert!(constraint.containing_block_fragment.is_some());
    assert!(constraint.scroll_container_fragment.is_some());
}

fn style_attr() -> markup5ever::LocalName {
    markup5ever::LocalName::from("style")
}

pub(crate) fn incremental_layout(html: &str) -> (Document, TextContext, LayoutEngine) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    (doc, text, engine)
}

#[test]
fn float_in_cached_sibling_is_lost() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='host' style='width:200px'>\
             <div id='a'><div id='f' style='float:left;width:50px;height:20px'></div></div>\
             <div id='b' style='clear:both;height:30px'>clear</div></div></body></html>",
    );
    let b = node_id(&doc, "b");
    assert!(doc.set_attr(
        b,
        style_attr(),
        wave_dom::element::NamespaceId::None,
        None,
        "clear:both;height:40px"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let incremental_b = rect_of(&doc, &engine, "b");
    let mut fresh_text = TextContext::new();
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut fresh_text);
    let fresh_b = rect_of(&doc, &fresh, "b");
    close(incremental_b.y, fresh_b.y);
    close(incremental_b.height, fresh_b.height);
    assert!(incremental_b.y >= 20.0 - 1e-2, "b.y={}", incremental_b.y);
}

#[test]
fn parent_font_size_invalidates_descendant_cache() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='parent' style='font-size:16px'><div id='child'>x</div></div></body></html>",
    );
    let parent = node_id(&doc, "parent");
    let child = node_id(&doc, "child");
    let before = engine.bounding_client_rect(child).expect("child before");
    assert!(doc.set_attr(
        parent,
        style_attr(),
        wave_dom::element::NamespaceId::None,
        None,
        "font-size:40px"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let incremental = engine
        .bounding_client_rect(child)
        .expect("child incremental");
    let mut fresh_text = TextContext::new();
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut fresh_text);
    let expected = fresh.bounding_client_rect(child).expect("child fresh");
    assert_eq!(incremental, expected);
    assert!(
        incremental.height > before.height,
        "height={}",
        incremental.height
    );
}

#[test]
fn renumbered_text_in_clean_subtrees_drops_only_the_layouts_around_it() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body{margin:0;counter-reset:n}\
             #first{counter-increment:n} #first.on{counter-increment:n 1000}\
             #second{width:max-content} #second::before{content:counter(n)}</style></head>\
             <body><div id='first'></div><div><div id='second'>x</div></div>\
             <div id='third'>x</div></body></html>",
    );
    let before = rect_of(&doc, &engine, "second");
    assert!(doc.set_attr(
        node_id(&doc, "first"),
        markup5ever::LocalName::from("class"),
        wave_dom::element::NamespaceId::None,
        None,
        "on"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut TextContext::new());
    let after = rect_of(&doc, &engine, "second");
    assert_eq!(after, rect_of(&doc, &fresh, "second"));
    assert!(after.width > before.width, "{before:?} -> {after:?}");
    assert_eq!(engine.last_cache_hits(), 1, "the third block is reused");
}

#[test]
fn stylesheet_mutation_invalidates_layout_cache() {
    let (mut doc, mut text, mut engine) = incremental_layout(
            "<!doctype html><html><head><style>body{margin:0} #box{width:100px;height:20px}</style></head><body>\
             <div id='box'></div></body></html>",
        );
    close(rect_of(&doc, &engine, "box").height, 20.0);
    doc.add_author_stylesheet("#box { height: 80px; }");
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    close(rect_of(&doc, &engine, "box").height, 80.0);
    assert_eq!(engine.last_cache_hits(), 0);
}

#[test]
fn sticky_cache_does_not_lose_external_scroll_container() {
    let (mut doc, mut text, mut engine) = incremental_layout(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='scroll' style='width:200px;height:100px;overflow:auto'>\
             <div id='inner'><div id='sticky' style='position:sticky;top:10px;height:20px'>x</div></div>\
             <div id='sibling' style='height:30px'>s</div></div></body></html>",
        );
    let sibling = node_id(&doc, "sibling");
    assert!(doc.set_attr(
        sibling,
        style_attr(),
        wave_dom::element::NamespaceId::None,
        None,
        "height:40px"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let node = node_id(&doc, "sticky");
    let frag = engine.fragments().fragments_for_node(node)[0];
    let fragment = engine.fragments().get(frag).expect("sticky fragment");
    let FragmentPayload::Sticky(index) = fragment.payload() else {
        panic!("sticky payload missing");
    };
    let constraint = engine.fragments().sticky(index).expect("sticky constraint");
    assert!(constraint.containing_block_fragment.is_some());
    assert!(constraint.scroll_container_fragment.is_some());
}

#[test]
fn release_scratch_forgets_layouts_a_pass_would_reuse() {
    let mut html =
        String::from("<!doctype html><html><head><style>body{margin:0}</style></head><body>");
    for i in 0..20 {
        html.push_str(&format!("<div id='b{i}' style='height:10px'>b{i}</div>"));
    }
    html.push_str("</body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let first = rect_of(&doc, &engine, "b19");
    // The tree of the pass before is all that reuse needs, so passes in a row keep hitting.
    // An engine that kept no tree between passes would lay every block out again.
    for pass in 0..3 {
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        assert!(engine.last_cache_hits() > 0, "pass {pass}");
        assert_eq!(rect_of(&doc, &engine, "b19"), first, "pass {pass}");
    }
    engine.release_scratch();
    assert!(engine.cache.is_empty());
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_eq!(engine.last_cache_hits(), 0);
    assert_eq!(rect_of(&doc, &engine, "b19"), first);
}

#[test]
fn ensure_visible_inline_shaped_preserves_percent_width_basis() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='parent' style='width:250px'>\
             <div id='spacer' style='height:5000px'></div>\
             <div id='half' style='width:50%'>\
             <span id='inner' style='display:inline-block;width:100%;height:10px'></span>text</div>\
             </div></body></html>",
    );
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let half_node = node_id(&doc, "half");
    let half_frag = engine.fragments().fragments_for_node(half_node)[0];
    assert!(matches!(
        engine
            .fragments()
            .get(half_frag)
            .expect("half frag")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    let half_y = engine.bounding_client_rect(half_node).expect("half rect").y;
    let root = engine.fragments().root().expect("root fragment");
    engine
        .scroll_mut()
        .set(root, crate::geometry::PhysicalPoint { x: 0.0, y: half_y });
    assert!(engine.ensure_visible_inline_shaped(&doc, &mut text) > 0);
    close(rect_of(&doc, &engine, "inner").width, 125.0);
}

#[test]
fn selector_restyled_sibling_invalidates_incremental_cache() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body{margin:0} \
             #a{width:100px;height:20px} #b{width:100px;height:30px} \
             #a.on + #b{height:90px}</style></head><body>\
             <div id='a'></div><div id='b'></div></body></html>",
    );
    close(rect_of(&doc, &engine, "b").height, 30.0);
    let a = node_id(&doc, "a");
    assert!(doc.set_attr(
        a,
        markup5ever::LocalName::from("class"),
        wave_dom::element::NamespaceId::None,
        None,
        "on"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    close(rect_of(&doc, &engine, "b").height, 90.0);
    let mut fresh_text = TextContext::new();
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut fresh_text);
    assert_eq!(rect_of(&doc, &engine, "b"), rect_of(&doc, &fresh, "b"));
}

#[test]
fn evicted_descendant_entering_band_invalidates_cached_subtree() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body{margin:0} \
             #spacer{height:3500px} #wrap{margin-top:-1600px;height:1000px} \
             #inner{height:600px} p{margin:0;height:20px}</style></head><body>\
             <div id='spacer'></div><div id='wrap'><div id='inner'></div>\
             <p id='p'>hello visible text</p>\
             <div style='position:absolute;width:0;height:0'></div></div></body></html>",
    );
    let p = node_id(&doc, "p");
    let p_frag = engine.fragments().fragments_for_node(p)[0];
    assert!(matches!(
        engine.fragments().get(p_frag).expect("p frag").payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    let spacer = node_id(&doc, "spacer");
    assert!(doc.set_attr(
        spacer,
        style_attr(),
        wave_dom::element::NamespaceId::None,
        None,
        "height:100px"
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let p_frag = engine.fragments().fragments_for_node(p)[0];
    assert!(matches!(
        engine.fragments().get(p_frag).expect("p frag").payload(),
        FragmentPayload::LineRange { .. }
    ));
}

fn nested_page(depth: usize, inner: &str) -> String {
    format!(
        "<!doctype html><style>body{{margin:0}}</style><div id='outer'>{}{}{}",
        "<div>".repeat(depth),
        inner,
        "</div>".repeat(depth + 1)
    )
}

fn nested_visits(depth: usize, count: usize) -> usize {
    let rows = "<div style='height:4px'></div>".repeat(count);
    let html = nested_page(depth, &rows);
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    crate::fragment_visits::during(|| {
        let _ = engine.layout_document(&doc, &mut text);
    })
    .visited
}

#[test]
fn caching_a_nested_block_visits_only_its_own_children() {
    let [few, many] = [10, 20].map(|count| nested_visits(40, count));
    assert!(many <= few + 40, "{few} -> {many}");
}

fn outer_flags(html: &str) -> u32 {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let node = node_id(&doc, "outer");
    let id = engine.fragments().fragments_for_node(node)[0];
    let box_id = engine.fragments().get(id).expect("outer fragment").box_id;
    engine
        .cache
        .layout_of(box_id, id)
        .expect("outer entry")
        .flags
}

#[test]
fn deep_sticky_and_evicted_text_reach_the_outer_cache_entry() {
    let sticky = nested_page(40, "<div style='position:sticky;top:0'>s</div>");
    assert!(outer_flags(&sticky) & SubtreeFlags::CONTAINS_STICKY != 0);
    let evicted = format!(
        "<!doctype html><style>body{{margin:0}} #spacer{{height:3500px}} #outer{{margin-top:-1600px;height:1000px}}</style>\
         <div id='spacer'></div><div id='outer'>{}<div style='height:600px'></div><p style='margin:0;height:20px'>hello visible text</p>{}</div>",
        "<div>".repeat(40),
        "</div>".repeat(40)
    );
    assert!(outer_flags(&evicted) & CACHE_FLAG_EVICTED != 0);
}

fn outer_walk(html: &str) -> u32 {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let node = node_id(&doc, "outer");
    let id = engine.fragments().fragments_for_node(node)[0];
    let tree = engine.fragments();
    let box_id = tree.get(id).expect("outer fragment").box_id;
    let entry = engine.cache.layout_of(box_id, id).expect("outer entry");
    let (mut walk, mut stack) = (0, vec![id]);
    while let Some(at) = stack.pop() {
        let Some(fragment) = tree.get(at) else {
            continue;
        };
        walk |= match fragment.payload() {
            FragmentPayload::EvictedInline { .. } => CACHE_FLAG_EVICTED,
            FragmentPayload::LineRange { .. } => CACHE_FLAG_SHAPED,
            FragmentPayload::Sticky(_) => SubtreeFlags::CONTAINS_STICKY,
            _ => 0,
        };
        if fragment.is_freed_block() {
            walk |= CACHE_FLAG_EVICTED;
        }
        stack.extend(tree.children(at));
    }
    let mask = CACHE_FLAG_EVICTED | CACHE_FLAG_SHAPED | SubtreeFlags::CONTAINS_STICKY;
    assert_eq!(entry.flags & mask, walk);
    walk
}

#[test]
fn table_cell_marks_reach_the_outer_cache_entry() {
    let sticky = nested_page(
        2,
        "<table><tr><td><div style='position:sticky;top:0'>s</div></td></tr></table>",
    );
    assert!(outer_walk(&sticky) & SubtreeFlags::CONTAINS_STICKY != 0);
    let evicted = format!(
        "<!doctype html><style>body{{margin:0}} #spacer{{height:3500px}} #outer{{margin-top:-1600px;height:1000px}}</style>\
         <div id='spacer'></div><div id='outer'>{}{}{}</div>",
        "<div>".repeat(2),
        "<table><tr><td><div style='height:600px'></div><p style='margin:0;height:20px'>hello visible text</p></td></tr></table>",
        "</div>".repeat(3)
    );
    assert!(outer_walk(&evicted) & CACHE_FLAG_EVICTED != 0);
}

#[test]
fn out_of_flow_text_reaches_the_outer_cache_entry() {
    let html = "<!doctype html><style>body{margin:0}</style><div id='outer'><div><div style='position:relative'>\
        <div style='position:absolute;top:0'>hello visible text</div></div></div></div>";
    assert!(outer_walk(html) & CACHE_FLAG_SHAPED != 0);
}

#[test]
fn ensure_visible_inline_shaped_uses_grid_item_width_basis() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>body{margin:0} \
             #grid{display:grid;grid-template-columns:100px;width:200px} \
             #spacer{height:5000px} #item{width:50%} \
             #inner{display:inline-block;width:100%;height:10px}</style></head><body>\
             <div id='grid'><div id='spacer'><p></p><p></p><p></p><p></p></div>\
             <div id='item'><span id='inner'></span>text</div></div></body></html>",
    );
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let item_node = node_id(&doc, "item");
    let item_frag = engine.fragments().fragments_for_node(item_node)[0];
    assert!(matches!(
        engine
            .fragments()
            .get(item_frag)
            .expect("item frag")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    let item_y = engine.bounding_client_rect(item_node).expect("item rect").y;
    let root = engine.fragments().root().expect("root fragment");
    engine
        .scroll_mut()
        .set(root, crate::geometry::PhysicalPoint { x: 0.0, y: item_y });
    assert!(engine.ensure_visible_inline_shaped(&doc, &mut text) > 0);
    close(rect_of(&doc, &engine, "inner").width, 50.0);
}

#[test]
fn nested_overflow_auto_scroller_reshapes_visible_paragraph() {
    let mut html = String::from(
        "<!doctype html><html><head><style>body{margin:0} \
             #scroller{height:100px;overflow:auto} p{margin:0;height:20px}</style>\
             </head><body><div id='scroller'>",
    );
    for i in 0..500 {
        html.push_str(&format!("<p id='p{i}'>para {i}</p>"));
    }
    html.push_str("</div></body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let frag_for = |eng: &LayoutEngine, node: NodeId| {
        *eng.fragments()
            .fragments_for_node(node)
            .first()
            .expect("fragment")
    };
    let p100 = node_id(&doc, "p100");
    let p400 = node_id(&doc, "p400");
    let p499 = node_id(&doc, "p499");
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p400))
            .expect("p400 frag")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    let scroller_node = node_id(&doc, "scroller");
    let scroller = frag_for(&engine, scroller_node);
    engine.scroll_mut().set(
        scroller,
        crate::geometry::PhysicalPoint { x: 0.0, y: 8000.0 },
    );
    let reshaped = engine.ensure_visible_inline_shaped(&doc, &mut text);
    assert!(reshaped > 0, "reshaped={reshaped}");
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p400))
            .expect("p400 frag")
            .payload(),
        FragmentPayload::LineRange { .. }
    ));
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p100))
            .expect("p100 frag")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p499))
            .expect("p499 frag")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
}

#[test]
fn float_exclusions_prevent_eviction_and_preserve_wrapping() {
    let mut doc = Document::from_html(
            "<!doctype html><html><head><style>body{margin:0} \
             #box{width:200px} #fl{float:left;width:100px;height:5000px} \
             #spacer{height:3000px} #p{margin:0;height:20px}</style></head><body>\
             <div id='box'><div id='fl'></div><div id='spacer'></div><div id='p'>a a a a a</div></div></body></html>",
        );
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let p = node_id(&doc, "p");
    let p_frag = engine.fragments().fragments_for_node(p)[0];
    let fragment = engine.fragments().get(p_frag).expect("p fragment");
    assert!(matches!(
        fragment.payload(),
        FragmentPayload::LineRange { .. }
    ));
    let line_width = engine.fragments().lines_for(fragment)[0].rect.width;
    close(line_width, 100.0);
    let root = engine.fragments().root().expect("root fragment");
    let p_y = engine.bounding_client_rect(p).expect("p rect").y;
    engine
        .scroll_mut()
        .set(root, crate::geometry::PhysicalPoint { x: 0.0, y: p_y });
    let _ = engine.ensure_visible_inline_shaped(&doc, &mut text);
    let p_frag = engine.fragments().fragments_for_node(p)[0];
    let fragment = engine.fragments().get(p_frag).expect("p fragment");
    let line_width = engine.fragments().lines_for(fragment)[0].rect.width;
    close(line_width, 100.0);
}

#[test]
fn img_aspect_ratio_auto_prefers_natural_ratio() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'>\
             <img id='pic' width='20' height='50' style='width:100px;height:auto;border:20px solid;aspect-ratio:auto 2/1'></div></body></html>",
        );
    let pic = rect_of(&doc, &engine, "pic");
    close(pic.width, 140.0);
    close(pic.height, 90.0);

    let mut doc = Document::from_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'>\
             <img id='natural' width='20' height='50' style='width:100px;height:auto;border:20px solid;aspect-ratio:auto 2/1'></div></body></html>",
        );
    let natural = node_id(&doc, "natural");
    doc.element_mut(natural)
        .expect("img element")
        .ensure_rare()
        .replaced = Some(Box::new(ReplacedData::Image(ImageResourceState {
        src: "".into(),
        natural_width: 20.0,
        natural_height: 50.0,
        loaded: true,
        dims_only: false,
        request_id: 0,
        failed: false,
    })));
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut text);
    let natural = rect_of(&doc, &engine, "natural");
    close(natural.width, 140.0);
    close(natural.height, 290.0);
}

#[test]
fn border_box_aspect_ratio_applies_to_border_box() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'>\
             <div id='c' style='width:100px;border:20px solid;box-sizing:border-box;aspect-ratio:2/1'></div></div></body></html>",
        );
    let c = rect_of(&doc, &engine, "c");
    close(c.width, 100.0);
    close(c.height, 50.0);
}

#[test]
fn inline_flex_ignores_indefinite_percentage_child_width() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'>\
             <div id='f' style='display:inline-flex'><div style='width:50%'>\
             <div style='width:40px;height:10px'></div></div></div></div></body></html>",
    );
    let f = rect_of(&doc, &engine, "f");
    close(f.width, 40.0);
    close(f.height, 10.0);
}

const FLEX_CANVAS: &str = "<canvas id='replaced' width='600' height='300'></canvas>";
const FLEX_IMAGE: &str = "<img id='replaced'>";

/// The width of a flex item with a 5px border, then the size of the 600x300 element in it,
/// whose height is 100%. The flex container is in a block that is 200px high.
fn percentage_height_sizes(element: &str, container: &str, item: &str, display: &str) -> [f32; 3] {
    let mut doc = Document::from_html(&format!(
        "<!doctype html><html><head><style>body{{margin:0}} #flex{{display:flex;{container}}}\
             #item{{border:5px solid;{item}}} #replaced{{height:100%;display:{display}}}</style>\
             </head><body><div style='height:200px'><div id='flex'><div id='item'>{element}</div>\
             </div></div></body></html>"
    ));
    if element.contains(FLEX_IMAGE) {
        let image = node_id(&doc, "replaced");
        doc.element_mut(image)
            .expect("img element")
            .ensure_rare()
            .replaced = Some(Box::new(ReplacedData::Image(ImageResourceState {
            src: "".into(),
            natural_width: 600.0,
            natural_height: 300.0,
            loaded: true,
            dims_only: false,
            request_id: 0,
            failed: false,
        })));
    }
    doc.resolve_styles();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut TextContext::new());
    let replaced = rect_of(&doc, &engine, "replaced");
    let item = rect_of(&doc, &engine, "item");
    [item.width, replaced.width, replaced.height]
}

fn check_percentage_height(container: &str, item: &str, display: &str, expected: [f32; 3]) {
    for element in [FLEX_CANVAS, FLEX_IMAGE] {
        for basis in ["0", "auto"] {
            let item = format!("flex-basis:{basis};{item}");
            let sizes = percentage_height_sizes(element, container, &item, display);
            assert_eq!(sizes, expected, "{element} {container} {item} {display}");
        }
    }
}

fn check_nested_percentage_height(item: &str, child: &str, expected: [f32; 3]) {
    for element in [FLEX_CANVAS, FLEX_IMAGE] {
        for basis in ["0", "auto"] {
            let item = format!("flex-basis:{basis};{item}");
            let child = format!("<span style='{child}'>{element}</span>");
            let sizes = percentage_height_sizes(&child, "height:100%", &item, "block");
            assert_eq!(sizes, expected, "{item} {child}");
        }
    }
}

#[test]
fn a_stretched_row_item_is_as_wide_as_its_content_at_the_stretched_height() {
    for display in ["inline", "block"] {
        let check = |item: &str, expected: [f32; 3]| {
            check_percentage_height("height:100%", item, display, expected);
        };
        check("", [390.0, 380.0, 190.0]);
        check("box-sizing:border-box", [390.0, 380.0, 190.0]);
        check("margin:10px", [350.0, 340.0, 170.0]);
        check("max-height:100px", [210.0, 200.0, 100.0]);
    }
}

#[test]
fn content_of_a_flex_item_without_a_definite_height_keeps_its_natural_size() {
    let check = |container: &str, display: &str| {
        check_percentage_height(container, "", display, [610.0, 600.0, 300.0]);
    };
    check("", "block");
    for display in ["inline", "block"] {
        check("height:100%;align-items:start", display);
        check(
            "display:inline-flex;height:200px;align-items:start",
            display,
        );
    }
    check("flex-direction:column;align-items:start", "block");
    check(
        "flex-direction:column;align-items:start;height:100%",
        "block",
    );
}

#[test]
fn a_nested_flex_row_sizes_its_items_at_its_own_definite_height() {
    let row = "height:100%";
    check_percentage_height(row, "display:flex", "inline", [390.0, 380.0, 190.0]);
    let half = "display:flex;height:50%";
    check_percentage_height(row, half, "inline", [210.0, 200.0, 100.0]);

    let check = check_nested_percentage_height;
    for item in ["", "display:flex"] {
        let full = "display:inline-flex;height:100%";
        check(item, full, [390.0, 380.0, 190.0]);
        let half = "display:inline-flex;height:50%";
        check(item, half, [200.0, 190.0, 95.0]);
    }
    check("display:flex", "", [390.0, 380.0, 190.0]);
    check("display:flex", "border:5px solid", [380.0, 360.0, 180.0]);
}

#[test]
fn a_flex_container_sized_by_its_parent_applies_its_own_height_and_limits_once() {
    let check = check_nested_percentage_height;
    for direction in ["row", "column"] {
        let flex = format!("display:flex;flex-direction:{direction}");
        let half = [210.0, 200.0, 100.0];
        check(&format!("{flex};height:50%"), "height:100%", half);
        check(&format!("{flex};max-height:50%"), "height:100%", half);
        let tall = [510.0, 500.0, 250.0];
        check(&format!("{flex};min-height:125%"), "height:100%", tall);
    }
    check("display:flex;max-height:50%", "", [210.0, 200.0, 100.0]);
    check("display:flex;min-height:125%", "", [510.0, 500.0, 250.0]);

    let column = "display:flex;flex-direction:column";
    check(column, "display:flex;height:50%", [200.0, 190.0, 95.0]);
    let shrunk = "display:flex;height:250px;min-height:0";
    check(column, shrunk, [510.0, 380.0, 190.0]);
}

/// The width and height of `#item`, which does not stretch in its flex container, followed by
/// those of `#child`, a block in it. The container is 100px wide.
fn unstretched_item_sizes(container: &str, item: &str, child: &str) -> [f32; 4] {
    let (doc, engine) = layout_html(&format!(
        "<!doctype html><html><head><style>body{{margin:0}} #flex{{display:flex;width:100px;\
             {container}}} #item{{align-self:start;{item}}} #child{{{child}}}</style></head><body>\
             <div id='flex'><div id='item'><div id='child'></div></div></div></body></html>"
    ));
    let [item, child] = ["item", "child"].map(|id| rect_of(&doc, &engine, id));
    [item.width, item.height, child.width, child.height]
}

#[test]
fn a_minimum_height_of_an_unstretched_item_stretches_the_content_of_grids_and_rows() {
    let sizes = |display: &str, style: &str| {
        let item = format!("display:{display};width:20px;{style}");
        unstretched_item_sizes("height:200px", &item, "")
    };
    let filled = [20.0, 100.0, 20.0, 100.0];
    assert_eq!(sizes("grid", "min-height:50%"), filled);
    assert_eq!(sizes("grid", "min-height:100px"), filled);
    let stretched = [20.0, 200.0, 20.0, 200.0];
    let stretch = "min-height:50%;align-self:stretch";
    assert_eq!(sizes("grid", stretch), stretched);
    assert_eq!(sizes("flex", "min-height:50%"), [20.0, 100.0, 0.0, 100.0]);
}

#[test]
fn a_table_that_is_a_flex_item_resolves_percentage_heights_against_the_container() {
    let small = "width:20px;height:10px";
    let sizes = |container: &str, style: &str, child: &str| {
        unstretched_item_sizes(container, &format!("display:table;{style}"), child)
    };
    let row = "height:200px";
    let half = [20.0, 100.0, 20.0, 10.0];
    assert_eq!(sizes(row, "height:50%", small), half);
    assert_eq!(sizes(row, "min-height:50%", small), half);
    assert_eq!(sizes(row, "height:50%", ""), [0.0, 100.0, 0.0, 0.0]);
    assert_eq!(sizes("", "height:50%", small), [20.0, 10.0, 20.0, 10.0]);
    let stretched = [20.0, 200.0, 20.0, 10.0];
    assert_eq!(sizes(row, "align-self:stretch", small), stretched);
    let column = "height:200px;flex-direction:column";
    assert_eq!(sizes(column, "height:50%", small), half);
}

#[test]
fn a_table_that_is_a_flex_item_is_at_least_as_tall_as_its_content() {
    let sizes =
        |style: &str| unstretched_item_sizes("height:200px", style, "width:20px;height:300px");
    let content = [20.0, 300.0, 20.0, 300.0];
    assert_eq!(sizes("display:table;max-height:50%"), content);
    assert_eq!(sizes("display:table;height:50%"), content);
    assert_eq!(sizes("display:table;height:100px"), content);
    assert_eq!(sizes("display:table;max-height:100px"), content);
    assert_eq!(sizes("display:table;align-self:stretch"), content);
    let limited = [20.0, 100.0, 20.0, 300.0];
    assert_eq!(sizes("display:block;max-height:50%"), limited);
    assert_eq!(sizes("display:block;height:100px"), limited);
}

#[test]
fn a_table_in_a_column_does_not_shrink_below_its_content() {
    let column = "height:200px;flex-direction:column";
    let tall = "width:20px;height:300px";
    for style in [
        "height:50%",
        "max-height:50%",
        "height:100px",
        "max-height:100px",
        "min-height:0",
        "height:50%;min-height:0",
        "flex:1 1 0",
    ] {
        let sizes = unstretched_item_sizes(column, &format!("display:table;{style}"), tall);
        assert_eq!(sizes, [20.0, 300.0, 20.0, 300.0], "{style}");
    }
    let block = unstretched_item_sizes(column, "display:block;height:100px", tall);
    assert_eq!(block, [20.0, 100.0, 20.0, 300.0]);
}

#[test]
fn a_table_that_is_a_flex_item_keeps_a_fixed_height_above_its_content() {
    let small = "width:20px;height:10px";
    for container in ["height:200px", "height:200px;flex-direction:column"] {
        let sizes = unstretched_item_sizes(container, "display:table;height:100px", small);
        assert_eq!(sizes, [20.0, 100.0, 20.0, 10.0], "{container}");
    }
}

#[test]
fn a_table_in_a_column_shrinks_below_its_fixed_height() {
    let column = "height:200px;flex-direction:column";
    let table = "display:table;height:400px;min-height:0";
    let sizes = unstretched_item_sizes(column, table, "width:20px;height:10px");
    assert_eq!(sizes, [20.0, 200.0, 20.0, 10.0]);
}

/// The widths of `#item`, a flex container, and of `#child`, which grows to fill it. `body` may
/// put them in `#outer`, a flex container that is 300px wide.
fn flex_item_widths(body: &str) -> [f32; 2] {
    let (doc, engine) = layout_html(&format!(
        "<!doctype html><html><head><style>body{{margin:0}} #outer{{display:flex;width:300px}}\
             #item{{display:flex}} #child{{flex:1;height:10px}}</style></head>\
             <body>{body}</body></html>"
    ));
    ["item", "child"].map(|id| rect_of(&doc, &engine, id).width)
}

#[test]
fn a_nested_flex_container_fills_the_width_that_its_row_gave_it() {
    let fixed = "flex:none;width:200px";
    for (item, sibling, expected) in [
        ("width:200px;min-width:0", fixed, [100.0, 100.0]),
        ("width:200px;min-width:0", "width:400px", [100.0, 100.0]),
        ("width:80%;min-width:0", fixed, [100.0, 100.0]),
        ("width:100px;flex-grow:1", "", [300.0, 300.0]),
        ("width:max-content;flex-grow:1", "", [300.0, 300.0]),
        ("width:0;flex:1", fixed, [100.0, 100.0]),
        ("flex:1;max-width:80px", "", [80.0, 80.0]),
        ("flex:1;max-width:50%", "", [150.0, 150.0]),
        ("width:200px;min-width:120px", fixed, [120.0, 120.0]),
        (
            "width:200px;min-width:0;padding:0 10px;box-sizing:border-box",
            fixed,
            [100.0, 80.0],
        ),
    ] {
        let widths = flex_item_widths(&format!(
            "<div id='outer'><div id='item' style='{item}'><div id='child'></div></div>\
                 <div style='{sibling}'></div></div>"
        ));
        assert_eq!(widths, expected, "{item} beside {sibling}");
    }
}

#[test]
fn a_nested_flex_container_two_levels_deep_fills_the_width_of_its_row() {
    for (item, expected) in [
        ("width:50%", [50.0, 50.0]),
        ("width:200px;min-width:0", [100.0, 100.0]),
        ("width:10px;flex-grow:1", [100.0, 100.0]),
    ] {
        let widths = flex_item_widths(&format!(
            "<div id='outer'><div style='display:flex;width:200px;min-width:0'>\
                 <div id='item' style='{item}'><div id='child'></div></div></div>\
                 <div style='flex:none;width:200px'></div></div>"
        ));
        assert_eq!(widths, expected, "{item}");
    }
}

#[test]
fn a_nested_flex_container_fills_its_own_width_in_a_column() {
    for (item, expected) in [
        ("", [300.0, 300.0]),
        ("width:200px", [200.0, 200.0]),
        ("width:50%", [150.0, 150.0]),
        ("max-width:100px", [100.0, 100.0]),
        ("max-width:50%", [150.0, 150.0]),
        ("width:200px;max-width:50%", [150.0, 150.0]),
        ("width:min-content", [200.0, 200.0]),
        ("width:max-content", [400.0, 400.0]),
    ] {
        let block = "<b style='display:inline-block;width:200px;height:10px'></b>";
        let widths = flex_item_widths(&format!(
            "<div id='outer' style='flex-direction:column'><div id='item' style='{item}'>\
                 <div id='child' style='min-width:0'>{block}{block}</div></div></div>"
        ));
        assert_eq!(widths, expected, "{item}");
    }
}

#[test]
fn a_floated_flex_container_takes_its_content_keyword_width() {
    for (width, expected) in [
        ("min-content", [200.0, 200.0]),
        ("max-content", [400.0, 400.0]),
        ("fit-content", [300.0, 300.0]),
    ] {
        let block = "<b style='display:inline-block;width:200px;height:10px'></b>";
        let widths = flex_item_widths(&format!(
            "<div style='width:300px'><div id='item' style='float:left;width:{width}'>\
                 <div id='child' style='min-width:0'>{block}{block}</div></div></div>"
        ));
        assert_eq!(widths, expected, "{width}");
    }
}

#[test]
fn a_flex_container_applies_its_width_once_in_every_kind_of_parent() {
    for parent in ["display:block", "display:grid", "position:relative"] {
        for (item, expected) in [
            ("width:50%", [150.0, 150.0]),
            ("width:200px;max-width:50%", [150.0, 150.0]),
            ("width:20px;min-width:50%", [150.0, 150.0]),
            ("width:200px;max-width:100px", [100.0, 100.0]),
        ] {
            let kinds: &[&str] = match parent {
                "display:block" => &["display:flex", "display:inline-flex", "float:left"],
                "display:grid" => &["display:flex"],
                _ => &["position:absolute", "position:absolute;left:0;right:0"],
            };
            for kind in kinds {
                let widths = flex_item_widths(&format!(
                    "<div style='width:300px;height:50px;{parent}'>\
                         <div id='item' style='{item};{kind}'><div id='child'></div></div></div>"
                ));
                assert_eq!(widths, expected, "{item} {kind} in {parent}");
            }
        }
    }
}

#[test]
fn items_of_a_nested_flex_row_that_do_not_stretch_keep_their_natural_size() {
    let natural = [610.0, 600.0, 300.0];
    let start = "height:100%;align-items:start";
    check_percentage_height(start, "display:flex", "inline", natural);
    check_nested_percentage_height("display:flex;align-items:start", "", natural);
    check_nested_percentage_height("display:flex", "align-self:start", natural);
    check_nested_percentage_height("display:flex;flex-direction:column", "", natural);
}

#[test]
fn a_natural_ratio_relates_the_content_box_sides_of_a_border_box_image() {
    for display in ["inline", "block"] {
        let style = format!("{display};box-sizing:border-box;padding:0 20px");
        check_percentage_height("height:100%", "", &style, [430.0, 420.0, 190.0]);
    }
}

#[test]
fn select_listboxes_lay_out_option_rows_and_separators() {
    let (doc, engine) = layout_html(
        r#"<!doctype html><select id="s" size="4"><option id="a">A</option>
            <hr><option id="b">B</option><option id="c">C</option></select>
            <select id="menu"><option id="hidden">A</option></select>"#,
    );
    let a = rect_of(&doc, &engine, "a");
    let b = rect_of(&doc, &engine, "b");
    let c = rect_of(&doc, &engine, "c");
    assert!(a.height > 0.0);
    assert!(b.y - a.y > c.y - b.y);
    assert!(rect_of(&doc, &engine, "s").height >= 4.0 * a.height);
    assert!(engine
        .bounding_client_rect(node_id(&doc, "hidden"))
        .is_none());
}

#[test]
fn input_button_width_follows_the_label_unless_sized_by_css() {
    let (doc, engine) = layout_html(
        r#"<!doctype html><input id="empty" type="button">
            <input id="short" type="button" value="A">
            <input id="long" type="button" value="BUTTON">
            <input id="fixed" type="button" style="width:90px" value="BUTTON">"#,
    );
    let width = |id| rect_of(&doc, &engine, id).width;
    close(width("empty"), 16.0);
    assert!(width("short") > width("empty"));
    assert!(width("long") > width("short"));
    close(width("fixed"), 90.0);
}

#[test]
fn image_input_uses_its_label_and_empty_alt_is_zero() {
    let (doc, engine) = layout_html(
        r#"<!doctype html><style>body{margin:0}input{padding:0;border:0;margin:0}</style>
            <div><input id="image" type="image"><input id="submit" type="submit">
            <input id="empty" type="image" alt="">
            <input id="alt" type="image" alt="hello"></div>"#,
    );
    let image = rect_of(&doc, &engine, "image");
    let submit = rect_of(&doc, &engine, "submit");
    // The label stands between two gaps of 8px, and makes the button at least 16px high.
    assert!((image.width - submit.width - 16.0).abs() < 1.0 / 32.0);
    close(image.height, submit.height.max(16.0));
    let empty = rect_of(&doc, &engine, "empty");
    close(empty.width, 0.0);
    close(empty.height, 0.0);
    assert!(rect_of(&doc, &engine, "alt").width > 0.0);
}

#[test]
fn select_height_does_not_follow_width_in_flex() {
    let (doc, engine) = layout_html(
            "<!doctype html><style>body{margin:0}div{width:300px;display:flex;justify-content:flex-end}</style>\
             <div><select id='narrow' style='width:100px'><option></option></select></div>\
             <div><select id='wide' style='width:200px'><option></option></select></div>",
        );
    let narrow = rect_of(&doc, &engine, "narrow");
    let wide = rect_of(&doc, &engine, "wide");
    close(narrow.width, 100.0);
    close(wide.width, 200.0);
    close(narrow.height, wide.height);
    assert!(wide.height > 0.0);
}

#[test]
fn dropdown_select_adds_the_indicator_only_with_native_appearance() {
    let (doc, engine) = layout_html(
        "<!doctype html><style>body{margin:0}select{padding:0;border:0}</style>\
             <div><select id='empty'><option></option></select></div>\
             <div><select id='plain' style='appearance:none'><option></option></select></div>\
             <div><select id='list' multiple><option></option></select></div>",
    );
    close(rect_of(&doc, &engine, "empty").width, 16.0);
    close(rect_of(&doc, &engine, "plain").width, 0.0);
    close(rect_of(&doc, &engine, "list").width, 4.0);
}

#[test]
fn replaced_inline_grid_inputs_share_a_line() {
    let (doc, engine) = layout_html(
            "<!doctype html><style>body{margin:0}</style>\
             <div><input id='a' style='display:inline-grid'><input id='b' style='display:inline-grid'></div>",
        );
    let a = rect_of(&doc, &engine, "a");
    let b = rect_of(&doc, &engine, "b");
    close(a.y, b.y);
    assert!(b.x > a.x);
}

#[test]
fn replaced_border_box_aspect_ratio_applies_to_border_box() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px'>\
             <img id='pic' style='width:100px;height:auto;border:20px solid;box-sizing:border-box;aspect-ratio:2/1'></div></body></html>",
        );
    let pic = rect_of(&doc, &engine, "pic");
    close(pic.width, 100.0);
    close(pic.height, 50.0);
}

#[test]
fn root_html_establishes_bfc_and_contains_body_margins() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 20px; width: 50px; height: 40px; }</style></head><body></body></html>",
        );
    let html = doc.query_selector(doc.root(), "html").unwrap().unwrap();
    let html_rect = engine.bounding_client_rect(html).expect("html rect");
    close(html_rect.x, 0.0);
    close(html_rect.y, 0.0);
    close(html_rect.width, 800.0);
    close(html_rect.height, 80.0);
    let body = doc.query_selector(doc.root(), "body").unwrap().unwrap();
    let body_rect = engine.bounding_client_rect(body).expect("body rect");
    close(body_rect.x, 20.0);
    close(body_rect.y, 20.0);
    close(body_rect.width, 50.0);
    close(body_rect.height, 40.0);
}

#[test]
fn rtl_container_orders_ltr_spans_left_to_right() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px;direction:rtl;font-size:10px;line-height:12px'>\
             <span id='a'>abc</span><span id='b'>def</span></div></body></html>",
    );
    let a = rect_of(&doc, &engine, "a");
    let b = rect_of(&doc, &engine, "b");
    assert!(a.x < b.x, "a={a:?} b={b:?}");
}

#[test]
fn rtl_container_reorders_inline_blocks_right_to_left() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body { margin: 0; }</style></head><body>\
             <div id='root' style='width:200px;direction:rtl'>\
             <span id='a' style='display:inline-block;width:20px;height:10px'></span>\
             <span id='b' style='display:inline-block;width:20px;height:10px'></span></div></body></html>",
        );
    let a = rect_of(&doc, &engine, "a");
    let b = rect_of(&doc, &engine, "b");
    close(a.x, 180.0);
    close(b.x, 160.0);
}

fn outside_marker_x(engine: &LayoutEngine) -> f32 {
    let (boxes, fragments) = (engine.boxes(), engine.fragments());
    let mut stack = vec![(fragments.root().expect("root fragment"), 0.0f32)];
    while let Some((id, parent_x)) = stack.pop() {
        let fragment = fragments.get(id).expect("fragment");
        let x = parent_x + fragment.border_rect.x;
        let is_marker = boxes.get(fragment.box_id).is_some_and(|node| {
            node.kind == BoxKind::Text
                && boxes.style_by_id(node.style_id).position == PositionKind::Absolute
        });
        if is_marker {
            return x;
        }
        stack.extend(fragments.children(id).map(|child| (child, x)));
    }
    panic!("no outside marker fragment");
}

#[test]
fn rtl_static_positions_stay_on_the_inline_start_side_in_an_ltr_page() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body { margin: 0; } \
             ol { direction: rtl; width: 300px; margin: 0; padding: 0 40px 0 10px; \
             list-style-type: 'foo'; }</style></head><body>\
             <div style='direction:rtl;width:200px;padding:0 15px 0 5px'>\
             <div id='abs' style='position:absolute;width:30px;height:10px'></div></div>\
             <ol><li>item</li></ol></body></html>",
    );
    let abs = rect_of(&doc, &engine, "abs");
    close(abs.x, 175.0);
    close(outside_marker_x(&engine), 310.0);
}

const DIRECTION_MIXES: [(&str, &str); 4] = [
    ("ltr", "ltr"),
    ("ltr", "rtl"),
    ("rtl", "ltr"),
    ("rtl", "rtl"),
];

fn float_page(dir: &str, content: &str) -> (Document, LayoutEngine) {
    layout_html(&format!(
        "<!doctype html><html><head><style>body,p{{margin:0}} i{{float:left}} \
             #left{{width:80px;height:40px}} #right{{float:right;width:60px;height:30px}} \
             b{{display:inline-block;width:20px;height:10px}}</style></head><body>\
             <div dir='{dir}' style='width:300px;font:16px/20px serif'>{content}</div></body>"
    ))
}

#[test]
fn lines_beside_floats_fit_the_physical_gap_in_every_direction_mix() {
    let floats = "<i id='left'></i><i id='right'></i>";
    for (dir, content, x) in [
        ("ltr", "<p dir='ltr'><b id='t'></b></p>", 80.0),
        ("rtl", "<p dir='rtl'><b id='t'></b></p>", 220.0),
        ("ltr", "<p dir='rtl'><b id='t'></b></p>", 220.0),
        ("rtl", "<p dir='ltr'><b id='t'></b></p>", 80.0),
        (
            "ltr",
            "<p dir='rtl' style='width:200px;margin-left:50px'><b id='t'></b></p>",
            220.0,
        ),
        (
            "ltr",
            "<div dir='rtl' style=padding-left:10px><p dir='ltr'><b id='t'></b></p></div>",
            80.0,
        ),
        (
            "rtl",
            "<div dir='ltr' style=padding-right:10px><p dir='rtl'><b id='t'></b></p></div>",
            220.0,
        ),
    ] {
        let (doc, engine) = float_page(dir, &format!("{floats}{content}"));
        close(rect_of(&doc, &engine, "left").x, 0.0);
        close(rect_of(&doc, &engine, "right").x, 240.0);
        close(rect_of(&doc, &engine, "t").x, x);
    }
}

#[test]
fn clear_inside_an_opposite_direction_block_stays_physical() {
    for (dir, inner) in [("ltr", "rtl"), ("rtl", "ltr")] {
        for (side, y) in [("left", 40.0), ("right", 30.0)] {
            let content = format!(
                "<i id='left'></i><i id='right'></i><section dir='{inner}'>\
                     <p id='t' style='clear:{side}'><b></b></p></section>"
            );
            let (doc, engine) = float_page(dir, &content);
            close(rect_of(&doc, &engine, "t").y, y);
        }
    }
}

#[test]
fn a_float_added_by_an_opposite_direction_block_narrows_later_lines() {
    for (dir, inner) in [("ltr", "rtl"), ("rtl", "ltr")] {
        let content = format!(
            "<section dir='{inner}'><i id='left'></i><p></p></section>\
                 <p dir='ltr'><b id='t'></b></p>"
        );
        let (doc, engine) = float_page(dir, &content);
        close(rect_of(&doc, &engine, "left").x, 0.0);
        close(rect_of(&doc, &engine, "t").x, 80.0);
    }
}

#[test]
fn a_later_margin_moves_floats_of_an_opposite_direction_block() {
    for (dir, inner) in DIRECTION_MIXES {
        let content = format!(
            "<section dir='{inner}'><i id='left'></i><i id='right'></i>\
                 <p style='margin-top:20px'><b></b></p><p dir='ltr'><b id='t'></b></p></section>"
        );
        let (doc, engine) = float_page(dir, &content);
        let left = rect_of(&doc, &engine, "left");
        let right = rect_of(&doc, &engine, "right");
        close(left.x, 0.0);
        close(left.y, 20.0);
        close(right.x, 240.0);
        close(right.y, 20.0);
        close(rect_of(&doc, &engine, "t").x, 80.0);
    }
}

#[test]
fn clearing_an_open_float_keeps_it_in_place_in_every_direction_mix() {
    for (dir, inner) in DIRECTION_MIXES {
        for (side, float_y, cleared_y) in [("left", 0.0, 40.0), ("right", 20.0, 20.0)] {
            let content = format!(
                "<section dir='{inner}'><i id='left'></i>\
                     <p id='t' style='clear:{side};margin-top:20px'><b></b></p></section>"
            );
            let (doc, engine) = float_page(dir, &content);
            close(rect_of(&doc, &engine, "left").y, float_y);
            close(rect_of(&doc, &engine, "t").y, cleared_y);
        }
    }
}

#[test]
fn an_opposite_direction_block_wider_than_its_context_keeps_its_full_width() {
    let (doc, engine) = float_page(
        "ltr",
        "<div style='overflow:hidden'><section dir='rtl' style='width:400px'>\
             <i id='right'></i><p><b id='t'></b></p></section></div>",
    );
    close(rect_of(&doc, &engine, "right").x, 340.0);
    close(rect_of(&doc, &engine, "t").x, 320.0);
}

#[test]
fn floats_in_an_rtl_page_keep_their_physical_sides() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0;direction:rtl} \
             i{float:left;width:50px;height:40px} #right{float:right}</style></head><body>\
             <i id='left'></i><i id='right'></i><div style='clear:both;width:200px'>\
             <i id='inner'></i><div id='bfc' style='overflow:hidden;height:10px'></div></div>\
             </body></html>",
    );
    close(rect_of(&doc, &engine, "left").x, 0.0);
    close(rect_of(&doc, &engine, "right").x, 750.0);
    close(rect_of(&doc, &engine, "inner").x, 600.0);
    let bfc = rect_of(&doc, &engine, "bfc");
    close(bfc.x, 650.0);
    close(bfc.width, 150.0);
}

fn tall_paragraph_html() -> String {
    let mut html = String::from(
            "<!doctype html><html><head><style>body{margin:0} p{margin:0;height:20px}</style></head><body>",
        );
    for i in 0..500 {
        html.push_str(&format!("<p id='p{i}'>para {i}</p>"));
    }
    html.push_str("</body></html>");
    html
}

#[test]
fn engine_inline_keep_extent_pins_and_reshapes_offscreen_text() {
    let html = tall_paragraph_html();
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    engine.set_inline_keep_extent(Some((8000.0, 8100.0)));
    assert_eq!(engine.inline_keep_extent(), Some((8000.0, 8100.0)));
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let frag_for = |eng: &LayoutEngine, node: NodeId| {
        *eng.fragments()
            .fragments_for_node(node)
            .first()
            .expect("fragment")
    };
    let p400 = node_id(&doc, "p400");
    let p100 = node_id(&doc, "p100");
    let p499 = node_id(&doc, "p499");
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p400))
            .expect("p400")
            .payload(),
        FragmentPayload::LineRange { .. }
    ));
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p100))
            .expect("p100")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p499))
            .expect("p499")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));

    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let p400 = node_id(&doc, "p400");
    let frag_for = |eng: &LayoutEngine, node: NodeId| {
        *eng.fragments()
            .fragments_for_node(node)
            .first()
            .expect("fragment")
    };
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p400))
            .expect("p400")
            .payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    engine.set_inline_keep_extent(Some((8000.0, 8100.0)));
    assert!(engine.ensure_visible_inline_shaped(&doc, &mut text) > 0);
    assert!(matches!(
        engine
            .fragments()
            .get(frag_for(&engine, p400))
            .expect("p400")
            .payload(),
        FragmentPayload::LineRange { .. }
    ));
}

#[test]
fn engine_inline_eviction_disabled_keeps_all_inline_text() {
    let html = tall_paragraph_html();
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    engine.set_inline_eviction_enabled(false);
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    for id in ["p0", "p400", "p499"] {
        let node = node_id(&doc, id);
        let frag = *engine
            .fragments()
            .fragments_for_node(node)
            .first()
            .expect("fragment");
        assert!(matches!(
            engine.fragments().get(frag).expect("frag").payload(),
            FragmentPayload::LineRange { .. }
        ));
    }
}

#[test]
fn engine_page_scroll_and_query_wrappers() {
    let (doc, mut engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='box' style='width:100px;height:50px;padding:5px;border:2px solid'>hi</div></body></html>",
        );
    let box_node = node_id(&doc, "box");
    let point = crate::geometry::PhysicalPoint { x: 10.0, y: 10.0 };
    assert!(engine.hit_test(point).is_some());
    assert!(!engine.hit_test_stack(point).is_empty());
    assert!(engine.caret_from_point(&doc, point).is_some());
    let rects = engine.client_rects(box_node);
    assert!(!rects.is_empty());
    assert!(engine.offset_metrics(box_node).is_some());
    assert!(engine.scroll_metrics(box_node).is_some());
    let before = rects[0];
    engine.set_page_scroll(0.0, 10.0);
    let root = engine.fragments().root().expect("root");
    assert_eq!(
        engine.scroll().get(root),
        crate::geometry::PhysicalPoint { x: 0.0, y: 10.0 }
    );
    let after = engine.client_rects(box_node);
    close(after[0].y, before.y - 10.0);
}

#[test]
fn pseudo_element_hits_target_their_originating_element() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body { margin: 0; }\
             .card { position: relative; width: 100px; height: 100px; }\
             #contents { display: contents; }\
             .card a::after { content: ''; position: absolute; inset: 0; }\
             #outside { margin-left: 150px; }\
             </style></head><body>\
             <div id='first' class='card'><a id='contents' href='#'></a></div>\
             <div id='second' class='card'><a id='outside' href='#'>x</a></div>\
             </body></html>",
    );
    for (y, card, link) in [(50.0, "first", "contents"), (150.0, "second", "outside")] {
        let point = crate::geometry::PhysicalPoint { x: 50.0, y };
        let hits: Vec<_> = engine
            .hit_test_stack(point)
            .into_iter()
            .filter_map(|hit| hit.node_id)
            .collect();
        assert_eq!(
            hits.first(),
            Some(&node_id(&doc, link)),
            "{card}: hits={hits:?}"
        );
        assert!(hits.contains(&node_id(&doc, card)), "{card}: hits={hits:?}");
        let top = engine.hit_test(point).and_then(|hit| hit.node_id);
        assert_eq!(top, Some(node_id(&doc, link)), "{card}");
    }
}

#[test]
fn inline_pseudo_boxes_decorate_without_becoming_element_geometry() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body,p{margin:0} a{padding:0 5px}\
             a::before{content:'x';padding:0 20px}</style></head><body>\
             <p id='p'>1 <a id='a'>2</a></p></body></html>",
    );
    let fragments = engine.fragments();
    let paragraph = fragments.fragments_for_node(node_id(&doc, "p"))[0];
    let paragraph = fragments.get(paragraph).expect("paragraph");
    let mut elements = Vec::new();
    let mut pseudos = Vec::new();
    for item in fragments.line_items(&fragments.lines_for(paragraph)[0]) {
        if let crate::fragment::LineItem::InlineBoxDecoration {
            node_id,
            generated_by,
            rect,
            ..
        } = item
        {
            match node_id {
                Some(node) => elements.push((*node, *rect)),
                None => pseudos.push((generated_by.expect("pseudo box"), *rect)),
            }
        }
    }
    let link = node_id(&doc, "a");
    assert_eq!(elements.len(), 1, "elements={elements:?}");
    assert_eq!(elements[0].0, link);
    assert_eq!(pseudos.len(), 1, "pseudos={pseudos:?}");
    let (id, rect) = pseudos[0];
    let source = engine.boxes().pseudo_box(id).expect("pseudo source");
    assert_eq!(source.origin, link);
    assert!(rect.width >= 40.0, "padding widens the box: {rect:?}");
    let outer = elements[0].1;
    assert!(rect.x >= outer.x + 5.0 && rect.x + rect.width < outer.x + outer.width);
    assert_eq!(engine.client_rects(link).len(), 1);
    let point = crate::geometry::PhysicalPoint {
        x: rect.x + 1.0,
        y: rect.y + 1.0,
    };
    let hit = engine.hit_test(point).and_then(|hit| hit.node_id);
    assert_eq!(hit, Some(link));
}

#[test]
fn many_auto_sections_settle_in_two_passes_and_keep_their_boxes() {
    let mut html =
        String::from("<!doctype html><html><head><style>body{margin:0}</style></head><body>");
    for _ in 0..5000 {
        html.push_str(
            "<section style='content-visibility:auto'><div style='height:100px'></div></section>",
        );
    }
    html.push_str("</body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    crate::box_builder::TREE_BUILDS.with(|count| count.set(0));
    engine.layout_document_incremental(&mut doc, &mut text);
    let settled = crate::box_builder::TREE_BUILDS.with(|count| count.get());
    assert!(
        settled <= 2,
        "5000 auto sections built boxes {settled} times"
    );
    assert!(
        engine.boxes().auto_skipped().len() > 4000,
        "most far sections skip their contents"
    );
    assert!(!engine.recheck_auto_visibility());
    assert!(!engine.set_page_scroll(0.0, 10.0));
    assert_eq!(
        crate::box_builder::TREE_BUILDS.with(|count| count.get()),
        settled,
        "no state change rebuilds the boxes"
    );
}

#[test]
fn removing_a_middle_list_item_matches_a_fresh_layout() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <ol id='list'><li id='a'>1</li><li id='b'>2</li><li id='c'>3</li></ol></body></html>",
    );
    let b = node_id(&doc, "b");
    doc.remove_node(b);
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_items_match_fresh(&doc, &engine, &["a", "c"]);
    let mut fresh = LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut TextContext::new());
    for id in ["a", "c"] {
        let node = node_id(&doc, id);
        assert_eq!(
            outside_marker_rect(&engine, node),
            outside_marker_rect(&fresh, node),
            "marker in {id}"
        );
    }
    assert!(engine.fragments().fragments_for_node(b).is_empty());
}

#[test]
fn a_panicking_pass_resets_the_engine() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='x'>hello</div></body></html>",
    );
    crate::PANIC_IN_PASS.with(|flag| flag.set(true));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
    }));
    assert!(panicked.is_err(), "the hook panics inside the pass");
    assert!(!engine.has_laid_out);
    assert!(engine.boxes.root().is_none());
    assert!(engine.fragments.root().is_none());
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert!(engine.has_laid_out);
    assert!(engine.boxes.root().is_some());
    assert!(engine.fragments.root().is_some());
}

#[test]
fn a_hidden_scroller_keeps_its_offset_without_a_box_after_a_panic() {
    let (mut doc, mut text, mut engine) = incremental_layout(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='sc' style='overflow:auto;height:20px'><div style='height:200px'></div></div>\
             </body></html>",
    );
    let sc = node_id(&doc, "sc");
    let frag = *engine
        .fragments()
        .fragments_for_node(sc)
        .first()
        .expect("scrolled fragment");
    engine
        .scroll_mut()
        .set(frag, crate::geometry::PhysicalPoint { x: 0.0, y: 10.0 });
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert!(
        engine.scroll_by_node.contains_key(&sc),
        "scroll entry kept by node"
    );
    assert!(doc.set_attr(
        sc,
        style_attr(),
        wave_dom::element::NamespaceId::None,
        None,
        "display:none"
    ));
    doc.resolve_styles();
    crate::PANIC_IN_PASS.with(|flag| flag.set(true));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
    }));
    assert!(panicked.is_err(), "the hook panics inside the pass");
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let stand_in = engine.fragments().fragments_for_node(sc)[0];
    let fragment = engine.fragments().get(stand_in).expect("stand-in");
    assert!(
        engine.boxes.get(fragment.box_id).is_none(),
        "a stand-in has no box"
    );
    assert_eq!(engine.scroll().get(stand_in).y, 10.0);
}
