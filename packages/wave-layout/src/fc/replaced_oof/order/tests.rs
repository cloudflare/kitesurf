// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::box_tree::BoxKind;
use crate::fragment::{FragmentInit, FragmentTree, LayoutCache};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::style_extract::BoxStyle;
use crate::{sibling_visits, LayoutEngine};
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

const STYLE: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } p { margin: 0; height: 20px; }\
    i { position: absolute; width: 5px; height: 5px; }\
    b { display: block; width: 30px; height: 10px; }\
    td { padding: 0; width: 20px; height: 10px; }\
    .rel { position: relative; } .fix { position: fixed; } .ib { display: inline-block; }\
    </style></head>";

fn layout_html(body: &str) -> (Document, LayoutEngine) {
    let mut doc = Document::from_html(&format!("{STYLE}<body id='body'>{body}</body></html>"));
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

fn child_ids(doc: &Document, engine: &LayoutEngine, parent: FragmentId) -> Vec<String> {
    let fragments = engine.fragments();
    fragments
        .children(parent)
        .map(|child| {
            let node = fragments.get(child).and_then(|fragment| fragment.node_id);
            node.and_then(|node| doc.attr(node, &LocalName::from("id")))
                .unwrap_or("?")
                .to_owned()
        })
        .collect()
}

fn child_ids_of(doc: &Document, engine: &LayoutEngine, id: &str) -> Vec<String> {
    let fragment = engine.fragments().fragments_for_node(node_id(doc, id))[0];
    child_ids(doc, engine, fragment)
}

struct Random(u32);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as usize % limit
    }

    fn maybe_shuffle<T>(&mut self, items: &mut [T]) {
        if self.below(2) == 0 {
            return;
        }
        for last in (1..items.len()).rev() {
            let other = self.below(last + 1);
            items.swap(last, other);
        }
    }
}

fn random_tree(random: &mut Random) -> (BoxTree, Vec<BoxId>) {
    let mut tree = BoxTree::new();
    let root = tree.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
    tree.set_root(root);
    let mut ids = vec![root];
    for _ in 0..random.below(22) + 2 {
        let mut style = BoxStyle::default();
        match random.below(8) {
            0 => style.position = PositionKind::Relative,
            1..=3 => style.position = PositionKind::Absolute,
            4 => style.position = PositionKind::Fixed,
            5 => style.rare_mut().opacity = 0.5,
            _ => {}
        }
        let id = tree.alloc_box_with_style(BoxKind::Block, None, style);
        let parent = ids[random.below(ids.len())];
        tree.append_child(parent, id);
        ids.push(id);
    }
    (tree, ids)
}

fn push_preorder(boxes: &BoxTree, id: BoxId, out: &mut Vec<BoxId>) {
    out.push(id);
    for child in boxes.children(id) {
        push_preorder(boxes, child, out);
    }
}

fn is_ancestor(boxes: &BoxTree, ancestor: BoxId, mut id: BoxId) -> bool {
    while let Some(parent) = boxes.get(id).and_then(|node| node.parent) {
        if parent == ancestor {
            return true;
        }
        id = parent;
    }
    false
}

fn precedes(
    ctx: &LayoutCtx<'_>,
    preorder: &[BoxId],
    oof: BoxId,
    (existing, owns_layer): (BoxId, bool),
) -> bool {
    let place = |id: BoxId| preorder.iter().position(|&other| other == id);
    let oof_place = place(oof).expect("placed box is in the tree");
    let existing_place = place(existing).expect("sibling box is in the tree");
    if !is_ancestor(ctx.boxes, existing, oof) {
        return oof_place < existing_place;
    }
    let positioned_before = preorder[existing_place + 1..oof_place]
        .iter()
        .any(|&id| paints_in_positioned_layer(ctx, id));
    !owns_layer && !positioned_before
}

fn insert_one_by_one(
    ctx: &LayoutCtx<'_>,
    root: BoxId,
    siblings: &[(BoxId, bool)],
    placed: &[BoxId],
) -> Vec<BoxId> {
    let mut preorder = Vec::new();
    push_preorder(ctx.boxes, root, &mut preorder);
    let mut linked = siblings.to_vec();
    for &oof in placed {
        let goes_before = |sibling: &(BoxId, bool)| precedes(ctx, &preorder, oof, *sibling);
        let index = match linked.last() {
            Some(last) if goes_before(last) => linked.iter().position(goes_before),
            _ => None,
        };
        linked.insert(index.unwrap_or(linked.len()), (oof, true));
    }
    linked.into_iter().map(|(box_id, _)| box_id).collect()
}

