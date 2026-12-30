use super::{
    build_stacking_plan, build_stacking_plan_with_elliptical_radii, ClipInfo, PaintPhase,
    ScopeMarkerKind, StackingPlan,
};
use crate::borders_shadows::CornerRadius;
use crate::box_styles::BoxStyles;
use wave_dom::Document;
use wave_layout::fragment::{Fragment, FragmentInit, FragmentTree};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::query::ScrollState;
use wave_layout::{BoxId, FragmentId};
use wave_text::TextContext;

fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

fn fragment(border_rect: PhysicalRect) -> FragmentInit {
    FragmentInit::new(BoxId::from_index(0).expect("box id"), None, border_rect)
}

fn add(tree: &mut FragmentTree, r: PhysicalRect) -> FragmentId {
    tree.alloc_fragment(fragment(r))
}

fn edit(tree: &mut FragmentTree, id: FragmentId) -> &mut Fragment {
    tree.get_mut(id).expect("fragment")
}

fn child(tree: &mut FragmentTree, parent: FragmentId, r: PhysicalRect) -> FragmentId {
    let id = add(tree, r);
    tree.append_child(parent, id);
    id
}

fn stacking_child(
    tree: &mut FragmentTree,
    parent: FragmentId,
    r: PhysicalRect,
    z_index: i32,
) -> FragmentId {
    let id = child(tree, parent, r);
    tree.set_z_index(id, Some(z_index));
    edit(tree, id).set_stacking_context(true);
    edit(tree, id).set_positioned(true);
    id
}

fn viewport() -> PhysicalRect {
    rect(0.0, 0.0, 200.0, 200.0)
}

fn ids(plan: &StackingPlan) -> Vec<FragmentId> {
    plan.entries
        .iter()
        .map(|entry| FragmentId::from(entry.piece))
        .collect()
}

fn layout_html(html: &str) -> (Document, wave_layout::LayoutEngine) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut layout = wave_layout::LayoutEngine::new();
    layout.layout_document(&doc, &mut text);
    (doc, layout)
}

#[test]
fn appendix_e_order_visits_stacking_buckets_in_sequence() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 500.0, 500.0));
    tree.set_root(root);
    let negative = stacking_child(&mut tree, root, rect(10.0, 10.0, 20.0, 20.0), -2);
    let block = child(&mut tree, root, rect(0.0, 0.0, 50.0, 50.0));
    let float = child(&mut tree, root, rect(60.0, 0.0, 30.0, 30.0));
    edit(&mut tree, float).set_float(true);
    let positioned = child(&mut tree, root, rect(0.0, 80.0, 40.0, 40.0));
    edit(&mut tree, positioned).set_positioned(true);
    let positive = stacking_child(&mut tree, root, rect(90.0, 0.0, 25.0, 25.0), 3);
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(
        ids(&plan),
        vec![root, negative, block, float, positioned, positive]
    );
    let phases: Vec<_> = plan.entries.iter().map(|entry| entry.phase).collect();
    assert_eq!(
        phases,
        vec![
            PaintPhase::BackgroundAndBorders,
            PaintPhase::Positioned,
            PaintPhase::BackgroundAndBorders,
            PaintPhase::Floats,
            PaintPhase::Positioned,
            PaintPhase::Positioned,
        ]
    );
    let z_indexes: Vec<_> = plan.entries.iter().map(|entry| entry.z_index).collect();
    assert_eq!(z_indexes, vec![0, -2, 0, 0, 0, 3]);
}

#[test]
fn equal_z_index_preserves_tree_order() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 500.0, 500.0));
    tree.set_root(root);
    let neg_first = stacking_child(&mut tree, root, rect(0.0, 0.0, 10.0, 10.0), -1);
    let neg_second = stacking_child(&mut tree, root, rect(10.0, 0.0, 10.0, 10.0), -1);
    let pos_first = stacking_child(&mut tree, root, rect(20.0, 0.0, 10.0, 10.0), 4);
    let pos_second = stacking_child(&mut tree, root, rect(30.0, 0.0, 10.0, 10.0), 4);
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(
        ids(&plan),
        vec![root, neg_first, neg_second, pos_first, pos_second]
    );
}

#[test]
fn hoisted_positive_child_keeps_ancestor_overflow_clip() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 400.0, 400.0));
    tree.set_root(root);
    let clipper = child(&mut tree, root, rect(20.0, 30.0, 100.0, 80.0));
    edit(&mut tree, clipper).set_clips_overflow(true);
    let hoisted = stacking_child(&mut tree, clipper, rect(5.0, 5.0, 50.0, 50.0), 2);
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(ids(&plan), vec![root, clipper, hoisted]);
    let entry = plan
        .entries
        .iter()
        .find(|entry| FragmentId::from(entry.piece) == hoisted)
        .expect("hoisted entry");
    assert_eq!(entry.clip_rect, Some(rect(20.0, 30.0, 100.0, 80.0)));
    assert_eq!(entry.abs_origin.x, 25.0);
    assert_eq!(entry.abs_origin.y, 35.0);
}

