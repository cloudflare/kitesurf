use super::*;
use crate::fragment::{Fragment, FragmentInit, FragmentPayload, FragmentTree, StickyConstraint};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::query::{absolute_border_rect, bounding_client_rect, mat_apply, ScrollState};
use crate::{BoxId, FragmentId, LayoutEngine};
use wave_dom::{Document, NodeId};
use wave_text::bidi_segment::{grapheme_boundaries, utf8_to_utf16_offset};
use wave_text::TextContext;

fn node(index: u32) -> NodeId {
    NodeId::from_index(index).expect("node id")
}

fn fragment(node_index: Option<u32>, border_rect: PhysicalRect) -> FragmentInit {
    FragmentInit::new(
        BoxId::from_index(0).expect("box id"),
        node_index.map(node),
        border_rect,
    )
}

fn add(tree: &mut FragmentTree, node_index: Option<u32>, r: PhysicalRect) -> FragmentId {
    tree.alloc_fragment(fragment(node_index, r))
}

fn edit(tree: &mut FragmentTree, id: FragmentId) -> &mut Fragment {
    tree.get_mut(id).expect("fragment")
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

fn point(x: f32, y: f32) -> PhysicalPoint {
    PhysicalPoint { x, y }
}

fn close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-2,
        "expected {expected}, got {actual}"
    );
}

fn layout_html(html: &str) -> (Document, LayoutEngine) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut text);
    (doc, engine)
}

fn query_node(doc: &Document, id: &str) -> NodeId {
    doc.query_selector(doc.root(), &format!("#{id}"))
        .expect("selector")
        .expect("node")
}

fn first_text_child(doc: &Document, parent: NodeId) -> NodeId {
    doc.links(parent)
        .and_then(|links| links.first_child())
        .expect("text child")
}

#[test]
fn hit_test_stack_returns_all_hits_topmost_first() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
    let flow_a = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
    let positive = add(&mut tree, Some(2), rect(0.0, 0.0, 10.0, 10.0));
    edit(&mut tree, positive).set_positioned(true);
    edit(&mut tree, positive).set_stacking_context(true);
    tree.set_z_index(positive, Some(5));
    let flow_b = add(&mut tree, Some(3), rect(0.0, 0.0, 70.0, 70.0));
    let negative = add(&mut tree, Some(4), rect(0.0, 0.0, 90.0, 90.0));
    edit(&mut tree, negative).set_stacking_context(true);
    tree.set_z_index(negative, Some(-1));
    let positioned = add(&mut tree, Some(5), rect(0.0, 0.0, 60.0, 60.0));
    edit(&mut tree, positioned).set_positioned(true);
    for child in [flow_a, positive, flow_b, negative, positioned] {
        tree.append_child(root, child);
    }
    tree.set_root(root);
    let scroll = ScrollState::default();
    let hits: Vec<_> = hit_candidates(&tree, None, point(5.0, 5.0), &scroll).collect();
    let nodes: Vec<_> = hits.iter().map(|hit| hit.node_id).collect();
    assert_eq!(
        nodes,
        vec![
            Some(node(2)),
            Some(node(5)),
            Some(node(3)),
            Some(node(1)),
            Some(node(4)),
            Some(node(0)),
        ]
    );
    let partial: Vec<_> = hit_candidates(&tree, None, point(65.0, 65.0), &scroll).collect();
    let partial_nodes: Vec<_> = partial.iter().map(|hit| hit.node_id).collect();
    assert_eq!(
        partial_nodes,
        vec![Some(node(3)), Some(node(1)), Some(node(4)), Some(node(0))]
    );
}

#[test]
fn hit_test_stack_skips_hidden_and_pointer_none_fragments() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
    let hidden = add(&mut tree, Some(1), rect(0.0, 0.0, 50.0, 50.0));
    edit(&mut tree, hidden).set_visibility_hidden(true);
    let none = add(&mut tree, Some(2), rect(0.0, 0.0, 50.0, 50.0));
    edit(&mut tree, none).set_pointer_events_none(true);
    let visible = add(&mut tree, Some(3), rect(0.0, 0.0, 50.0, 50.0));
    for child in [hidden, none, visible] {
        tree.append_child(root, child);
    }
    tree.set_root(root);
    let scroll = ScrollState::default();
    let hits: Vec<_> = hit_candidates(&tree, None, point(10.0, 10.0), &scroll).collect();
    let nodes: Vec<_> = hits.iter().map(|hit| hit.node_id).collect();
    assert_eq!(nodes, vec![Some(node(3)), Some(node(0))]);
}