#[test]
fn one_pass_order_matches_inserting_each_box_before_the_first_it_precedes() {
    let mut text = TextContext::new();
    for seed in 1..=2000 {
        let mut random = Random(seed);
        let (tree, ids) = random_tree(&mut random);
        let root = ids[0];
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
        let mut siblings = Vec::new();
        let mut placed = Vec::new();
        for &id in &ids {
            let node = tree.get(id).expect("box");
            let position = tree.style_by_id(node.style_id).position;
            if matches!(position, PositionKind::Absolute | PositionKind::Fixed) {
                placed.push(id);
            } else if node.parent == Some(root) || random.below(5) == 0 {
                siblings.push((id, id != root && paints_in_positioned_layer(&ctx, id)));
            }
        }
        random.maybe_shuffle(&mut siblings);
        random.maybe_shuffle(&mut placed);
        let expected = insert_one_by_one(&ctx, root, &siblings, &placed);
        let init = |box_id| FragmentInit::new(box_id, None, PhysicalRect::default());
        let cb_fragment = ctx.fragments.alloc_fragment(init(root));
        for &(box_id, owns_layer) in &siblings {
            let init = init(box_id).positioned(owns_layer);
            let fragment = ctx.fragments.alloc_fragment(init);
            ctx.fragments.append_child(cb_fragment, fragment);
        }
        let placed: Vec<PlacedOof> = placed
            .into_iter()
            .map(|box_id| PlacedOof {
                fragment: ctx.fragments.alloc_fragment(init(box_id).positioned(true)),
                box_id,
            })
            .collect();
        attach_in_tree_order(&mut ctx, cb_fragment, &placed);
        let linked = ctx.fragments.children(cb_fragment);
        let actual: Vec<BoxId> = linked
            .filter_map(|id| ctx.fragments.get(id))
            .filter(|fragment| fragment.parent == Some(cb_fragment))
            .map(|fragment| fragment.box_id)
            .collect();
        assert_eq!(actual, expected, "seed {seed}");
    }
}

#[test]
fn mixed_containing_blocks_keep_paint_order_and_positions() {
    let (doc, engine) = layout_html(
        "<div id='cb' class='rel' style='width:200px'>\
         <i id='a'></i>\
         <p id='p1'><i id='b'></i></p>\
         <section style='display:contents'><i id='c'></i><p id='p2'><i id='d'></i></p></section>\
         <div id='n' class='rel' style='height:20px'>\
         <i id='e'></i><b id='f'></b>\
         <i id='g'><i id='g1' style='left:1px;top:1px'></i></i>\
         <b id='fx' class='fix' style='left:3px;top:4px'></b></div>\
         <p id='p4' style='height:30px'>\
         <span class='rel'><b id='s' class='ib'></b><i id='h' style='left:2px'></i></span>\
         <span class='rel'><b id='t' class='ib'></b><i id='j' style='left:2px'></i></span>\
         <i id='k'></i></p>\
         <div id='q' style='height:10px'>\
         <b id='r' class='rel' style='height:4px'></b><i id='m'></i></div>\
         <b id='fy' class='fix' style='left:100px;top:0'></b>\
         <i id='z' style='left:0;top:0;z-index:-1'></i></div>",
    );
    let root = engine.fragments().root().expect("root fragment");
    assert_eq!(child_ids(&doc, &engine, root), ["body", "fx", "fy"]);
    let order = child_ids_of(&doc, &engine, "cb");
    let expected = [
        "a", "b", "p1", "c", "d", "p2", "n", "p4", "k", "q", "m", "z",
    ];
    assert_eq!(order, expected);
    assert_eq!(child_ids_of(&doc, &engine, "n"), ["e", "f", "g"]);
    assert_eq!(child_ids_of(&doc, &engine, "g"), ["g1"]);
    assert_eq!(child_ids_of(&doc, &engine, "p4"), ["s", "h", "t", "j"]);
    for (id, x, y) in [
        ("a", 0.0, 0.0),
        ("b", 0.0, 0.0),
        ("c", 0.0, 20.0),
        ("d", 0.0, 20.0),
        ("e", 0.0, 40.0),
        ("g", 0.0, 50.0),
        ("g1", 1.0, 51.0),
        ("k", 60.0, 60.0),
        ("m", 0.0, 94.0),
        ("z", 0.0, 0.0),
        ("fx", 3.0, 4.0),
        ("fy", 100.0, 0.0),
    ] {
        let rect = rect_of(&doc, &engine, id);
        assert_eq!((rect.x, rect.y), (x, y), "{id}");
    }
    assert_eq!(rect_of(&doc, &engine, "h").x, 2.0);
    assert_eq!(rect_of(&doc, &engine, "j").x, 32.0);
    let hits: Vec<_> = engine
        .hit_test_stack(PhysicalPoint { x: 1.0, y: 1.0 })
        .into_iter()
        .filter_map(|hit| hit.node_id)
        .collect();
    assert_eq!(hits[..2], [node_id(&doc, "b"), node_id(&doc, "a")]);
    let behind = hits.iter().position(|&hit| hit == node_id(&doc, "z"));
    assert!(behind.is_some_and(|index| index > 1), "hits={hits:?}");
}