#[test]
fn culling_skips_offscreen_clipped_and_keeps_unclipped_overflow() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let clipped = child(&mut tree, root, rect(300.0, 0.0, 50.0, 50.0));
    edit(&mut tree, clipped).set_clips_overflow(true);
    let _hidden = child(&mut tree, clipped, rect(0.0, 0.0, 20.0, 20.0));
    let unclipped = child(&mut tree, root, rect(300.0, 100.0, 50.0, 50.0));
    let overflowing = child(&mut tree, unclipped, rect(-290.0, 0.0, 30.0, 30.0));
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(ids(&plan), vec![root, overflowing]);
    assert_eq!(plan.culled_count, 2);
}

#[test]
fn indexed_zero_area_children_are_culled() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let clipper = child(&mut tree, root, rect(10.0, 10.0, 100.0, 100.0));
    edit(&mut tree, clipper).set_clips_overflow(true);
    for _ in 0..8 {
        let leaf = child(&mut tree, clipper, rect(0.0, 0.0, 100.0, 0.0));
        edit(&mut tree, leaf).set_clips_overflow(true);
    }
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(ids(&plan), vec![root, clipper]);
    assert_eq!(plan.culled_count, 8);
}

#[test]
fn zero_area_transformed_child_stays_visible() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let clipper = child(&mut tree, root, rect(10.0, 10.0, 100.0, 100.0));
    edit(&mut tree, clipper).set_clips_overflow(true);
    let transformed = child(&mut tree, clipper, rect(0.0, 0.0, 40.0, 0.0));
    tree.set_transform(
        transformed,
        Some([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        [0.5, 0.5],
    );
    for _ in 0..7 {
        child(&mut tree, clipper, rect(0.0, 0.0, 40.0, 0.0));
    }
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(ids(&plan), vec![root, clipper, transformed]);
    assert_eq!(plan.culled_count, 7);
}

#[test]
fn pseudo_contexts_paint_their_children_over_own_background() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let positioned = child(&mut tree, root, rect(10.0, 10.0, 80.0, 80.0));
    edit(&mut tree, positioned).set_positioned(true);
    let positioned_child = child(&mut tree, positioned, rect(2.0, 3.0, 20.0, 20.0));
    let float = child(&mut tree, root, rect(100.0, 10.0, 60.0, 60.0));
    edit(&mut tree, float).set_float(true);
    let float_child = child(&mut tree, float, rect(1.0, 2.0, 10.0, 10.0));
    let later = child(&mut tree, root, rect(0.0, 120.0, 100.0, 20.0));
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(
        ids(&plan),
        vec![
            root,
            later,
            float,
            float_child,
            positioned,
            positioned_child
        ]
    );
}

#[test]
fn block_lines_split_background_and_foreground_phases() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let block = child(&mut tree, root, rect(0.0, 0.0, 100.0, 40.0));
    let (start, len) = tree.push_lines(std::iter::empty());
    edit(&mut tree, block).set_payload(wave_layout::fragment::FragmentPayload::LineRange {
        start,
        len: len + 1,
    });
    let later = child(&mut tree, root, rect(0.0, 40.0, 100.0, 40.0));
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    let entries: Vec<_> = plan
        .entries
        .iter()
        .map(|entry| (FragmentId::from(entry.piece), entry.phase))
        .collect();
    assert_eq!(
        entries,
        vec![
            (root, PaintPhase::BackgroundAndBorders),
            (block, PaintPhase::BackgroundAndBorders),
            (later, PaintPhase::BackgroundAndBorders),
            (block, PaintPhase::ForegroundAndLines),
        ]
    );
}

#[test]
fn root_scroll_applies_even_without_overflow_clip() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let child_id = child(&mut tree, root, rect(0.0, 50.0, 40.0, 40.0));
    let mut scroll = ScrollState::default();
    scroll.set(
        root,
        wave_layout::geometry::PhysicalPoint { x: 0.0, y: 20.0 },
    );
    let plan = build_stacking_plan(&tree, &scroll, viewport());
    let entry = plan
        .entries
        .iter()
        .find(|entry| FragmentId::from(entry.piece) == child_id)
        .expect("child entry");
    assert_eq!(entry.abs_origin.y, 30.0);
}

#[test]
fn fixed_child_ignores_root_scroll() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let fixed = child(&mut tree, root, rect(0.0, 20.0, 40.0, 40.0));
    edit(&mut tree, fixed).set_fixed_position(true);
    edit(&mut tree, fixed).set_positioned(true);
    edit(&mut tree, fixed).set_stacking_context(true);
    let normal = child(&mut tree, root, rect(0.0, 50.0, 40.0, 40.0));
    let mut scroll = ScrollState::default();
    scroll.set(
        root,
        wave_layout::geometry::PhysicalPoint { x: 0.0, y: 20.0 },
    );
    let plan = build_stacking_plan(&tree, &scroll, viewport());
    let fixed_entry = plan
        .entries
        .iter()
        .find(|entry| FragmentId::from(entry.piece) == fixed)
        .expect("fixed entry");
    let normal_entry = plan
        .entries
        .iter()
        .find(|entry| FragmentId::from(entry.piece) == normal)
        .expect("normal entry");
    assert_eq!(fixed_entry.abs_origin.y, 20.0);
    assert_eq!(normal_entry.abs_origin.y, 30.0);
}

