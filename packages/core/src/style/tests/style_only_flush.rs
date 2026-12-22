// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A single computed-value read restyles without layout; the next geometry read lays out.

#![cfg(test)]

use crate::DomHandle;

const PLAIN_BOX: &str =
    r#"<!DOCTYPE html><body style="margin:0"><div id="t" style="width:100px;height:10px"></div>"#;

/// The node id of `selector`, which every fixture here contains.
fn element(dom: &DomHandle, selector: &str) -> u32 {
    let id = crate::test_support::query_selector_id(dom, selector);
    assert!(id > 0, "{selector} must match an element");
    id
}

fn laid_out(html: &str) -> (DomHandle, u32) {
    // Container queries are behind a stylo pref; production sets it in `start()`.
    crate::style::cssom::init_style_prefs();
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let t = element(&dom, "#t");
    (dom, t)
}

#[test]
fn computed_value_read_restyles_without_layout() {
    let (dom, t) = laid_out(PLAIN_BOX);
    let epoch = dom.layout_epoch();
    let counts = dom.resolve_counts();

    assert!(dom.set_attribute(t, "style", "width:300px;height:10px;color:rgb(1, 2, 3)"));
    assert_eq!(
        dom.computed_style_value(t, "color").as_deref(),
        Some("rgb(1, 2, 3)")
    );
    assert_eq!(
        dom.layout_epoch(),
        epoch,
        "a computed-value read must not lay out"
    );
    assert_eq!(dom.resolve_counts(), counts);
    assert!(!dom.layout_clean());
}

#[test]
fn a_mutation_after_a_style_only_flush_restyles_again() {
    let (dom, t) = laid_out(PLAIN_BOX);
    assert!(dom.set_attribute(t, "style", "width:300px;height:10px;color:rgb(1, 2, 3)"));
    assert_eq!(
        dom.computed_style_value(t, "color").as_deref(),
        Some("rgb(1, 2, 3)")
    );

    assert!(dom.set_attribute(t, "style", "width:300px;height:10px;color:rgb(4, 5, 6)"));
    assert_eq!(
        dom.computed_style_value(t, "color").as_deref(),
        Some("rgb(4, 5, 6)"),
        "a mutation after a style-only flush must restyle again"
    );
}

#[test]
fn layout_consumes_the_damage_a_style_only_flush_left() {
    let (dom, t) = laid_out(PLAIN_BOX);
    assert!(dom.set_attribute(t, "style", "width:300px;height:10px;color:rgb(1, 2, 3)"));
    dom.computed_style_value(t, "color");

    let (_, _, width, _) = dom.test_bounding_rect(t);
    assert_eq!(
        width, 300.0,
        "layout must consume the damage the style-only flush left"
    );
    assert!(dom.layout_clean());
}

#[test]
fn a_second_restyle_before_layout_keeps_inserted_boxes() {
    let (dom, host) = laid_out("<!doctype html><div id=t contenteditable>xa</div>");
    let line = dom.create_element("div");
    let br = dom.create_element("br");
    assert!(dom.append_child_node(host, line));
    assert!(dom.append_child_node(line, br));
    assert_eq!(
        dom.computed_style_value(line, "display").as_deref(),
        Some("block")
    );
    assert!(dom.set_attribute(line, "style", "height:auto;max-height:none;min-height:0"));
    assert!(dom.test_bounding_rect(line).3 > 0.0);
}

#[test]
fn animating_reads_share_one_style_pass_per_clock_sample() {
    let (dom, t) = laid_out(
        r#"<!DOCTYPE html><style>@keyframes s { to { opacity: 0 } }
#t { animation: s 10s infinite }</style><div id="t"></div>"#,
    );
    assert!(dom.is_animating());
    assert!(dom.set_attribute(t, "class", "x"));
    dom.computed_style_value(t, "color");
    // Workerd freezes the animation clock for a synchronous turn; pin the sample like it does.
    dom.last_resolve_now.set(f64::INFINITY);
    let passes = dom.style_passes.get();
    for _ in 0..10 {
        dom.computed_style_value(t, "color");
    }
    assert_eq!(dom.style_passes.get(), passes);
}

