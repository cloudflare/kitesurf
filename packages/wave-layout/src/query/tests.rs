use super::*;
use crate::fragment::{
    Fragment, FragmentInit, FragmentPayload, FragmentTree, LineBox, StickyConstraint,
};
use crate::style_extract::LengthPctAuto;
use crate::geometry::{PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::{BoxId, FragmentId};
use wave_dom::NodeId;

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

#[test]
fn absolute_rect_sums_parents_and_subtracts_clipped_scroll() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
    let scroller = add(&mut tree, Some(1), rect(10.0, 20.0, 300.0, 200.0));
    edit(&mut tree, scroller).set_clips_overflow(true);
    let child = add(&mut tree, Some(2), rect(5.0, 7.0, 50.0, 40.0));
    tree.append_child(root, scroller);
    tree.append_child(scroller, child);
    tree.set_root(root);
    let mut scroll = ScrollState::default();
    scroll.set(scroller, point(15.0, 30.0));
    let abs = |id| absolute_border_rect(&tree, id, &scroll);
    assert_eq!(abs(scroller), Some(rect(10.0, 20.0, 300.0, 200.0)));
    assert_eq!(abs(child), Some(rect(0.0, -3.0, 50.0, 40.0)));
}

#[test]
fn viewport_walk_adds_plain_offsets_until_a_transform() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(10.0, 20.0, 500.0, 500.0));
    let mid = add(&mut tree, Some(1), rect(5.0, 7.0, 200.0, 200.0));
    let child = add(&mut tree, Some(2), rect(3.0, 4.0, 10.0, 10.0));
    tree.append_child(root, mid);
    tree.append_child(mid, child);
    tree.set_root(root);
    let mut scroll = ScrollState::default();
    scroll.set(root, point(2.0, 3.0));
    assert_eq!(
        fragment_to_viewport(&tree, child, Some(&scroll)),
        Some([1.0, 0.0, 0.0, 1.0, 16.0, 28.0])
    );
    tree.set_transform(mid, Some([1.0, 0.0, 0.0, 1.0, 100.0, 0.0]), [0.0, 0.0]);
    assert_eq!(
        fragment_to_viewport(&tree, child, Some(&scroll)),
        Some([1.0, 0.0, 0.0, 1.0, 116.0, 28.0])
    );
    assert_eq!(
        origin(&tree, child, Some(&scroll)),
        Some(point(116.0, 28.0))
    );
}

#[test]
fn perspective_identity_keeps_the_affine_rect() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
    let child = add(&mut tree, Some(1), rect(10.0, 20.0, 30.0, 40.0));
    tree.append_child(root, child);
    tree.set_root(root);
    let scroll = ScrollState::default();
    let affine = absolute_border_rect(&tree, child, &scroll);
    tree.set_perspective_transform(
        root,
        Some([
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ]),
        [0.0, 0.0],
    );
    assert_eq!(absolute_border_rect(&tree, child, &scroll), affine);
}

#[test]
fn sticky_offset_pins_and_clamps_to_containing_block() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
    let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
    edit(&mut tree, scroller).set_clips_overflow(true);
    let index = tree.push_sticky(StickyConstraint {
        top: Some(10.0),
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
    let offset = |s: &ScrollState| compute_sticky_offset(&tree, sticky, s);
    let abs = |s: &ScrollState| absolute_border_rect(&tree, sticky, s);
    assert_eq!(offset(&scroll), point(0.0, 0.0));
    scroll.set(scroller, point(0.0, 100.0));
    assert_eq!(offset(&scroll), point(0.0, 60.0));
    assert_eq!(abs(&scroll), Some(rect(0.0, 10.0, 100.0, 40.0)));
    scroll.set(scroller, point(0.0, 200.0));
    assert_eq!(offset(&scroll), point(0.0, 110.0));
}

#[test]
fn client_rects_union_fragments() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 200.0, 200.0));
    let first = add(&mut tree, Some(5), rect(10.0, 20.0, 30.0, 40.0));
    let second = add(&mut tree, Some(5), rect(60.0, 20.0, 30.0, 40.0));
    tree.append_child(root, first);
    tree.append_child(root, second);
    tree.set_root(root);
    let scroll = ScrollState::default();
    let bounds = bounding_client_rect(&tree, node(5), &scroll);
    assert_eq!(bounds, Some(rect(10.0, 20.0, 80.0, 40.0)));
    let rects = client_rects(&tree, node(5), &scroll);
    assert_eq!(
        rects,
        vec![rect(10.0, 20.0, 30.0, 40.0), rect(60.0, 20.0, 30.0, 40.0),]
    );
}