#[test]
fn text_node_rect_unions_text_runs_and_scrolls() {
    let (doc, mut engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:300px'>hello world</div></body></html>",
    );
    let div = doc
        .query_selector(doc.root(), "div")
        .expect("selector")
        .expect("div");
    let text = first_text_child(&doc, div);
    let bounds = text_node_rect(engine.fragments(), text, engine.scroll()).expect("text node rect");
    let client =
        bounding_client_rect(engine.fragments(), text, engine.scroll()).expect("client rect");
    close(bounds.x, client.x);
    close(bounds.y, client.y);
    close(bounds.width, client.width);
    close(bounds.height, client.height);
    assert!(bounds.width > 0.0 && bounds.height > 0.0);
    let root = engine.fragments().root().expect("root");
    engine.scroll_mut().set(root, point(0.0, 10.0));
    let scrolled =
        text_node_rect(engine.fragments(), text, engine.scroll()).expect("scrolled text rect");
    close(scrolled.y, bounds.y - 10.0);
}

#[test]
fn inline_line_rects_cover_span_and_descendant_text() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:300px'><span id='sp'>hello span</span></div></body></html>",
    );
    let span = query_node(&doc, "sp");
    let rects = inline_line_rects(engine.fragments(), span, engine.scroll());
    assert_eq!(rects.len(), 1);
    assert!(rects[0].width > 0.0 && rects[0].height > 0.0);
    let bounds =
        bounding_client_rect(engine.fragments(), span, engine.scroll()).expect("span bounds");
    close(rects[0].x, bounds.x);
    close(rects[0].width, bounds.width);
}

#[test]
fn caret_from_point_maps_x_to_utf16_offset() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='root' style='width:300px'>hello world</div></body></html>",
    );
    let root = query_node(&doc, "root");
    let text = first_text_child(&doc, root);
    let bounds = text_node_rect(engine.fragments(), text, engine.scroll()).expect("text rect");
    let middle_row = bounds.y + bounds.height * 0.5;
    let left = engine.caret_from_point(&doc, point(bounds.x + 0.1, middle_row));
    assert_eq!(left, Some((text, 0)));
    let right = point(bounds.x + bounds.width - 0.1, middle_row);
    let right = engine.caret_from_point(&doc, right);
    assert_eq!(right, Some((text, 11)));
    let middle = point(bounds.x + bounds.width * 0.5, middle_row);
    let middle = engine.caret_from_point(&doc, middle);
    let middle = middle.expect("middle caret");
    assert_eq!(middle.0, text);
    assert!(middle.1 > 0 && middle.1 < 11, "offset={}", middle.1);

    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='root' style='width:300px'>a😀b</div></body></html>",
    );
    let root = query_node(&doc, "root");
    let text = first_text_child(&doc, root);
    let bounds = text_node_rect(engine.fragments(), text, engine.scroll()).expect("text rect");
    let end = point(
        bounds.x + bounds.width - 0.1,
        bounds.y + bounds.height * 0.5,
    );
    let end = engine.caret_from_point(&doc, end);
    assert_eq!(end, Some((text, 4)));
}

#[test]
fn zero_width_characters_keep_ranges_and_carets_in_order() {
    let ltr = "a\u{301}b\u{6f22}\u{200b}\u{5b57}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}z";
    let rtl = "\u{5d0}\u{5b8}\u{5d1}\u{5d2}";
    for (source, direction, width) in [(ltr, "ltr", 48.0), (rtl, "rtl", 18.0)] {
        let (doc, engine) = layout_html(&format!(
            "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>\
                 <div id='root' style='width:300px;font-size:10px;direction:{direction}'>\
                 {source}</div></body></html>"
        ));
        let text = first_text_child(&doc, query_node(&doc, "root"));
        let (tree, scroll) = (engine.fragments(), engine.scroll());
        let bounds = text_node_rect(tree, text, scroll).expect("text rect");
        close(bounds.width, width);

        let is_rtl = direction == "rtl";
        let mut pen = 0.0;
        for (start, ch) in source.char_indices() {
            let end = start + ch.len_utf8();
            let offsets = [start, end].map(|byte| utf8_to_utf16_offset(source, byte));
            let offsets = offsets[0]..offsets[1];
            let range = engine.text_rects(&doc, &TextContext::new(), text, offsets)[0];
            let near = if is_rtl {
                bounds.x + bounds.width - range.x - range.width
            } else {
                range.x - bounds.x
            };
            close(near, pen);
            pen += range.width;
        }
        close(pen, width);

        let stops: Vec<usize> = grapheme_boundaries(source)
            .into_iter()
            .map(|boundary| utf8_to_utf16_offset(source, boundary as usize))
            .collect();
        let carets: Vec<usize> = (0..width as usize)
            .map(|step| {
                let along = step as f32 + 0.5;
                let x = if is_rtl { width - along } else { along };
                let at = point(bounds.x + x, bounds.y + bounds.height * 0.5);
                engine.caret_from_point(&doc, at).expect("caret").1
            })
            .collect();
        assert!(carets.is_sorted(), "{direction} {carets:?}");
        assert!(
            carets.iter().all(|caret| stops.contains(caret)),
            "{direction} {carets:?} {stops:?}"
        );
        assert!(carets.contains(&stops[1]), "{direction} {carets:?}");
        assert_eq!(carets.first(), stops.first(), "{direction}");
        assert_eq!(carets.last(), stops.last(), "{direction}");
    }
}