#[test]
fn container_query_read_lays_out_first() {
    let (dom, t) = laid_out(
        r#"<!DOCTYPE html><style>
#c { container-type: inline-size; width: 500px }
#t { color: rgb(255, 0, 0) }
@container (min-width: 400px) { #t { color: rgb(0, 128, 0) } }
</style><body style="margin:0"><div id="c"><div id="t">x</div></div>"#,
    );
    assert_eq!(
        dom.computed_style_value(t, "color").as_deref(),
        Some("rgb(0, 128, 0)")
    );

    let c = element(&dom, "#c");
    assert!(dom.set_attribute(c, "style", "width: 300px"));
    assert_eq!(
        dom.computed_style_value(t, "color").as_deref(),
        Some("rgb(255, 0, 0)"),
        "@container rules read laid-out sizes, so the read must lay out"
    );
    assert!(dom.layout_clean());
}

#[test]
fn element_that_becomes_a_container_lays_out_on_read() {
    let (dom, t) = laid_out(
        r#"<!DOCTYPE html><style>
.q { container-type: inline-size }
#c { width: 300px }
#t { color: rgb(255, 0, 0) }
@container (max-width: 400px) { #t { color: rgb(0, 128, 0) } }
</style><body style="margin:0"><div id="c"><div id="t">x</div></div>"#,
    );
    assert_eq!(
        dom.computed_style_value(t, "color").as_deref(),
        Some("rgb(255, 0, 0)")
    );

    let c = element(&dom, "#c");
    assert!(dom.set_attribute(c, "style", "width: 350px"));
    dom.computed_style_value(t, "color");
    assert!(
        !dom.layout_clean(),
        "no container yet, so the read skipped layout"
    );

    // Turning #c into a container is a restyle; the next read must take the full path.
    // (A full resolve does not yet re-cascade against a container a restyle created.)
    assert!(dom.set_attribute(c, "class", "q"));
    dom.computed_style_value(t, "color");
    assert!(dom.layout_clean());
}

#[test]
fn flat_keyframe_animation_tick_keeps_layout_epoch_and_caches_warm() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
@keyframes flat { 0%, 95% { transform: scale(1.2); } 100% { transform: none; } }
#t { animation: flat 10s linear 0s 1; width: 40px; height: 20px; }
#p { position: fixed; top: 0; left: 0; width: 100px; height: 40px; }
</style><body style="margin:0"><div id="t"></div><div id="p"></div><div style="height:2000px"></div>"#,
    );
    assert!(dom.is_animating());
    let html = element(&dom, "html");
    let before_scroll = dom.read_scroll_info(html).unwrap();
    let before_pinned = dom.pinned_rects();
    let epoch = dom.layout_epoch();
    dom.take_damage_summary();

    // Advance clock inside the flat 0%..95% plateau: Stylo runs, produces zero damage.
    dom.last_resolve_now.set(0.0);
    dom.resolve_layout();

    assert_eq!(
        dom.layout_epoch(),
        epoch,
        "a zero-damage animation tick must not bust layout_epoch"
    );
    assert!(
        dom.root_scroll_excess.get().is_some(),
        "root_scroll_excess must stay warm across zero-damage ticks"
    );
    assert_eq!(
        dom.read_scroll_info(html).unwrap().scroll_height,
        before_scroll.scroll_height
    );
    assert_eq!(dom.pinned_rects(), before_pinned);
    assert_eq!(
        dom.take_damage_summary(),
        "{\"layout\":[],\"paint\":[],\"ink\":[],\"layoutOverflow\":false,\"paintOverflow\":false,\"area\":[]}"
    );
}

#[test]
fn repaint_only_resolve_keeps_layout_epoch_while_refreshing_pinned_rects() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
#p { position: fixed; top: 10px; left: 10px; width: 100px; height: 40px; }
#bg { height: 200px; background: linear-gradient(red, blue); }
</style><body style="margin:0"><div id="t"></div><div id="p"></div><div id="bg"></div>"#,
    );
    let p = element(&dom, "#p");
    let bg = element(&dom, "#bg");
    let before = dom.pinned_rects().unwrap();
    let epoch = dom.layout_epoch();

    // Adding an outline is REPAINT-only: layout_epoch stays stable, pinned ink rect grows.
    assert!(dom.set_attribute(p, "style", "outline: 10px solid red"));
    dom.resolve_layout();
    assert_eq!(
        dom.layout_epoch(),
        epoch,
        "paint-only resolve must not bust layout_epoch"
    );
    let after_outline = dom.pinned_rects().unwrap();
    assert!(
        after_outline[3] > before[3],
        "pinned_rects must refresh paint_outset after a paint-only outline write"
    );

    // Toggling background-attachment: fixed is REPAINT-only, but must invalidate candidates.
    assert!(dom.set_attribute(bg, "style", "background: linear-gradient(red, blue) fixed"));
    dom.resolve_layout();
    assert_eq!(
        dom.pinned_rects(),
        None,
        "background-attachment: fixed must invalidate pinned_candidates_cache"
    );
}