#[test]
fn offset_and_scroll_metrics_read_fragment_geometry() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
    let parent = add(&mut tree, Some(1), rect(20.0, 30.0, 200.0, 100.0));
    edit(&mut tree, parent).set_positioned(true);
    tree.set_border(
        parent,
        PhysicalEdges {
            top: 3.0,
            right: 2.0,
            bottom: 3.0,
            left: 2.0,
        },
    );
    tree.set_scroll_overflow(
        parent,
        PhysicalSize {
            width: 500.0,
            height: 400.0,
        },
    );
    let child = add(&mut tree, Some(2), rect(5.0, 7.0, 50.0, 40.0));
    tree.append_child(root, parent);
    tree.append_child(parent, child);
    tree.set_root(root);
    let metrics = offset_metrics(&tree, node(2)).expect("offset metrics");
    assert_eq!(metrics.offset_left, 3.0);
    assert_eq!(metrics.offset_top, 4.0);
    assert_eq!(metrics.offset_width, 50.0);
    assert_eq!(metrics.offset_height, 40.0);
    assert_eq!(metrics.offset_parent, Some(node(1)));
    let mut scroll = ScrollState::default();
    scroll.set(parent, point(12.0, 34.0));
    let metrics = scroll_metrics(&tree, node(1), &scroll).expect("scroll metrics");
    assert_eq!(metrics.client_width, 196.0);
    assert_eq!(metrics.client_height, 94.0);
    assert_eq!(metrics.scroll_width, 500.0);
    assert_eq!(metrics.scroll_height, 400.0);
    assert_eq!(metrics.scroll_left, 12.0);
    assert_eq!(metrics.scroll_top, 34.0);
}

#[test]
fn hit_test_follows_stacking_order_and_reverse_tree_order() {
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
    let hit = |x: f32, y: f32| hit_test(&tree, point(x, y), &scroll).map(|r| r.node_id);
    assert_eq!(hit(5.0, 5.0), Some(Some(node(2))));
    assert_eq!(hit(15.0, 15.0), Some(Some(node(5))));
    assert_eq!(hit(65.0, 65.0), Some(Some(node(3))));
    assert_eq!(hit(75.0, 75.0), Some(Some(node(1))));
    assert_eq!(hit(85.0, 85.0), Some(Some(node(4))));
    assert_eq!(hit(95.0, 95.0), Some(Some(node(0))));
}