#[test]
fn transformed_child_clip_opens_before_effect_scope() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 400.0, 400.0));
    tree.set_root(root);
    let clipper = child(&mut tree, root, rect(20.0, 30.0, 100.0, 80.0));
    edit(&mut tree, clipper).set_clips_overflow(true);
    let transformed = stacking_child(&mut tree, clipper, rect(5.0, 5.0, 50.0, 50.0), 2);
    tree.set_transform(
        transformed,
        Some([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
        [0.5, 0.5],
    );
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    let markers: Vec<_> = plan
        .scope_markers
        .iter()
        .map(|marker| marker.kind)
        .collect();
    let begin_clip = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::BeginClip { piece, .. } if FragmentId::from(*piece) == clipper))
            .expect("clip begin");
    let begin_effect = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::BeginEffectScope { piece, .. } if FragmentId::from(*piece) == transformed))
            .expect("effect begin");
    let end_effect = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::EndEffectScope { piece } if FragmentId::from(*piece) == transformed))
            .expect("effect end");
    let end_clip = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::EndClip { piece } if FragmentId::from(*piece) == clipper))
            .expect("clip end");
    assert!(begin_clip < begin_effect);
    assert!(end_effect < end_clip);
}

#[test]
fn static_z_index_does_not_hoist_above_positioned_z_index() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 400.0, 400.0));
    tree.set_root(root);
    let static_high = child(&mut tree, root, rect(0.0, 0.0, 50.0, 50.0));
    tree.set_z_index(static_high, Some(999));
    let positioned = child(&mut tree, root, rect(10.0, 10.0, 50.0, 50.0));
    edit(&mut tree, positioned).set_positioned(true);
    edit(&mut tree, positioned).set_stacking_context(true);
    tree.set_z_index(positioned, Some(1));
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(ids(&plan), vec![root, static_high, positioned]);
    let static_entry = plan
        .entries
        .iter()
        .find(|entry| FragmentId::from(entry.piece) == static_high)
        .expect("static entry");
    assert_eq!(static_entry.z_index, 0);
}

#[test]
fn inline_level_paints_after_floats() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 400.0, 400.0));
    tree.set_root(root);
    let inline = child(&mut tree, root, rect(0.0, 0.0, 50.0, 50.0));
    edit(&mut tree, inline).set_inline_level(true);
    let float = child(&mut tree, root, rect(60.0, 0.0, 50.0, 50.0));
    edit(&mut tree, float).set_float(true);
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(ids(&plan), vec![root, float, inline]);
}

#[test]
fn transformed_offscreen_fragment_is_not_culled() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let transformed = child(&mut tree, root, rect(1000.0, 1000.0, 40.0, 40.0));
    tree.set_transform(
        transformed,
        Some([1.0, 0.0, 0.0, 1.0, -1000.0, -1000.0]),
        [0.5, 0.5],
    );
    let nested = child(&mut tree, transformed, rect(0.0, 0.0, 10.0, 10.0));
    let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
    assert_eq!(plan.culled_count, 0);
    assert_eq!(ids(&plan), vec![root, transformed, nested]);
}

#[test]
fn elliptical_overflow_clip_radii_survive_into_entries_and_markers() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let clipper = child(&mut tree, root, rect(10.0, 10.0, 100.0, 50.0));
    edit(&mut tree, clipper).set_clips_overflow(true);
    child(&mut tree, clipper, rect(5.0, 5.0, 20.0, 20.0));
    let radii = [CornerRadius::new(18.0, 8.0); 4];
    let callback = |id: FragmentId| {
        if id == clipper {
            radii
        } else {
            [CornerRadius::ZERO; 4]
        }
    };
    let plan = build_stacking_plan_with_elliptical_radii(
        &tree,
        &ScrollState::default(),
        viewport(),
        None,
        &callback,
    );
    assert!(plan.scope_markers.iter().any(|marker| matches!(
        marker.kind,
        ScopeMarkerKind::BeginClip { piece, radii: marker_radii, .. }
            if FragmentId::from(piece) == clipper && marker_radii == radii
    )));
}

#[test]
fn nested_rounded_clips_intersect_corner_radii() {
    let outer = ClipInfo {
        rect: rect(0.0, 0.0, 100.0, 100.0),
        radii: [CornerRadius::new(10.0, 6.0); 4],
    };
    let inner = ClipInfo {
        rect: rect(0.0, 0.0, 100.0, 100.0),
        radii: [CornerRadius::new(4.0, 12.0); 4],
    };
    let both = outer.intersect(inner);
    assert_eq!(both.radii, [CornerRadius::new(10.0, 12.0); 4]);
    let contained = ClipInfo {
        rect: rect(10.0, 10.0, 50.0, 50.0),
        radii: [CornerRadius::new(5.0, 3.0); 4],
    };
    let nested = outer.intersect(contained);
    assert_eq!(nested.rect, contained.rect);
    assert_eq!(nested.radii, contained.radii);
}