#[test]
fn viewport_resize_without_media_or_vw_still_relayouts_and_bumps_epoch() {
    let (dom, t) = laid_out(
        r#"<!DOCTYPE html><body style="margin:0"><div id="t" style="height:20px">x</div></body>"#,
    );
    let (_, _, w_before, _) = dom.test_bounding_rect(t);
    assert_eq!(w_before, 800.0);
    let epoch = dom.layout_epoch();

    dom.set_viewport(400, 600);
    dom.resolve_layout();

    let (_, _, w_after, _) = dom.test_bounding_rect(t);
    assert_eq!(
        w_after, 400.0,
        "viewport resize must relayout even with zero style damage"
    );
    assert!(
        dom.layout_epoch() > epoch,
        "viewport resize must advance layout_epoch"
    );
}

#[test]
fn anonymous_table_cells_do_not_leak_permanent_layout_damage_into_summary() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
@keyframes flat { 0%, 95% { transform: scale(1.1); } 100% { transform: none; } }
#t { animation: flat 10s linear 0s 1; }
</style><body><div id="t"></div><table><tr>plain text cell</tr></table></body>"#,
    );
    let _ = dom.take_damage_summary();

    dom.last_resolve_now.set(0.0);
    dom.resolve_layout();
    assert_eq!(
        dom.take_damage_summary(),
        "{\"layout\":[],\"paint\":[],\"ink\":[],\"layoutOverflow\":false,\"paintOverflow\":false,\"area\":[]}",
        "anonymous table cells must not keep reporting layout damage on every animation tick"
    );
}

#[test]
fn transform_only_resolve_keeps_pinned_candidates_epoch_while_updating_rects() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
#p { position: fixed; top: 10px; left: 10px; width: 100px; height: 40px; transform: translateX(0px); }
</style><body style="margin:0"><div id="t"></div><div id="p"></div>"#,
    );
    let p = element(&dom, "#p");
    let before = dom.pinned_rects().unwrap();
    let cand_epoch = dom.pinned_candidates_epoch.get();

    assert!(dom.set_attribute(p, "style", "transform: translateX(50px)"));
    dom.resolve_layout();
    assert_eq!(
        dom.pinned_candidates_epoch.get(),
        cand_epoch,
        "transform-only change cannot add or remove pinned candidates"
    );
    let after = dom.pinned_rects().unwrap();
    assert_eq!(after[1], before[1] + 50.0);
}

#[test]
fn an_inline_svg_gets_a_new_box_for_a_new_size_but_not_for_a_color() {
    let html = |color: &str| {
        format!(
            r#"<!DOCTYPE html><body style="margin:0">
<div id="t" style="color: {color}">
  <svg id="s" width="20" height="20"><rect width="20" height="20" fill="currentColor"/></svg>
</div></body>"#
        )
    };
    let scene = |dom: &DomHandle| dom.render_scene(0, 0, 0, 0, false, true);
    let (dom, t) = laid_out(&html("rgb(255, 0, 0)"));
    let red = scene(&dom);
    let epoch = dom.layout_epoch();

    assert!(dom.set_attribute(t, "style", "color: rgb(0, 128, 0)"));
    dom.resolve_layout();
    assert_eq!(dom.layout_epoch(), epoch, "the box only knows the size");
    let green = scene(&dom);
    let (fresh, _) = laid_out(&html("rgb(0, 128, 0)"));
    assert!(green != red, "the icon has the new color");
    assert!(green == scene(&fresh), "as on a page that always had it");

    let svg = element(&dom, "#s");
    assert!(dom.set_attribute(svg, "width", "40"));
    dom.resolve_layout();
    assert!(dom.layout_epoch() > epoch, "a new size needs a new box");
    assert_eq!(dom.test_bounding_rect(svg).2, 40.0);
}