#[test]
fn stacking_walk_matches_between_paint_and_hit_orders() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
    let negative = add(&mut tree, Some(1), rect(0.0, 0.0, 100.0, 100.0));
    edit(&mut tree, negative).set_stacking_context(true);
    tree.set_z_index(negative, Some(-1));
    let float = add(&mut tree, Some(2), rect(0.0, 0.0, 100.0, 100.0));
    edit(&mut tree, float).set_float(true);
    let block = add(&mut tree, Some(3), rect(0.0, 0.0, 100.0, 100.0));
    let zero = add(&mut tree, Some(4), rect(0.0, 0.0, 100.0, 100.0));
    edit(&mut tree, zero).set_stacking_context(true);
    let positioned = add(&mut tree, Some(5), rect(0.0, 0.0, 100.0, 100.0));
    edit(&mut tree, positioned).set_positioned(true);
    let positioned_child = add(&mut tree, Some(6), rect(0.0, 0.0, 100.0, 100.0));
    tree.append_child(positioned, positioned_child);
    let inline = add(&mut tree, Some(7), rect(0.0, 0.0, 100.0, 100.0));
    edit(&mut tree, inline).set_inline_level(true);
    let nested = add(&mut tree, Some(8), rect(0.0, 0.0, 100.0, 100.0));
    edit(&mut tree, nested).set_stacking_context(true);
    tree.set_z_index(nested, Some(2));
    let nested_negative = add(&mut tree, Some(9), rect(0.0, 0.0, 100.0, 100.0));
    edit(&mut tree, nested_negative).set_stacking_context(true);
    tree.set_z_index(nested_negative, Some(-1));
    tree.append_child(nested, nested_negative);
    let sticky = add(&mut tree, Some(10), rect(0.0, 0.0, 100.0, 100.0));
    edit(&mut tree, sticky).set_positioned(true);
    let sticky_index = tree.push_sticky(StickyConstraint::default());
    edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(sticky_index));
    for child in [
        negative, float, block, zero, positioned, inline, nested, sticky,
    ] {
        tree.append_child(root, child);
    }
    tree.set_root(root);
    let mut paint = Vec::new();
    collect_stacking(&tree, root, &mut paint);
    // Paint keeps source flow order; hit order groups blocks before floats and inline.
    assert_eq!(
        paint,
        [
            root,
            negative,
            float,
            block,
            inline,
            zero,
            positioned,
            positioned_child,
            sticky,
            nested,
            nested_negative
        ]
    );
    let scroll = ScrollState::default();
    let mut hit: Vec<FragmentId> = hit_candidates(&tree, None, point(50.0, 50.0), &scroll)
        .map(|hit| hit.fragment_id)
        .collect();
    hit.reverse();
    assert_eq!(
        hit,
        [
            root,
            negative,
            block,
            float,
            inline,
            zero,
            positioned,
            positioned_child,
            sticky,
            nested,
            nested_negative
        ]
    );
}

fn layout_html(html: &str) -> (wave_dom::Document, crate::LayoutEngine) {
    let mut doc = wave_dom::Document::from_html(html);
    doc.resolve_styles();
    let mut text = wave_text::TextContext::new();
    let mut engine = crate::LayoutEngine::new();
    engine.layout_document(&doc, &mut text);
    (doc, engine)
}

fn query_node(doc: &wave_dom::Document, id: &str) -> NodeId {
    doc.query_selector(doc.root(), &format!("#{id}"))
        .expect("selector")
        .expect("node")
}

#[test]
fn span_bounding_client_rect_uses_inline_line_items() {
    let (doc, engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:300px'><span id='sp'>hello span</span></div></body></html>",
    );
    let span = query_node(&doc, "sp");
    let bounds =
        bounding_client_rect(engine.fragments(), span, engine.scroll()).expect("span bounds");
    assert!(bounds.width > 0.0, "width={}", bounds.width);
    assert!(bounds.height > 0.0, "height={}", bounds.height);
}

#[test]
fn transform_translates_rect_and_hit_test() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='box' style='width:50px;height:40px;transform:translateX(100px)'></div></body></html>",
        );
    let box_node = query_node(&doc, "box");
    let bounds = bounding_client_rect(engine.fragments(), box_node, engine.scroll())
        .expect("transformed bounds");
    assert!((bounds.x - 100.0).abs() < 1e-2, "x={}", bounds.x);
    assert!((bounds.width - 50.0).abs() < 1e-2);
    let hit =
        hit_test(engine.fragments(), point(110.0, 10.0), engine.scroll()).and_then(|r| r.node_id);
    assert_eq!(hit, Some(box_node));
    let miss =
        hit_test(engine.fragments(), point(10.0, 10.0), engine.scroll()).and_then(|r| r.node_id);
    assert_ne!(miss, Some(box_node));
}