#[test]
fn resize_observer_boxes_reads_fragment_edges() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='box' style='width:100px;height:80px;padding:10px;border:5px solid;\
             box-sizing:border-box;transform:translateX(50px)'></div></body></html>",
    );
    let box_node = query_node(&doc, "box");
    let boxes = resize_observer_boxes(engine.fragments(), box_node).expect("boxes");
    assert_eq!(boxes, [70.0, 50.0, 100.0, 80.0]);
}

#[test]
fn composed_transform_and_doc_position_compose_ancestors() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='outer' style='position:absolute;left:20px;top:30px;transform:translateX(10px)'>\
             <div id='inner' style='width:50px;height:40px;transform:translateY(5px)'></div></div></body></html>",
        );
    let inner = query_node(&doc, "inner");
    let frag_id = *engine
        .fragments()
        .fragments_for_node(inner)
        .first()
        .expect("inner fragment");
    let matrix = composed_transform(engine.fragments(), frag_id);
    let (x, y) = mat_apply(matrix, 0.0, 0.0);
    close(x, 30.0);
    close(y, 35.0);
    assert_eq!(
        doc_position(engine.fragments(), frag_id),
        Some(point(30.0, 35.0))
    );
}

#[test]
fn sticky_nodes_shift_and_resolved_insets() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
    let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
    edit(&mut tree, scroller).set_clips_overflow(true);
    let index = tree.push_sticky(StickyConstraint {
        top: Some(10.0),
        right: Some(5.0),
        bottom: Some(20.0),
        left: Some(15.0),
        containing_block: rect(0.0, 0.0, 300.0, 200.0),
        scroll_container_fragment: Some(scroller),
        ..Default::default()
    });
    let sticky = add(&mut tree, Some(2), rect(0.0, 50.0, 100.0, 40.0));
    edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(index));
    tree.append_child(root, scroller);
    tree.append_child(scroller, sticky);
    tree.set_root(root);
    let mut scroll = ScrollState::default();
    scroll.set(scroller, point(0.0, 100.0));
    assert_eq!(sticky_nodes(&tree), vec![(sticky, Some(node(2)))]);
    assert_eq!(
        sticky_shift_for_node(&tree, node(2), &scroll),
        point(15.0, 60.0)
    );
    assert_eq!(
        sticky_shift_for_node(&tree, node(0), &scroll),
        point(0.0, 0.0)
    );
    assert_eq!(
        sticky_resolved_insets(&tree, node(2)),
        Some([Some(10.0), Some(5.0), Some(20.0), Some(15.0)])
    );
    assert_eq!(sticky_resolved_insets(&tree, node(0)), None);
    assert_eq!(
        absolute_border_rect(&tree, sticky, &scroll),
        Some(rect(15.0, 10.0, 100.0, 40.0))
    );
}

#[test]
fn node_y_ranges_report_unscrolled_fragment_rows() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
    let child = add(&mut tree, Some(1), rect(0.0, 50.0, 100.0, 20.0));
    tree.append_child(root, child);
    tree.set_root(root);
    let ranges = node_y_ranges(&tree);
    assert_eq!(ranges, vec![(node(0), 0.0, 100.0), (node(1), 50.0, 70.0)]);
}

#[test]
fn inline_block_hit_skips_pointer_events_none_visibility_hidden_and_transforms() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='p' style='width:200px;height:60px'>\
             <span id='none' style='display:inline-block;width:20px;height:20px;pointer-events:none'></span>\
             <span id='hidden' style='display:inline-block;width:20px;height:20px;visibility:hidden'></span>\
             <span id='auto' style='display:inline-block;width:20px;height:20px'></span>\
             <span id='moved' style='display:inline-block;width:20px;height:20px;transform:translateX(100px)'></span>\
             </div></body></html>",
        );
    let p = query_node(&doc, "p");
    let auto = query_node(&doc, "auto");
    let moved = query_node(&doc, "moved");
    let hit = |x: f32, y: f32| {
        crate::query::hit_test(engine.fragments(), point(x, y), engine.scroll())
            .and_then(|hit| hit.node_id)
    };
    // The pointer-events:none and visibility:hidden inline blocks fall through to the div.
    assert_eq!(hit(5.0, 5.0), Some(p));
    assert_eq!(hit(25.0, 5.0), Some(p));
    // Negative control: an inline block that takes pointer events still wins the hit.
    assert_eq!(hit(45.0, 5.0), Some(auto));
    // A transformed inline block is hit at its translated place, through its own fragment.
    assert_eq!(hit(170.0, 5.0), Some(moved));
    assert_eq!(hit(65.0, 5.0), Some(p));
}