#[test]
fn viewport_resize_with_a_size_container_still_bumps_the_epoch() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>#c { container-type: inline-size }</style>
        <body style="margin:0"><div id="c"><div id="t" style="height:20px">x</div></div></body>"#,
    );
    let epoch = dom.layout_epoch();
    dom.set_viewport(400, 600);
    dom.resolve_layout();
    assert!(
        dom.layout_epoch() > epoch,
        "container settle relayout must not clear layout_changed from the main pass"
    );
}

#[test]
fn page_scroll_after_zero_damage_or_repaint_mutation_still_pins_sticky() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>body { margin: 0 }
#s { position: sticky; top: 0; height: 20px; width: 100%; background: red }
#t { height: 2000px; background: blue }</style>
<div id="s">h</div><div id="t"></div>"#,
    );
    let s = element(&dom, "#s");
    let t = element(&dom, "#t");
    assert_eq!(dom.sticky_shift(s)[1], 0.0);

    // Zero-damage attribute write leaves layout dirty so set_page_scroll defers pinning.
    assert!(dom.set_attribute(t, "data-noop", "1"));
    dom.set_page_scroll(0.0, 600.0);
    dom.resolve_layout();
    assert_eq!(
        dom.sticky_shift(s)[1],
        600.0,
        "deferred page scroll must still pin sticky elements on a zero-damage resolve"
    );

    // Paint-only mutation followed by scroll back to 0 must also unpin sticky.
    assert!(dom.set_attribute(t, "style", "background: green"));
    dom.set_page_scroll(0.0, 0.0);
    dom.resolve_layout();
    assert_eq!(
        dom.sticky_shift(s)[1],
        0.0,
        "deferred page scroll to 0 must unpin sticky elements on a paint-only resolve"
    );
}

#[test]
fn zero_damage_restyles_do_not_grow_layout_arenas() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
@keyframes same { from { transform: none } to { transform: none } }
#c { container-type: inline-size; animation: same 10s linear 0s infinite; width: 40px; height: 20px; }
</style><body style="margin:0"><div id="c"><div id="t">x</div></div></body>"#,
    );
    let c = element(&dom, "#c");
    let layout_sizes = |dom: &DomHandle| {
        let doc = dom.doc_for_test().borrow();
        let boxes = doc.layout.boxes();
        (
            boxes.len(),
            boxes.style_count(),
            doc.layout.fragments().len(),
        )
    };
    let before = layout_sizes(&dom);
    assert!(before.0 > 0 && before.2 > 0, "fixture must lay out");

    for i in 0..4 {
        assert!(dom.set_attribute(c, "data-noop", &i.to_string()));
        dom.last_resolve_now.set(0.0);
        dom.resolve_layout();
    }
    let after = layout_sizes(&dom);
    assert_eq!(
        after, before,
        "zero-damage animation and attribute restyles must not grow layout arenas"
    );
}

#[test]
fn animation_on_element_with_pseudo_and_pending_font_does_not_fetch_unused_font() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
@font-face { font-family: "UnusedIcon"; src: url("https://example.com/unused.woff2"); }
@keyframes pulse { from { opacity: 0.3 } to { opacity: 0.9 } }
#t { animation: pulse 2s linear infinite; }
#t::before { content: "x"; }
</style><body><div id="t">hello</div></body>"#,
    );
    let font_state = |dom: &DomHandle| {
        let doc = dom.doc_for_test().borrow();
        (
            doc.pending_font_faces.len(),
            doc.seen_font_faces.len(),
            doc.net_provider
                .as_ref()
                .map_or(0, |provider| provider.pending_request_count()),
        )
    };
    let before = font_state(&dom);
    assert_eq!(before.0, 1, "fixture must queue one unused face");
    for _ in 0..3 {
        dom.last_resolve_now.set(0.0);
        dom.resolve_layout();
    }
    let after = font_state(&dom);
    assert_eq!(
        after, before,
        "opacity animation on an element with ::before must not start unused font work"
    );
}