#[test]
fn offset_parent_body_and_padding_edge() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0;padding:10px;border:5px solid black}</style></head><body>\
             <div id='child' style='width:50px;height:20px'></div></body></html>",
        );
    let child = query_node(&doc, "child");
    let body = doc
        .query_selector(doc.root(), "body")
        .expect("selector")
        .expect("body");
    let metrics = offset_metrics(engine.fragments(), child).expect("offset metrics");
    assert_eq!(metrics.offset_parent, Some(body));
    assert!(
        (metrics.offset_left - 10.0).abs() < 1e-2,
        "left={}",
        metrics.offset_left
    );
    assert!(
        (metrics.offset_top - 10.0).abs() < 1e-2,
        "top={}",
        metrics.offset_top
    );
    let body_metrics = offset_metrics(engine.fragments(), body).expect("body metrics");
    assert_eq!(body_metrics.offset_parent, None);
}

#[test]
fn hit_test_skips_pointer_events_none_and_visibility_hidden() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='p1' style='width:100px;height:100px;pointer-events:none'>\
             <div id='c1' style='width:50px;height:50px;pointer-events:auto'></div></div>\
             <div id='p2' style='width:100px;height:100px;visibility:hidden'>\
             <div id='c2' style='width:50px;height:50px;visibility:visible'></div></div></body></html>",
        );
    let c1 = query_node(&doc, "c1");
    let c2 = query_node(&doc, "c2");
    let p1 = query_node(&doc, "p1");
    let p2 = query_node(&doc, "p2");
    let hit1 =
        hit_test(engine.fragments(), point(10.0, 10.0), engine.scroll()).and_then(|r| r.node_id);
    assert_eq!(hit1, Some(c1));
    assert_ne!(hit1, Some(p1));
    let hit2 =
        hit_test(engine.fragments(), point(10.0, 110.0), engine.scroll()).and_then(|r| r.node_id);
    assert_eq!(hit2, Some(c2));
    assert_ne!(hit2, Some(p2));
}

#[test]
fn nested_z_index_descendant_hits_over_sibling() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='wrap' style='width:100px;height:100px'>\
             <div id='top' style='position:absolute;left:0;top:0;width:60px;height:60px;z-index:5'></div></div>\
             <div id='sib' style='position:absolute;left:0;top:0;width:80px;height:80px;z-index:1'></div></body></html>",
        );
    let top = query_node(&doc, "top");
    let sib = query_node(&doc, "sib");
    let hit =
        hit_test(engine.fragments(), point(10.0, 10.0), engine.scroll()).and_then(|r| r.node_id);
    assert_eq!(hit, Some(top));
    assert_ne!(hit, Some(sib));
}

#[test]
fn positioned_z_auto_child_recurse_into_parent_stacking_context() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
    let auto = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
    edit(&mut tree, auto).set_positioned(true);
    let z_high = add(&mut tree, Some(2), rect(0.0, 0.0, 10.0, 10.0));
    edit(&mut tree, z_high).set_positioned(true);
    edit(&mut tree, z_high).set_stacking_context(true);
    tree.set_z_index(z_high, Some(5));
    let sibling = add(&mut tree, Some(3), rect(0.0, 0.0, 60.0, 60.0));
    edit(&mut tree, sibling).set_stacking_context(true);
    tree.set_z_index(sibling, Some(1));
    tree.append_child(auto, z_high);
    tree.append_child(root, auto);
    tree.append_child(root, sibling);
    tree.set_root(root);
    let scroll = ScrollState::default();
    let hit = hit_test(&tree, point(5.0, 5.0), &scroll).map(|r| r.node_id);
    assert_eq!(hit, Some(Some(node(2))));
}

#[test]
fn root_document_scroll_shifts_descendants_without_clipping() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
    let child = add(&mut tree, Some(1), rect(10.0, 20.0, 50.0, 40.0));
    tree.append_child(root, child);
    tree.set_root(root);
    let mut scroll = ScrollState::default();
    scroll.set(root, point(15.0, 30.0));
    assert_eq!(
        absolute_border_rect(&tree, child, &scroll),
        Some(rect(-5.0, -10.0, 50.0, 40.0))
    );
}