#[test]
fn fixed_containing_block_properties_clip_fixed_children() {
    let containing = [
        "transform:translateX(0px)",
        "translate:0px",
        "rotate:0deg",
        "scale:1",
        "perspective:400px",
        "filter:brightness(1)",
        "backdrop-filter:blur(0px)",
        "contain:layout",
        "contain:paint",
        "will-change:transform",
        "will-change:filter",
        "will-change:perspective",
    ];
    let hits = |prop: &str, x: f32, y: f32| {
        let html = format!(
            "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>\
             <div id='a' style='position:absolute;left:0;top:0;width:100px;height:100px;overflow:hidden;{prop}'>\
             <div id='c' style='position:fixed;left:60px;top:20px;width:80px;height:60px'></div></div></body></html>"
        );
        let (doc, engine) = layout_html(&html);
        let c = query_node(&doc, "c");
        engine.hit_test(point(x, y)).and_then(|h| h.node_id) == Some(c)
    };
    for prop in containing {
        assert!(hits(prop, 80.0, 50.0), "{prop}: inside the clip");
        assert!(!hits(prop, 130.0, 50.0), "{prop}: outside the clip");
    }
    for prop in ["", "will-change:opacity"] {
        assert!(
            hits(prop, 130.0, 50.0),
            "{prop}: fixed child escapes the clip"
        );
    }
}

fn perspective_hit(html: &str, id: &str, x: f32, y: f32) -> bool {
    let (doc, engine) = layout_html(html);
    let target = query_node(&doc, id);
    engine.hit_test(point(x, y)).and_then(|h| h.node_id) == Some(target)
}

#[test]
fn perspective_transform_maps_hit_points_like_chrome() {
    let html = "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
        <div id='p' style='position:absolute;left:0;top:0;width:400px;height:200px'>\
        <div id='c' style='position:absolute;left:100px;top:50px;width:200px;height:100px;\
        transform:perspective(400px) rotateY(60deg)'></div></div></body></html>";
    for (x, y) in [
        (136.0, 100.0),
        (241.0, 100.0),
        (200.0, 50.0),
        (200.0, 149.0),
    ] {
        assert!(perspective_hit(html, "c", x, y), "({x},{y}) should hit #c");
    }
    for (x, y) in [
        (135.0, 100.0),
        (242.0, 100.0),
        (200.0, 49.0),
        (200.0, 150.0),
    ] {
        assert!(
            !perspective_hit(html, "c", x, y),
            "({x},{y}) should miss #c"
        );
    }
}

#[test]
fn hit_points_test_a_whole_viewport_pixel() {
    let untransformed = "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
        <div id='c' style='position:absolute;left:10.4px;top:20.6px;width:100px;height:100px'></div></body></html>";
    let scaled = "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
        <div id='c' style='position:absolute;left:100px;top:100px;width:100px;height:100px;\
        transform-origin:0 0;transform:scale(2)'></div></body></html>";
    let cases = [
        (
            untransformed,
            [
                (9.5, 60.0, true),
                (110.3, 60.0, true),
                (50.0, 19.7, true),
                (50.0, 120.5, true),
                (9.0, 60.0, false),
                (110.4, 60.0, false),
                (50.0, 19.6, false),
                (50.0, 120.6, false),
            ],
        ),
        (
            scaled,
            [
                (99.5, 150.0, true),
                (299.5, 150.0, true),
                (150.0, 99.5, true),
                (150.0, 299.5, true),
                (99.0, 150.0, false),
                (300.0, 150.0, false),
                (150.0, 99.0, false),
                (150.0, 300.0, false),
            ],
        ),
    ];
    for (html, points) in cases {
        let (doc, engine) = layout_html(html);
        let c = query_node(&doc, "c");
        for (x, y, expected) in points {
            let hit = engine.hit_test(point(x, y)).and_then(|h| h.node_id) == Some(c);
            assert_eq!(hit, expected, "({x},{y}) hit");
        }
    }
}

#[test]
fn rotate_y_without_perspective_flattens_hit_points() {
    let html = "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
        <div id='p' style='position:absolute;left:0;top:0;width:400px;height:200px'>\
        <div id='c' style='position:absolute;left:100px;top:50px;width:200px;height:100px;\
        transform:rotateY(60deg)'></div></div></body></html>";
    assert!(perspective_hit(html, "c", 150.0, 100.0));
    assert!(perspective_hit(html, "c", 249.0, 100.0));
    assert!(!perspective_hit(html, "c", 149.0, 100.0));
    assert!(!perspective_hit(html, "c", 250.0, 100.0));
}