#[test]
fn own_overflow_clips_foreground_line_entry() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let block = child(&mut tree, root, rect(10.0, 10.0, 60.0, 30.0));
    edit(&mut tree, block).set_clips_overflow(true);
    let (start, len) = tree.push_lines(std::iter::empty());
    edit(&mut tree, block).set_payload(wave_layout::fragment::FragmentPayload::LineRange {
        start,
        len: len + 1,
    });
    let radii = [CornerRadius::new(6.0, 3.0); 4];
    let callback = |id: FragmentId| {
        if id == block {
            radii
        } else {
            [CornerRadius::ZERO; 4]
        }
    };
    let plan = build_stacking_plan_with_elliptical_radii(
        &tree,
        &ScrollState::default(),
        viewport(),
        None,
        &callback,
    );
    let foreground = plan
        .entries
        .iter()
        .find(|entry| {
            FragmentId::from(entry.piece) == block && entry.phase == PaintPhase::ForegroundAndLines
        })
        .expect("foreground entry");
    assert_eq!(foreground.clip_rect, Some(rect(10.0, 10.0, 60.0, 30.0)));
    assert!(plan.scope_markers.iter().any(|marker| matches!(
        marker.kind,
        ScopeMarkerKind::BeginClip { piece, radii: marker_radii, .. }
            if FragmentId::from(piece) == block && marker_radii == radii
    )));
}

#[test]
fn culled_opacity_context_opens_scope_for_visible_child() {
    let (doc, layout) = layout_html(
        "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:0;height:0;opacity:0.5'>\
               <div style='width:20px;height:20px;background:rgb(255,0,0)'></div>\
             </div></body></html>",
    );
    let plan = build_stacking_plan_with_elliptical_radii(
        layout.fragments(),
        layout.scroll(),
        viewport(),
        Some(BoxStyles::new(&doc, None)),
        &|_| [CornerRadius::ZERO; 4],
    );
    let opacity_scope = plan
        .scope_markers
        .iter()
        .position(|marker| matches!(marker.kind, ScopeMarkerKind::BeginEffectScope { .. }))
        .expect("opacity scope begin");
    let child_entry = plan
        .entries
        .iter()
        .position(|entry| FragmentId::from(entry.piece) != layout.fragments().root().unwrap())
        .expect("child entry");
    let end_scope = plan
        .scope_markers
        .iter()
        .position(|marker| matches!(marker.kind, ScopeMarkerKind::EndEffectScope { .. }))
        .expect("opacity scope end");
    assert!(opacity_scope <= child_entry);
    assert!(child_entry <= end_scope);
}

#[test]
fn oof_child_inherits_dom_opacity_scope() {
    let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:relative;width:100px;height:100px'>\
               <div style='opacity:0.5;width:40px;height:40px'>\
                 <div id='abs' style='position:absolute;left:10px;top:10px;width:20px;height:20px;background:rgb(255,0,0)'></div>\
               </div>\
             </div></body></html>",
        );
    let abs_node = doc.query_selector(doc.root(), "#abs").unwrap().unwrap();
    let abs_fragment = layout.fragments().fragments_for_node(abs_node)[0];
    let plan = build_stacking_plan_with_elliptical_radii(
        layout.fragments(),
        layout.scroll(),
        viewport(),
        Some(BoxStyles::new(&doc, None)),
        &|_| [CornerRadius::ZERO; 4],
    );
    let abs_index = plan
        .entries
        .iter()
        .position(|entry| FragmentId::from(entry.piece) == abs_fragment)
        .expect("abs entry");
    let opacity_begin = plan
        .scope_markers
        .iter()
        .position(|marker| {
            matches!(marker.kind, ScopeMarkerKind::BeginEffectScope { piece, .. }
                    if FragmentId::from(piece) != abs_fragment)
        })
        .expect("opacity scope begin");
    let opacity_fragment = match plan.scope_markers[opacity_begin].kind {
        ScopeMarkerKind::BeginEffectScope { piece, .. } => FragmentId::from(piece),
        _ => unreachable!(),
    };
    let opacity_end = plan
        .scope_markers
        .iter()
        .position(|marker| {
            matches!(marker.kind, ScopeMarkerKind::EndEffectScope { piece }
                    if FragmentId::from(piece) == opacity_fragment)
        })
        .expect("opacity scope end");
    let begin_index = plan.scope_markers[opacity_begin].entry_index as usize;
    let end_index = plan.scope_markers[opacity_end].entry_index as usize;
    assert!(begin_index <= abs_index);
    assert!(abs_index < end_index, "opacity scope must wrap OOF entry");
}

#[test]
fn clipping_parent_radii_computed_once_for_many_children() {
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    let clipper = child(&mut tree, root, rect(10.0, 10.0, 100.0, 100.0));
    edit(&mut tree, clipper).set_clips_overflow(true);
    for index in 0..4 {
        child(&mut tree, clipper, rect(index as f32 * 10.0, 0.0, 8.0, 8.0));
    }
    let calls = std::cell::Cell::new(0u32);
    let callback = |id: FragmentId| {
        if id == clipper {
            calls.set(calls.get() + 1);
        }
        [CornerRadius::ZERO; 4]
    };
    let _ = build_stacking_plan_with_elliptical_radii(
        &tree,
        &ScrollState::default(),
        viewport(),
        None,
        &callback,
    );
    assert_eq!(calls.get(), 1);
}