#[test]
fn inline_span_offset_and_scroll_metrics_fall_back_to_line_items() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0;padding:10px}</style></head><body>\
             <div id='host' style='width:300px'><span id='sp'>hello span</span></div></body></html>",
        );
    let span = query_node(&doc, "sp");
    let metrics = offset_metrics(engine.fragments(), span).expect("span offset metrics");
    assert!(metrics.offset_width > 0.0, "width={}", metrics.offset_width);
    assert!(
        metrics.offset_height > 0.0,
        "height={}",
        metrics.offset_height
    );
    assert!(metrics.offset_parent.is_some());
    let scroll =
        scroll_metrics(engine.fragments(), span, engine.scroll()).expect("span scroll metrics");
    assert!(scroll.client_width > 0.0);
}

#[test]
fn offset_metrics_ignore_transforms() {
    let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='box' style='width:50px;height:40px;transform:translateX(100px)'></div></body></html>",
        );
    let box_node = query_node(&doc, "box");
    let bounds = bounding_client_rect(engine.fragments(), box_node, engine.scroll())
        .expect("transformed bounds");
    assert!((bounds.x - 100.0).abs() < 1e-2);
    let metrics = offset_metrics(engine.fragments(), box_node).expect("offset metrics");
    assert!(
        (metrics.offset_left).abs() < 1e-2,
        "left={}",
        metrics.offset_left
    );
}

#[test]
fn root_scroll_offsets_root_and_fixed_elements_ignore_scroll() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
    let fixed = add(&mut tree, Some(1), rect(10.0, 20.0, 50.0, 40.0));
    edit(&mut tree, fixed).set_fixed_position(true);
    let fixed_child = add(&mut tree, Some(2), rect(5.0, 5.0, 30.0, 20.0));
    tree.append_child(root, fixed);
    tree.append_child(fixed, fixed_child);
    tree.set_root(root);
    let mut scroll = ScrollState::default();
    scroll.set(root, point(15.0, 30.0));
    assert_eq!(
        absolute_border_rect(&tree, root, &scroll),
        Some(rect(-15.0, -30.0, 500.0, 500.0))
    );
    assert_eq!(
        absolute_border_rect(&tree, fixed, &scroll),
        Some(rect(10.0, 20.0, 50.0, 40.0))
    );
    assert_eq!(
        absolute_border_rect(&tree, fixed_child, &scroll),
        Some(rect(15.0, 25.0, 30.0, 20.0))
    );
    let hit = hit_test(&tree, point(20.0, 30.0), &scroll).map(|r| r.node_id);
    assert_eq!(hit, Some(Some(node(2))));

    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
    let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
    edit(&mut tree, scroller).set_clips_overflow(true);
    let fixed = add(&mut tree, Some(3), rect(0.0, 50.0, 100.0, 40.0));
    edit(&mut tree, fixed).set_fixed_position(true);
    tree.append_child(root, scroller);
    tree.append_child(scroller, fixed);
    tree.set_root(root);
    let mut scroll = ScrollState::default();
    scroll.set(scroller, point(0.0, 100.0));
    assert_eq!(
        absolute_border_rect(&tree, fixed, &scroll),
        Some(rect(0.0, 50.0, 100.0, 40.0))
    );
    let hit = hit_test(&tree, point(10.0, 60.0), &scroll).map(|r| r.node_id);
    assert_eq!(hit, Some(Some(node(3))));
}