#[test]
fn incremental_rounding_updates_moved_siblings_inline_wrap_and_keeps_sticky_pin() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
body { margin: 0; font-size: 16px; }
#s { position: sticky; top: 0; height: 20px; width: 100px; }
#grow { height: 20px; }
#after { height: 30px; }
#wrap { width: 400px; }
</style>
<div id="s">h</div>
<div id="grow"></div>
<div id="after"></div>
<div id="wrap"><p id="t">one two three four five six seven eight nine ten eleven twelve</p></div>
<div style="height: 2000px"></div>"#,
    );
    let s = element(&dom, "#s");
    let grow = element(&dom, "#grow");
    let after = element(&dom, "#after");
    let wrap = element(&dom, "#wrap");
    let t = element(&dom, "#t");

    dom.set_page_scroll(0.0, 300.0);
    assert_eq!(dom.sticky_shift(s)[1], 300.0);
    let (_, after_y0, _, _) = dom.test_bounding_rect(after);
    let (_, _, _, wrap_h0) = dom.test_bounding_rect(t);

    // Grow an in-flow block and narrow an inline container: moved sibling shifts down,
    // inline paragraph re-breaks taller, and the untouched pinned sticky stays pinned.
    assert!(dom.set_attribute(grow, "style", "height: 70px"));
    assert!(dom.set_attribute(wrap, "style", "width: 80px"));
    dom.resolve_layout();

    let (_, after_y1, _, _) = dom.test_bounding_rect(after);
    let (_, _, _, wrap_h1) = dom.test_bounding_rect(t);
    assert_eq!(after_y1, after_y0 + 50.0);
    assert!(
        wrap_h1 > wrap_h0,
        "narrowed inline root must re-break under incremental rounding"
    );
    assert_eq!(dom.sticky_shift(s)[1], 300.0);
}

#[test]
fn incremental_rounding_updates_vertical_writing_mode_and_abspos_children() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
body { margin: 0; }
#v { writing-mode: vertical-rl; width: 200px; height: 100px; }
#vc { width: 40px; height: 40px; }
#cb { position: relative; margin-top: 20px; width: 200px; height: 100px; }
#abs { position: absolute; top: 10px; left: 10px; width: 30px; height: 30px; }
</style>
<div id="v"><div id="vc"></div></div>
<div id="cb"><div id="abs"></div></div><div id="t"></div>"#,
    );
    let v = element(&dom, "#v");
    let vc = element(&dom, "#vc");
    let cb = element(&dom, "#cb");
    let abs = element(&dom, "#abs");

    let (vc_x0, _, _, _) = dom.test_bounding_rect(vc);
    let (_, abs_y0, _, _) = dom.test_bounding_rect(abs);

    // Resizing a vertical-rl container flips its children's physical x even when their
    // logical location is still (0, 0); moving #cb shifts its hoisted abspos descendant.
    assert!(dom.set_attribute(v, "style", "width: 320px"));
    assert!(dom.set_attribute(cb, "style", "margin-top: 60px"));
    dom.resolve_layout();

    let (vc_x1, _, _, _) = dom.test_bounding_rect(vc);
    let (_, abs_y1, _, _) = dom.test_bounding_rect(abs);
    assert_eq!(vc_x1, vc_x0 + 120.0);
    assert_eq!(abs_y1, abs_y0 + 40.0);
}

fn assert_rect_near(got: (f32, f32, f32, f32), want: (f32, f32, f32, f32)) {
    let near = |a: f32, b: f32| (a - b).abs() < 0.01;
    let same = near(got.0, want.0) && near(got.1, want.1);
    assert!(
        same && near(got.2, want.2) && near(got.3, want.3),
        "got {got:?}, want {want:?}"
    );
}

#[test]
fn incremental_layout_updates_horizontal_subtree_resized_in_vertical_placer() {
    let (dom, t) = laid_out(
        r#"<!DOCTYPE html><style>
body { margin: 0; }
#v { writing-mode: vertical-rl; width: 100.6px; height: 200.6px; }
#h { writing-mode: horizontal-tb; width: 60.4px; height: 30.6px; }
#t { width: 20.4px; height: 10.6px; }
</style><div id="v"><div id="h"><div id="t"></div></div></div>"#,
    );
    let h = element(&dom, "#h");
    assert_rect_near(dom.test_bounding_rect(t), (40.2, 0.0, 20.4, 10.6));

    // Resizing a horizontal box inside a vertical-rl placer shifts its physical x.
    assert!(dom.set_attribute(h, "style", "width: 60.6px"));
    dom.resolve_layout();
    assert_rect_near(dom.test_bounding_rect(t), (40.0, 0.0, 20.4, 10.6));
}