#[test]
fn offscreen_box_shadow_element_is_not_culled() {
    let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='shadow' style='position:absolute;left:-20px;top:0;width:10px;height:10px;\
             box-shadow:25px 0 0 rgb(255,0,0)'></div>\
             <div id='plain' style='position:absolute;left:-20px;top:30px;width:10px;height:10px'></div>\
             </body></html>",
        );
    let shadow_node = doc
        .query_selector(doc.root(), "#shadow")
        .expect("selector")
        .expect("shadow node");
    let plain_node = doc
        .query_selector(doc.root(), "#plain")
        .expect("selector")
        .expect("plain node");
    let shadow_fragment = layout.fragments().fragments_for_node(shadow_node)[0];
    let plain_fragment = layout.fragments().fragments_for_node(plain_node)[0];
    let plan = build_stacking_plan_with_elliptical_radii(
        layout.fragments(),
        layout.scroll(),
        viewport(),
        Some(BoxStyles::new(&doc, None)),
        &|_| [CornerRadius::ZERO; 4],
    );
    assert!(
        plan.entries
            .iter()
            .any(|entry| FragmentId::from(entry.piece) == shadow_fragment),
        "offscreen shadow reaching viewport must not be culled"
    );
    assert!(
        !plan
            .entries
            .iter()
            .any(|entry| FragmentId::from(entry.piece) == plain_fragment),
        "plain offscreen fragment is still culled"
    );
}

#[test]
fn offscreen_border_image_outset_element_is_not_culled() {
    let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='image' style='position:absolute;left:-40px;top:0;width:10px;height:10px;\
             border:5px solid transparent;border-image:linear-gradient(red,red) 1 fill;\
             border-image-outset:40px'></div>\
             <div id='plain' style='position:absolute;left:-40px;top:30px;width:10px;height:10px'></div>\
             </body></html>",
        );
    let image_fragment = fragment_for(&doc, &layout, "#image");
    let plain_fragment = fragment_for(&doc, &layout, "#plain");
    let plan = build_stacking_plan_with_elliptical_radii(
        layout.fragments(),
        layout.scroll(),
        viewport(),
        Some(BoxStyles::new(&doc, None)),
        &|_| [CornerRadius::ZERO; 4],
    );
    let planned = ids(&plan);
    assert!(
        planned.contains(&image_fragment),
        "offscreen border image outset reaching viewport must not be culled"
    );
    assert!(
        !planned.contains(&plain_fragment),
        "plain offscreen fragment is still culled"
    );
}

fn fragment_for(doc: &Document, layout: &wave_layout::LayoutEngine, selector: &str) -> FragmentId {
    let node = doc.query_selector(doc.root(), selector).unwrap().unwrap();
    layout.fragments().fragments_for_node(node)[0]
}
fn body_plan(body: &str) -> (Document, wave_layout::LayoutEngine, StackingPlan) {
    let (doc, layout) = layout_html(&format!(
        "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>{body}</body></html>"
    ));
    let plan = build_stacking_plan_with_elliptical_radii(
        layout.fragments(),
        layout.scroll(),
        viewport(),
        Some(BoxStyles::new(&doc, None)),
        &|_| [CornerRadius::ZERO; 4],
    );
    (doc, layout, plan)
}

fn assert_kept(body: &str, selector: &str, phase: PaintPhase) {
    let (doc, layout, plan) = body_plan(body);
    let fragment = fragment_for(&doc, &layout, selector);
    let kept = plan
        .entries
        .iter()
        .any(|entry| FragmentId::from(entry.piece) == fragment && entry.phase == phase);
    assert!(kept, "{selector} must keep its {phase:?} entry");
}

#[test]
fn plain_wrappers_around_a_colored_box_leave_one_entry() {
    let (doc, layout, plan) = body_plan(
        "<div id=outer style='width:100px;height:100px'>\
           <div id=inner style='width:60px;height:60px'>\
             <div id=box style='width:20px;height:20px;background:red'></div>\
           </div></div>",
    );
    let pieces = ids(&plan);
    assert!(!pieces.contains(&fragment_for(&doc, &layout, "#outer")));
    assert!(!pieces.contains(&fragment_for(&doc, &layout, "#inner")));
    let box_id = fragment_for(&doc, &layout, "#box");
    assert_eq!(pieces.iter().filter(|&&id| id == box_id).count(), 1);
}

#[test]
fn decorated_and_special_boxes_keep_their_entries() {
    let box_phase = PaintPhase::BackgroundAndBorders;
    for body in [
        "<div id=t style='width:9px;height:9px;background:red'></div>",
        "<div id=t style='width:9px;height:9px;border:1px solid'></div>",
        "<div id=t style='width:9px;height:9px;box-shadow:1px 1px'></div>",
        "<img id=t src=a.png width=20 height=10>",
        "<input id=t>",
        "<table style='border-collapse:collapse'><tr><td id=t>x</td></tr></table>",
        "<div id=t style='width:9px;height:9px;opacity:.5'></div>",
    ] {
        assert_kept(body, "#t", box_phase);
    }
    let outline = "<div id=t style='width:9px;height:9px;outline:1px solid'></div>";
    assert_kept(outline, "#t", PaintPhase::Outline);
    let (doc, layout, plan) = body_plan("<ul style='margin:0'><li id=i>x</li></ul>");
    let fragments = layout.fragments();
    let marker = fragments
        .children(fragment_for(&doc, &layout, "#i"))
        .find(|&child| fragments.get(child).is_some_and(|f| f.node_id.is_none()))
        .expect("marker fragment");
    assert!(
        ids(&plan).contains(&marker),
        "li marker must keep its entry"
    );
}