#[test]
fn sticky_hit_test_uses_pinned_position() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
    let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
    edit(&mut tree, scroller).set_clips_overflow(true);
    let index = tree.push_sticky(StickyConstraint {
        top: Some(10.0),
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
    let hit = hit_test(&tree, point(10.0, 20.0), &scroll).map(|r| r.node_id);
    assert_eq!(hit, Some(Some(node(2))));
    let miss = hit_test(&tree, point(10.0, 60.0), &scroll).map(|r| r.node_id);
    assert_ne!(miss, Some(Some(node(2))));
}

fn add_text_lines(tree: &mut FragmentTree, frag: FragmentId, lines: &[(PhysicalRect, NodeId)]) {
    let mut boxes = Vec::new();
    for &(rect, text) in lines {
        let item = LineItem::TextRun {
            node_id: Some(text),
            generated_by: None,
            font_id: 0,
            font_size_px: 10.0,
            glyph_start: 0,
            glyph_len: 0,
            source_start: 0,
            source_end: 1,
            x: rect.x,
            y: rect.y,
            width: rect.width,
            is_rtl: false,
            is_vertical: false,
        };
        let (item_start, item_len) = tree.push_line_items(&[item]);
        boxes.push(LineBox {
            rect,
            ascent: 8.0,
            descent: 2.0,
            item_start,
            item_len,
            ..Default::default()
        });
    }
    let (start, len) = tree.push_lines(boxes);
    edit(tree, frag).set_payload(FragmentPayload::LineRange { start, len });
}

#[test]
fn inline_lines_follow_the_scroll_of_their_scroller() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
    let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 100.0));
    edit(&mut tree, scroller).set_clips_overflow(true);
    tree.append_child(root, scroller);
    tree.set_root(root);
    let lines = [
        (rect(0.0, 0.0, 50.0, 20.0), node(2)),
        (rect(0.0, 150.0, 50.0, 20.0), node(3)),
    ];
    add_text_lines(&mut tree, scroller, &lines);
    tree.register_inline_node(node(2), scroller);
    tree.register_inline_node(node(3), scroller);
    let atomic = add(&mut tree, Some(4), rect(100.0, 150.0, 40.0, 20.0));
    tree.append_child(scroller, atomic);
    let mut scroll = ScrollState::default();
    scroll.set(scroller, point(0.0, 100.0));
    let late = client_rects(&tree, node(3), &scroll);
    assert_eq!(late, vec![rect(0.0, 50.0, 50.0, 20.0)]);
    let hit = hit_test(&tree, point(10.0, 55.0), &scroll).and_then(|r| r.node_id);
    assert_eq!(hit, Some(node(3)));
    let top = hit_test(&tree, point(10.0, 5.0), &scroll).and_then(|r| r.node_id);
    assert_eq!(top, Some(node(1)));
    let border = absolute_border_rect(&tree, scroller, &scroll);
    assert_eq!(border, Some(rect(0.0, 0.0, 300.0, 100.0)));
    let moved = absolute_border_rect(&tree, atomic, &scroll);
    assert_eq!(moved, Some(rect(100.0, 50.0, 40.0, 20.0)));
}

#[test]
fn text_rects_follow_the_scroll_of_the_inline_lines() {
    let (doc, mut engine) = layout_html(
        "<!doctype html><html><head><style>body{margin:0;font:20px/30px monospace}\
             #c{width:400px;height:60px;overflow:auto}</style></head><body>\
             <div id='c'><span id='a'>aa</span><br><span id='b'>bb</span></div></body></html>",
    );
    let scroller = engine.fragments().fragments_for_node(query_node(&doc, "c"))[0];
    engine.scroll_mut().set(scroller, point(0.0, 20.0));
    let span = query_node(&doc, "b");
    let bounds = bounding_client_rect(engine.fragments(), span, engine.scroll());
    assert_eq!(bounds, Some(rect(0.0, 15.0, 24.0, 20.0)));
    let text = doc
        .links(span)
        .and_then(|links| links.first_child())
        .expect("text");
    let text_ctx = wave_text::TextContext::new();
    let rects = engine.text_rects(&doc, &text_ctx, text, 0..2);
    assert_eq!(rects, vec![rect(0.0, 15.0, 24.0, 20.0)]);
}