#[test]
fn incremental_layout_updates_inline_reparented_out_of_anonymous_block() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
body { margin: 0; }
#b { height: 25.4px; }
#t { display: inline-block; width: 102px; height: 44.4px; }
</style><div id="b"></div><span id="t"></span>"#,
    );
    let b = element(&dom, "#b");
    let t = element(&dom, "#t");
    assert_rect_near(dom.test_bounding_rect(t), (0.0, 25.4, 102.0, 44.4));

    // Hiding the block sibling removes the anonymous wrapper and reparents #t to body at y=0.
    assert!(dom.set_attribute(b, "style", "display: none"));
    dom.resolve_layout();
    assert_rect_near(dom.test_bounding_rect(t), (0.0, 0.0, 102.0, 44.4));
}

#[test]
fn incremental_rounding_preserves_subpixel_offset_on_rebuilt_list_items() {
    let (dom, _t) = laid_out(
        r#"<!DOCTYPE html><style>
body { margin: 0; }
ul { margin: 0; padding-left: 20px; }
li { height: 20px; padding-left: 0.4px; }
</style><ul id="u"><li id="t">a</li></ul>"#,
    );
    let u = element(&dom, "#u");
    let t = element(&dom, "#t");
    let subpixel = || {
        let doc = dom.doc_for_test().borrow();
        let node = dom.resolve_node_id(t).expect("t maps to a node");
        let tree = doc.layout.fragments();
        let frag_id = tree
            .fragments_for_node(node)
            .first()
            .copied()
            .expect("list item has a fragment");
        let fragment = tree.get(frag_id).expect("fragment exists");
        fragment.content_rect(tree).x
    };
    let before = subpixel();
    assert!(
        before.fract().abs() > 0.1,
        "test setup must produce a non-zero subpixel offset, got {before}"
    );

    let extra = dom.create_element("li");
    dom.append_child_node(u, extra);
    dom.resolve_layout();
    assert_eq!(
        subpixel(),
        before,
        "rebuilt list item must keep its content-box subpixel offset"
    );
}

#[test]
fn checkbox_toggle_summary_names_only_the_checkbox_as_paint() {
    let (dom, _t) = laid_out(
        r#"<body style="margin:0;min-height:2000px;background:white"><div id="t"></div>
<input id="check" type="checkbox" style="position:absolute;left:100px;top:100px;width:40px;height:40px">
<div style="position:absolute;left:400px;width:20px;height:20px;background:blue"></div>"#,
    );
    let check = element(&dom, "#check");
    let summary = |dom: &DomHandle| {
        dom.resolve_layout();
        dom.take_damage_summary()
    };
    assert!(!dom.render_scene(0, 0, 0, 0, false, false).is_empty());
    dom.set_attribute(
        check,
        "style",
        "position:absolute;left:101px;top:100px;width:40px;height:40px",
    );
    let moved = summary(&dom);
    assert!(
        moved.starts_with(&format!("{{\"layout\":[{check}]")),
        "{moved}"
    );
    assert!(dom.set_checkbox_checked(check, true));
    let toggled = summary(&dom);
    let named = format!(
        "{{\"layout\":[],\"paint\":[{check}],\"ink\":[],\"layoutOverflow\":false,\
         \"paintOverflow\":false,\"area\":[1"
    );
    assert!(toggled.starts_with(&named), "{toggled}");
}

#[test]
fn flushes_between_frames_log_each_restyled_node_once() {
    let (dom, t) = laid_out(PLAIN_BOX);
    for color in ["rgb(1, 2, 3)", "rgb(4, 5, 6)"] {
        let style = format!("width:100px;height:10px;color:{color}");
        assert!(dom.set_attribute(t, "style", &style));
        let value = dom.computed_style_value(t, "color");
        assert_eq!(value.as_deref(), Some(color));
    }
    let node = dom.resolve_node_id(t).expect("t maps to a node");
    let doc = dom.doc_for_test().borrow();
    let log = &doc.last_resolve_changed_nodes;
    assert_eq!(log.iter().filter(|&&id| id == node).count(), 1);
}