#[test]
fn offscreen_context_skips_foreground_lines() {
    let (doc, layout, plan) = body_plan(
        "<div id=gone style='position:absolute;left:-90px;top:0;width:20px;height:20px;\
         z-index:0'>x</div>",
    );
    let gone = fragment_for(&doc, &layout, "#gone");
    assert!(
        !plan
            .entries
            .iter()
            .any(|entry| FragmentId::from(entry.piece) == gone
                && entry.phase == PaintPhase::ForegroundAndLines),
        "offscreen context lines add no foreground entry"
    );
}

#[test]
fn offscreen_context_keeps_foreground_line_reaching_view() {
    let (doc, layout, plan) = body_plan(
        "<div id=reach style='position:absolute;left:-90px;top:0;width:20px;height:20px;\
         z-index:0;white-space:nowrap'>WWWWWWWWWWWWWWWWWWWWWWWWWWWWWW</div>",
    );
    let reach = fragment_for(&doc, &layout, "#reach");
    assert!(
        plan.entries.iter().any(|entry| {
            FragmentId::from(entry.piece) == reach && entry.phase == PaintPhase::ForegroundAndLines
        }),
        "nowrap line reaching the viewport keeps its foreground entry"
    );
}

#[test]
fn text_out_of_view_keeps_its_lines_when_a_shadow_reaches_view() {
    for context in ["", "z-index:0;"] {
        let html = format!(
            "<div id=far style='position:absolute;{context}left:-90px;top:0;width:20px;\
             text-shadow:100px 0 red'>x</div>"
        );
        let (doc, layout, plan) = body_plan(&html);
        let far = fragment_for(&doc, &layout, "#far");
        assert!(
            plan.entries.iter().any(|entry| {
                FragmentId::from(entry.piece) == far
                    && entry.phase == PaintPhase::ForegroundAndLines
            }),
            "'{context}'"
        );
    }
}

#[test]
fn repair_matches_full_build_with_nested_and_repeated_stale_pieces() {
    use super::child_index::ChildIndex;
    use super::PlanStyleCache;
    use wave_layout::view::LayoutView;
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 500.0, 500.0));
    tree.set_root(root);
    let leaves = |tree: &mut FragmentTree, parent: FragmentId, width: f32| {
        for i in 0..4 {
            child(tree, parent, rect(0.0, (i + 1) as f32 * 10.0, width, 5.0));
        }
    };
    let outer = child(&mut tree, root, rect(0.0, 0.0, 400.0, 400.0));
    leaves(&mut tree, root, 50.0);
    let inner = child(&mut tree, outer, rect(0.0, 0.0, 300.0, 300.0));
    leaves(&mut tree, outer, 40.0);
    let leaf = child(&mut tree, inner, rect(0.0, 0.0, 200.0, 200.0));
    leaves(&mut tree, inner, 30.0);
    let mut cache = PlanStyleCache::default();
    let view = LayoutView::for_paint(&tree);
    cache.index = Some(ChildIndex::build(view, None, &mut cache));
    let added = child(&mut tree, inner, rect(0.0, 110.0, 60.0, 20.0));
    leaves(&mut tree, added, 10.0);
    edit(&mut tree, leaf).border_rect = rect(5.0, 7.0, 180.0, 190.0);
    let stale = vec![outer, inner, leaf, added, outer];
    let view = LayoutView::for_paint(&tree);
    cache.repair(view, None, Some(stale));
    let repaired = cache.index.take().expect("repaired index");
    let mut fresh_cache = PlanStyleCache::default();
    let view = LayoutView::for_paint(&tree);
    let fresh = ChildIndex::build(view, None, &mut fresh_cache);
    assert_eq!(repaired.parents, fresh.parents);
}

#[test]
fn outlined_offscreen_page_keeps_visible_order_and_small_list() {
    let boxes: String = (0..3000)
        .map(|i| {
            let clip = if i % 3 == 0 { ";overflow:hidden" } else { "" };
            format!("<div style='width:20px;height:20px;outline:1px solid{clip}'></div>")
        })
        .collect();
    let body = format!(
        "{boxes}<div id=neg style='position:absolute;left:30px;top:30px;width:10px;\
         height:10px;z-index:-1;background:blue'></div>\
         <div id=pos style='position:absolute;left:40px;top:40px;width:10px;\
         height:10px;z-index:2;background:green'></div>"
    );
    let (doc, layout, plan) = body_plan(&body);
    assert!(plan.entries.len() < 100, "entries {}", plan.entries.len());
    assert!(plan.entries.capacity() <= 256);
    let neg = fragment_for(&doc, &layout, "#neg");
    let pos = fragment_for(&doc, &layout, "#pos");
    let order: Vec<_> = ids(&plan)
        .into_iter()
        .filter(|id| *id == neg || *id == pos)
        .collect();
    assert_eq!(order, vec![neg, pos]);
}

#[test]
fn outline_reaching_viewport_is_kept() {
    let (doc, layout, plan) = body_plan(
        "<div id=near style='position:absolute;left:0;top:-14px;width:10px;height:10px;\
         outline:8px solid'></div>\
         <div id=far style='position:absolute;left:0;top:-40px;width:10px;height:10px;\
         outline:8px solid'></div>",
    );
    let near = fragment_for(&doc, &layout, "#near");
    let far = fragment_for(&doc, &layout, "#far");
    assert!(ids(&plan).contains(&near));
    assert!(!ids(&plan).contains(&far));
}