#[test]
fn sticky_pins_at_zero_scroll_in_bounds_and_hit_test() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
    let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
    edit(&mut tree, scroller).set_clips_overflow(true);
    let index = tree.push_sticky(StickyConstraint {
        top: Some(10.0),
        containing_block: rect(0.0, 0.0, 300.0, 200.0),
        scroll_container_fragment: Some(scroller),
        ..Default::default()
    });
    let sticky = add(&mut tree, Some(2), rect(0.0, 0.0, 100.0, 40.0));
    edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(index));
    tree.append_child(root, scroller);
    tree.append_child(scroller, sticky);
    tree.set_root(root);
    let scroll = ScrollState::default();
    assert_eq!(
        absolute_border_rect(&tree, sticky, &scroll),
        Some(rect(0.0, 10.0, 100.0, 40.0))
    );
    assert_eq!(
        bounding_client_rect(&tree, node(2), &scroll),
        Some(rect(0.0, 10.0, 100.0, 40.0))
    );
    let hit = hit_test(&tree, point(10.0, 15.0), &scroll).map(|r| r.node_id);
    assert_eq!(hit, Some(Some(node(2))));
    let miss = hit_test(&tree, point(10.0, 5.0), &scroll).map(|r| r.node_id);
    assert_ne!(miss, Some(Some(node(2))));
}

#[test]
fn positioned_z_auto_hits_over_later_in_flow_sibling() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
    let flow_before = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
    let auto = add(&mut tree, Some(2), rect(0.0, 0.0, 60.0, 60.0));
    edit(&mut tree, auto).set_positioned(true);
    let flow_after = add(&mut tree, Some(3), rect(0.0, 0.0, 70.0, 70.0));
    tree.append_child(root, flow_before);
    tree.append_child(root, auto);
    tree.append_child(root, flow_after);
    tree.set_root(root);
    let scroll = ScrollState::default();
    let hit = hit_test(&tree, point(10.0, 10.0), &scroll).map(|r| r.node_id);
    assert_eq!(hit, Some(Some(node(2))));
    let hit_outside = hit_test(&tree, point(65.0, 65.0), &scroll).map(|r| r.node_id);
    assert_eq!(hit_outside, Some(Some(node(3))));
}

#[test]
fn hit_test_respects_overflow_clips() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
    let clipper = add(&mut tree, Some(1), rect(10.0, 10.0, 20.0, 20.0));
    edit(&mut tree, clipper).set_clips_overflow(true);
    let child = add(&mut tree, Some(2), rect(0.0, 0.0, 50.0, 50.0));
    tree.append_child(root, clipper);
    tree.append_child(clipper, child);
    tree.set_root(root);
    let scroll = ScrollState::default();
    let hit = |x: f32, y: f32| hit_test(&tree, point(x, y), &scroll).map(|r| r.node_id);
    assert_eq!(hit(20.0, 20.0), Some(Some(node(2))));
    assert_eq!(hit(40.0, 40.0), Some(Some(node(0))));
}

#[test]
fn sticky_respects_own_margins_scroller_padding_and_transforms() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
    let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 100.0, 240.0));
    edit(&mut tree, scroller).set_clips_overflow(true);
    tree.set_padding(
        scroller,
        PhysicalEdges {
            top: 20.0,
            right: 0.0,
            bottom: 20.0,
            left: 0.0,
        },
    );
    let container = add(&mut tree, Some(2), rect(0.0, 120.0, 100.0, 300.0));
    let sticky = add(&mut tree, Some(3), rect(0.0, 115.0, 100.0, 100.0));
    tree.set_margin(
        sticky,
        PhysicalEdges {
            top: 15.0,
            right: 15.0,
            bottom: 15.0,
            left: 15.0,
        },
    );
    let index = tree.push_sticky(StickyConstraint {
        top: Some(0.0),
        containing_block: rect(0.0, 120.0, 100.0, 300.0),
        containing_block_fragment: Some(scroller),
        scroll_container_fragment: Some(scroller),
        ..Default::default()
    });
    edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(index));
    tree.append_child(root, scroller);
    tree.append_child(scroller, container);
    tree.append_child(container, sticky);
    tree.set_root(root);

    let mut scroll = ScrollState::default();
    scroll.set(scroller, point(0.0, 315.0));
    assert_eq!(
        compute_sticky_offset(&tree, sticky, &scroll),
        point(0.0, 70.0)
    );

    tree.set_transform(
        container,
        Some([1.0, 0.0, 0.0, 1.0, 0.0, 100.0]),
        [0.5, 0.5],
    );
    assert_eq!(
        compute_sticky_offset(&tree, sticky, &scroll),
        point(0.0, 70.0)
    );
    assert_eq!(
        absolute_border_rect(&tree, sticky, &scroll),
        Some(rect(0.0, 90.0, 100.0, 100.0))
    );

    let raw = sticky_raw_insets(
        &tree,
        node(3),
        [
            LengthPctAuto::Percent(0.1),
            LengthPctAuto::Auto,
            LengthPctAuto::Auto,
            LengthPctAuto::Percent(0.25),
        ],
        PhysicalSize {
            width: 800.0,
            height: 600.0,
        },
    )
    .expect("raw insets");
    assert_eq!(raw, [Some(20.0), None, None, Some(25.0)]);
}