#[test]
fn reordered_flex_items_and_positioned_rows_keep_their_order() {
    let (doc, engine) = layout_html(
        "<div id='flex' class='rel' style='display:flex'>\
         <i id='t'></i><b id='u' style='order:2'></b>\
         <i id='v'></i><b id='w' style='order:1'></b></div>\
         <table id='table' style='border-spacing:0'><tbody id='rows'>\
         <tr class='rel'><td><i id='r0' style='left:1px;top:2px'></i></td></tr>\
         <tr class='rel'><td><i id='r1' style='left:1px;top:2px'></i></td></tr>\
         <tr class='rel'><td><i id='r2' style='left:1px;top:2px'></i></td></tr>\
         </tbody></table>",
    );
    assert_eq!(child_ids_of(&doc, &engine, "flex"), ["t", "w", "u", "v"]);
    let order = child_ids_of(&doc, &engine, "table");
    assert_eq!(order, ["rows", "r0", "r1", "r2"]);
    let table = rect_of(&doc, &engine, "table");
    for (id, y) in [("r0", 2.0), ("r1", 12.0), ("r2", 22.0)] {
        let rect = rect_of(&doc, &engine, id);
        assert_eq!((rect.x - table.x, rect.y - table.y), (1.0, y), "{id}");
    }
}

#[test]
fn first_layout_visits_siblings_in_proportion_to_the_box_count() {
    for (name, open, repeated, close) in [
        ("paragraphs", "<div>", "<p>x<i></i></p>", "</div>"),
        ("siblings", "<div class='rel'>", "<i></i>", "</div>"),
        (
            "one in-flow parent",
            "<div class='rel'><div>",
            "<b></b><i></i>",
            "</div></div>",
        ),
        (
            "fixed boxes",
            "<div>",
            "<div class='rel'><i class='fix'></i></div>",
            "</div>",
        ),
        (
            "inline containing blocks",
            "<p>",
            "<span class='rel'>x<i></i></span>",
            "</p>",
        ),
        (
            "flex children",
            "<div class='rel' style='display:flex'>",
            "<i></i><b></b>",
            "</div>",
        ),
        (
            "positioned rows",
            "<table>",
            "<tr class='rel'><td><i></i></td></tr>",
            "</table>",
        ),
        ("outside markers", "<ul>", "<li>x</li>", "</ul>"),
    ] {
        let [small, large] = [64, 256].map(|count| {
            let body = format!("{open}{}{close}", repeated.repeat(count));
            sibling_visits::during(|| {
                layout_html(&body);
            })
        });
        assert!(
            large <= small * 5,
            "{name}: 4x the boxes took {small} -> {large} sibling visits"
        );
    }
}

#[test]
fn editing_one_absolute_sibling_visits_linearly_and_matches_a_fresh_layout() {
    let [small, large] = [64, 256].map(|count| {
        let mut html = format!("{STYLE}<body id='body'><div id='cb' class='rel'>");
        for index in 0..count {
            html.push_str(&format!("<p>x<i id='i{index}'></i></p>"));
        }
        html.push_str("</div></body></html>");
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut engine = LayoutEngine::new();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        let edited = node_id(&doc, "i32");
        assert!(doc.set_attr(
            edited,
            LocalName::from("style"),
            NamespaceId::None,
            None,
            "left:7px;top:3px"
        ));
        doc.resolve_styles();
        let visits = sibling_visits::during(|| {
            let _ = engine.layout_document_incremental(&mut doc, &mut text);
        });
        assert!(engine.last_cache_hits() >= count - 1, "clean boxes reused");
        let mut fresh = LayoutEngine::new();
        let _ = fresh.layout_document(&doc, &mut TextContext::new());
        let order = child_ids_of(&doc, &engine, "cb");
        assert_eq!(order, child_ids_of(&doc, &fresh, "cb"));
        for index in 0..count {
            let id = format!("i{index}");
            let rect = rect_of(&doc, &engine, &id);
            assert_eq!(rect, rect_of(&doc, &fresh, &id), "{id}");
        }
        assert_eq!(rect_of(&doc, &engine, "i32").x, 7.0);
        visits
    });
    assert!(
        large <= small * 5,
        "4x the boxes took {small} -> {large} sibling visits"
    );
}

#[test]
fn many_plain_children_keep_positioned_boxes_in_place() {
    let mut html = String::from("<div id='cb' class='rel'>");
    for index in 0..25 {
        html.push_str(&format!("<p id='p{index}'></p>"));
    }
    html.push_str(
        "<div id='d1'><b id='in1'></b><i id='a1'></i>\
         <b id='nrel' class='rel'></b></div>\
         <p id='sticky' style='position:sticky'></p>\
         <div id='d2'><div id='d3'><i id='a2'></i></div></div>",
    );
    for index in 25..50 {
        html.push_str(&format!("<p id='p{index}'></p>"));
    }
    html.push_str("</div>");
    let (doc, engine) = layout_html(&html);
    let mut expected: Vec<String> = (0..25).map(|index| format!("p{index}")).collect();
    expected.extend(["a1", "d1", "sticky", "a2", "d2"].map(String::from));
    expected.extend((25..50).map(|index| format!("p{index}")));
    assert_eq!(child_ids_of(&doc, &engine, "cb"), expected);
}