#[test]
fn shadows_far_from_the_viewport_are_not_walked() {
    use super::child_index::ChildIndex;
    use super::PlanStyleCache;
    use wave_layout::view::LayoutView;
    let visited = |decoration: &str| {
        let boxes: String = (0..50)
            .map(|i| i * 100)
            .map(|top| format!("<p style='position:absolute;top:{top}px;{decoration}'></p>"))
            .collect();
        let main = format!("<main style='position:relative'>{boxes}</main>");
        let (doc, layout, _) = body_plan(&main);
        let view = LayoutView::for_paint(layout.fragments());
        let mut cache = PlanStyleCache::default();
        let styles = crate::box_styles::BoxStyles::new(&doc, None);
        let index = ChildIndex::build(view, Some(styles), &mut cache);
        let main = view.piece(fragment_for(&doc, &layout, "main"));
        let mut visited = 0;
        index.parents[&main].visit_rev(0.0, 100.0, |_| visited += 1);
        visited
    };
    let plain = visited("margin:0;height:10px");
    assert_eq!(
        visited("margin:0;height:10px;box-shadow:0 1px 3px red"),
        plain
    );
    assert_eq!(
        visited("margin:0;height:10px;box-shadow:0 -205px red"),
        plain + 2
    );
    assert_eq!(
        visited("margin:0;height:10px;box-shadow:0 0 0 105px red"),
        plain + 1
    );
    assert_eq!(
        visited("margin:0;height:10px;box-shadow:0 0 42px red"),
        plain + 1
    );
    assert_eq!(
        visited("margin:0;height:10px;box-shadow:inset 0 -205px red"),
        plain
    );
    assert_eq!(
        visited("margin:0;height:10px;outline:1px solid transparent"),
        plain
    );
    assert_eq!(visited("margin:0;height:10px;filter:blur(1px)"), 50);
}

#[test]
fn dense_style_facts_size_from_count_and_repair_clears_stale() {
    use super::child_index::{dense_facts, store_facts, ChildIndex};
    use super::PlanStyleCache;
    use wave_dom::NodeId;
    use wave_layout::view::LayoutView;
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
    tree.set_root(root);
    for i in 0..3 {
        child(&mut tree, root, rect(0.0, i as f32 * 10.0, 20.0, 5.0));
    }
    let mut cache = PlanStyleCache::default();
    let view = LayoutView::for_paint(&tree);
    cache.index = Some(ChildIndex::build(view, None, &mut cache));
    assert_eq!(cache.index.as_ref().expect("index").facts.len(), tree.len());
    let piece = view.piece(root);
    let origin = NodeId::from_raw(7).expect("node id");
    store_facts(&mut cache, piece, 0x20, Some(origin));
    assert_eq!(dense_facts(&cache, piece), Some((0x20, Some(origin))));
    cache.repair(view, None, Some(vec![root]));
    assert_eq!(dense_facts(&cache, piece), None);
}

#[test]
fn one_screen_page_keeps_small_entry_list() {
    let boxes: String = (0..12)
        .map(|i| {
            format!(
                "<div style='position:absolute;left:{}px;top:{}px;width:8px;height:8px;\
                 outline:1px solid'></div>",
                (i % 4) * 20,
                (i / 4) * 20
            )
        })
        .collect();
    let (_, _, plan) = body_plan(&boxes);
    assert!(plan.entries.capacity() <= 128);
}