#[test]
fn anonymous_stacking_context_sorts_above_same_z_index_elements() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
    let flow = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
    let anonymous = add(&mut tree, None, rect(0.0, 0.0, 40.0, 40.0));
    edit(&mut tree, anonymous).set_stacking_context(true);
    tree.set_z_index(anonymous, Some(1));
    let real = add(&mut tree, Some(3), rect(0.0, 0.0, 60.0, 60.0));
    edit(&mut tree, real).set_stacking_context(true);
    tree.set_z_index(real, Some(1));
    for child in [flow, anonymous, real] {
        tree.append_child(root, child);
    }
    tree.set_root(root);
    let mut order = Vec::new();
    collect_stacking_order(&tree, &(), root, (), &mut order);
    // The fallback key sorts above every node index, as it does on 64-bit targets.
    assert_eq!(order, [root, flow, real, anonymous]);
}

#[test]
fn rotated_clipping_ancestor_clips_by_its_quad_not_its_bounds() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 300.0, 300.0));
    let clipper = add(&mut tree, Some(1), rect(50.0, 50.0, 100.0, 100.0));
    edit(&mut tree, clipper).set_clips_overflow(true);
    let c = std::f32::consts::FRAC_1_SQRT_2;
    tree.set_transform(clipper, Some([c, c, -c, c, 0.0, 0.0]), [0.5, 0.5]);
    let child = add(&mut tree, Some(2), rect(0.0, 0.0, 200.0, 200.0));
    tree.append_child(root, clipper);
    tree.append_child(clipper, child);
    tree.set_root(root);
    let scroll = ScrollState::default();
    // 60px past the clipper's right edge: inside its rotated bounds, outside its padding box.
    let outside = 100.0 + 60.0 * c;
    let hit = hit_test(&tree, point(outside, outside), &scroll).and_then(|r| r.node_id);
    assert_eq!(hit, Some(node(0)));
    let inside = hit_test(&tree, point(100.0, 100.0), &scroll).and_then(|r| r.node_id);
    assert_eq!(inside, Some(node(2)));
}

#[test]
fn boxless_node_has_no_rects_when_text_is_evicted() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, Some(0), rect(0.0, 0.0, 200.0, 200.0));
    let evicted = tree.alloc_fragment(
        fragment(Some(1), rect(0.0, 0.0, 100.0, 20.0))
            .payload(FragmentPayload::EvictedInline { line_count: 1 }),
    );
    tree.append_child(root, evicted);
    tree.set_root(root);
    assert!(tree.has_evicted());
    let scroll = ScrollState::default();
    assert_eq!(
        node_rects(&tree, node(2), &scroll),
        Vec::<PhysicalRect>::new()
    );
    assert_eq!(
        node_rects(&tree, node(1), &scroll),
        vec![rect(0.0, 0.0, 100.0, 20.0)]
    );
}