#[test]
fn scrolled_steps_match_fresh_paint_with_moving_controls() {
    use super::build_stacking_plan_into;
    use super::PlanStyleCache;
    use wave_layout::geometry::PhysicalPoint;
    use wave_layout::view::{LayoutView, Piece};
    let rows: String = (0..40)
        .map(|_| {
            "<div class='row'><span class='cell'></span><span class='cell'></span>\
             <div class='far'><i></i><i></i><i></i></div></div>"
        })
        .collect();
    let html = format!(
        "<!doctype html><html><head><style>\
         body{{margin:0}} .row{{position:relative;height:40px}}\
         .cell{{display:inline-block;width:10px;height:10px;background:rgb(1,2,3)}}\
         .far{{position:absolute;left:0;top:4000px;width:10px;height:10px}}\
         #fixed{{position:fixed;left:10px;top:10px;width:20px;height:20px;background:red}}\
         #sticky{{position:sticky;top:10px;height:20px;background:green}}\
         #moving{{position:absolute;left:0;top:2000px;width:20px;height:20px;\
         transform:translateY(-2000px);background:blue}}\
         #anchor{{anchor-name:--a;position:absolute;left:40px;top:790px;width:10px;\
         height:10px}}\
         #anchored{{position:absolute;position-anchor:--a;left:40px;\
         top:anchor(--a bottom,2px);width:20px;height:20px;background:purple}}\
         #overflow{{position:absolute;left:20px;top:250px;width:10px;height:10px}}\
         #overflow-child{{height:200px;width:10px;background:rgb(9,9,9)}}\
         #neg-parent{{position:absolute;left:20px;top:450px;width:10px;height:10px}}\
         #neg-child{{margin-top:-300px;width:10px;height:10px;background:rgb(8,8,8)}}\
         #float-parent{{position:absolute;left:40px;top:450px;width:10px;height:10px}}\
         #float-child{{float:left;width:10px;height:200px;background:rgb(7,7,7)}}\
         #abs-cb{{position:absolute;left:60px;top:1600px;width:10px;height:10px}}\
         #abs-higher{{position:absolute;left:0;top:-1500px;width:10px;\
         height:10px;background:rgb(6,6,6)}}\
         #outline{{position:absolute;left:80px;top:406px;width:10px;height:10px;\
         outline:8px solid rgb(5,5,5)}}\
         #shadow{{position:absolute;left:100px;top:606px;width:10px;height:10px;\
         box-shadow:0 -10px 0 rgb(4,4,4)}}\
         #textshadow{{position:absolute;left:110px;top:806px;font-size:10px;\
         line-height:10px;text-shadow:0 -10px 0 rgb(3,3,3)}}\
         #filter{{position:absolute;left:120px;top:1400px;width:10px;height:10px;\
         filter:blur(1px);background:rgb(2,2,2)}}\
         </style></head><body>\
         <div id='sticky'></div><main>{rows}</main>\
         <div id='fixed'></div><div id='moving'></div>\
         <div id='anchor'></div><div id='anchored'></div>\
         <div id='overflow'><div id='overflow-child'></div></div>\
         <div id='neg-parent'><div id='neg-child'></div></div>\
         <div id='float-parent'><div id='float-child'></div></div>\
         <div id='abs-cb'><div id='abs-wrap'><div id='abs-higher'></div></div></div>\
         <div id='outline'></div><div id='shadow'></div>\
         <div id='textshadow'>x</div><div id='filter'></div>\
         </body></html>"
    );
    let (doc, mut layout) = layout_html(&html);
    let root = layout.fragments().root().expect("root");
    let radii = |_: Piece| [CornerRadius::ZERO; 4];
    let mut cache = PlanStyleCache::default();
    for step in [0.0f32, 200.0, 400.0, 600.0, 800.0] {
        layout
            .scroll_mut()
            .set(root, PhysicalPoint { x: 0.0, y: step });
        let mut plan = StackingPlan::default();
        build_stacking_plan_into(
            &mut plan,
            LayoutView::for_paint(layout.fragments()),
            layout.scroll(),
            viewport(),
            Some(BoxStyles::new(&doc, None)),
            &radii,
            Some(&mut cache),
        );
        let mut fresh = StackingPlan::default();
        let mut fresh_cache = PlanStyleCache::default();
        build_stacking_plan_into(
            &mut fresh,
            LayoutView::for_paint(layout.fragments()),
            layout.scroll(),
            viewport(),
            Some(BoxStyles::new(&doc, None)),
            &radii,
            Some(&mut fresh_cache),
        );
        assert_eq!(plan, fresh, "step {step}");
        let painted = |selector: &str| {
            let fragment = fragment_for(&doc, &layout, selector);
            plan.entries
                .iter()
                .any(|entry| FragmentId::from(entry.piece) == fragment)
        };
        for selector in ["#fixed", "#sticky", "#moving", "#filter"] {
            assert!(painted(selector), "{selector} at step {step}");
        }
        if step == 0.0 {
            assert!(painted("#neg-child"), "negative margin at step {step}");
            assert!(
                painted("#abs-higher"),
                "higher containing block at step {step}"
            );
        }
        if step == 200.0 {
            assert!(painted("#outline"), "outline reach at step {step}");
        }
        if step == 400.0 {
            assert!(painted("#overflow-child"), "overflow at step {step}");
            assert!(painted("#shadow"), "box shadow at step {step}");
        }
        if step == 600.0 {
            assert!(painted("#float-child"), "float at step {step}");
            assert!(painted("#textshadow"), "text shadow at step {step}");
        }
        if step == 800.0 {
            assert!(painted("#anchored"), "anchored at step {step}");
        }
    }
}

#[test]
fn deep_fragment_chain_origin_does_not_overflow() {
    const DEPTH: usize = 200_000;
    let mut tree = FragmentTree::new();
    let root = add(&mut tree, rect(0.0, 0.0, 10.0, 10.0));
    tree.set_root(root);
    let mut parent = root;
    for _ in 0..DEPTH {
        parent = child(&mut tree, parent, rect(1.0, 2.0, 5.0, 5.0));
    }
    let scroll = ScrollState::default();
    let view = wave_layout::view::LayoutView::for_paint(&tree);
    let no_radii = |_: wave_layout::view::Piece| [CornerRadius::ZERO; 4];
    let root_piece = view.root_piece().expect("root piece");
    let mut builder = super::builder::PlanBuilder::new(
        view,
        &scroll,
        viewport(),
        None,
        &no_radii,
        root_piece,
        PhysicalPoint::default(),
        PhysicalPoint::default(),
        None,
    );
    let mut scratch = super::scratch::PlanScratch::default();
    scratch.begin();
    let origin = builder.origin_for(view.piece(parent), &mut scratch);
    assert_eq!(
        origin,
        PhysicalPoint {
            x: DEPTH as f32,
            y: 2.0 * DEPTH as f32,
        }
    );
}
