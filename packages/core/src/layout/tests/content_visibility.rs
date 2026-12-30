// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Size containment, content visibility, details content, and marquee sizing.

#![cfg(test)]

use wave_dom::NodeId;
use wave_layout::box_tree::BoxTree;
use wave_layout::fragment::LineItem;
use wave_layout::BoxId;

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> [f32; 4] {
    let id = query_selector_id(dom, selector);
    let (x, y, width, height) = dom.test_get_inline_aware_rect(id);
    [x, y, width, height]
}

#[track_caller]
fn assert_rect(dom: &DomHandle, selector: &str, want: [f32; 4]) {
    let got = rect(dom, selector);
    for (index, (a, b)) in got.iter().zip(want.iter()).enumerate() {
        assert!(
            (a - b).abs() < 0.01,
            "{selector}[{index}]: got {got:?}, want {want:?}"
        );
    }
}

fn rects(dom: &DomHandle, selectors: &[&str]) -> Vec<[f32; 4]> {
    selectors
        .iter()
        .map(|selector| rect(dom, selector))
        .collect()
}

fn find_box(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
    let root = tree.root()?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree.get(id).is_some_and(|b| b.node_id == Some(node)) {
            return Some(id);
        }
        stack.extend(tree.children(id));
    }
    None
}

const MONO: &str = "body{margin:0;font:10px/10px monospace}";

#[test]
fn marquee_fills_its_containing_block() {
    let page = |parent: &str, style: &str| {
        format!(
            "<!DOCTYPE html><style>{MONO}</style>\
             <div style=\"width:{parent}px\"><marquee id=m style=\"{style}\"></marquee></div>"
        )
    };
    for (parent, style, width) in [
        ("300", "", 300.0),
        ("100", "", 100.0),
        ("100", "width:40px", 40.0),
    ] {
        let dom = laid_out(&page(parent, style));
        let m = rect(&dom, "#m");
        assert_eq!(
            (m[0], m[2], m[3]),
            (0.0, width, 0.0),
            "marquee {parent}px {style:?}: {m:?}"
        );
    }
    let span = laid_out(
        "<!DOCTYPE html><style>body{margin:0;font:10px/10px monospace}</style>\
         <div style=\"width:200px\"><span id=c></span></div>",
    );
    assert_eq!(
        rect(&span, "#c")[2],
        0.0,
        "an inline span still shrinks to fit"
    );
}

#[test]
fn content_visibility_and_contain_size_zero_auto_block_size() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div id=outer style=\"width:100px;height:100px;content-visibility:hidden\">\
           <div id=inner style=\"margin:25px;width:50px;height:50px\"></div></div>\
         <div id=auto style=\"width:100px;content-visibility:hidden\">\
           <div id=auto-child style=\"height:50px\"></div></div>\
         <div id=size style=\"width:100px;contain:size\">\
           <div id=size-child style=\"height:50px\"></div></div>",
    );
    assert_rect(&dom, "#outer", [0.0, 0.0, 100.0, 100.0]);
    assert_rect(&dom, "#inner", [25.0, 25.0, 50.0, 50.0]);
    assert_rect(&dom, "#auto", [0.0, 100.0, 100.0, 0.0]);
    assert_rect(&dom, "#auto-child", [0.0, 100.0, 100.0, 50.0]);
    assert_rect(&dom, "#size", [0.0, 100.0, 100.0, 0.0]);
    assert_rect(&dom, "#size-child", [0.0, 100.0, 100.0, 50.0]);
}

#[test]
fn contain_size_zeroes_inline_block_and_keeps_flex_grid_width() {
    let inline_block = laid_out(
        "<!DOCTYPE html><style>body{margin:0;font:10px/10px monospace}</style>\
         <div style=\"width:200px\"><i id=ib style=\"display:inline-block;contain:size\">\
           <b style=\"display:block;height:50px\"></b></i></div>",
    );
    let ib = rect(&inline_block, "#ib");
    assert_eq!(
        (ib[2], ib[3]),
        (0.0, 0.0),
        "contain:size inline-block {ib:?}"
    );

    let flex = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div id=flex style=\"display:flex;width:100px;contain:size\">\
           <div id=fc style=\"height:50px;width:20px\"></div></div>",
    );
    assert_rect(&flex, "#flex", [0.0, 0.0, 100.0, 0.0]);
    assert_rect(&flex, "#fc", [0.0, 0.0, 20.0, 50.0]);

    let grid = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div id=grid style=\"display:grid;width:100px;contain:size\">\
           <div id=gc style=\"height:50px;width:20px\"></div></div>",
    );
    assert_rect(&grid, "#grid", [0.0, 0.0, 100.0, 0.0]);
    assert_rect(&grid, "#gc", [0.0, 0.0, 20.0, 50.0]);
}

#[test]
fn content_visibility_auto_stays_visible() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div id=auto style=\"width:100px;content-visibility:auto\">\
           <div id=child style=\"height:50px\"></div></div>",
    );
    assert_rect(&dom, "#auto", [0.0, 0.0, 100.0, 50.0]);
    assert_rect(&dom, "#child", [0.0, 0.0, 100.0, 50.0]);
}

#[test]
fn content_visibility_auto_skips_contents_far_off_screen() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div style=\"height:10000px\"></div>\
         <div id=auto style=\"width:100px;content-visibility:auto\">\
           <div id=child style=\"height:50px\"></div></div>",
    );
    assert_rect(&dom, "#auto", [0.0, 10000.0, 100.0, 0.0]);
    assert_rect(&dom, "#child", [0.0, 10000.0, 100.0, 50.0]);
}

#[test]
fn auto_visibility_follows_page_scroll_and_skips_unchanged_layouts() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div style=\"height:10000px\"></div>\
         <div id=auto style=\"width:100px;content-visibility:auto\">\
           <div id=child style=\"height:50px\"></div></div>",
    );
    let passes = crate::wave_doc::LAYOUT_PASSES.get();
    dom.set_page_scroll(0.0, 100.0);
    dom.resolve_layout();
    assert_eq!(
        crate::wave_doc::LAYOUT_PASSES.get(),
        passes,
        "a scroll that keeps the set skipped lays out again"
    );
    assert_rect(&dom, "#auto", [0.0, 10000.0, 100.0, 0.0]);
    dom.set_page_scroll(0.0, 9500.0);
    assert_rect(&dom, "#auto", [0.0, 10000.0, 100.0, 50.0]);
    dom.set_page_scroll(0.0, 0.0);
    assert_rect(&dom, "#auto", [0.0, 10000.0, 100.0, 0.0]);
}

#[test]
fn auto_visibility_follows_a_scroll_container() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}\n         #sc{height:200px;overflow:auto}</style>\
         <div id=sc><div style=\"height:5000px\"></div>\
         <div id=auto style=\"width:100px;content-visibility:auto\">\
           <div style=\"height:50px\"></div></div></div>",
    );
    assert_eq!(
        rect(&dom, "#auto")[3],
        0.0,
        "off screen inside the scroller"
    );
    let sc = query_selector_id(&dom, "#sc");
    assert!(dom.write_scroll_offset(sc, 0.0, 4800.0).is_some());
    assert_eq!(rect(&dom, "#auto")[3], 50.0, "scrolled into view");
}

#[test]
fn measuring_inside_a_skipped_box_matches_the_browser() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div style=\"height:10000px\"></div>\
         <div id=auto style=\"width:100px;content-visibility:auto\">\
           <div id=child style=\"height:50px\">hello</div></div>",
    );
    assert_rect(&dom, "#auto", [0.0, 10000.0, 100.0, 0.0]);
    assert_rect(&dom, "#child", [0.0, 10000.0, 100.0, 50.0]);
    let auto = query_selector_id(&dom, "#auto");
    let child = query_selector_id(&dom, "#child");
    assert_eq!(
        dom.offset_metrics_for(auto).map(|m| m.top),
        Some(10000.0),
        "offsetTop of the skipped box"
    );
    assert_eq!(
        dom.offset_metrics_for(child).map(|m| m.top),
        Some(0.0),
        "offsetTop of its child"
    );
    let node = dom.resolve_node_id(child).expect("live child");
    let doc = dom.doc_for_test().borrow();
    assert_eq!(
        crate::dom::inner_text::inner_text(&doc.dom, node, Some(&doc.layout)).as_deref(),
        Some("")
    );
}

#[test]
fn focusing_inside_a_skipped_box_lays_it_out() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div style=\"height:10000px\"></div>\
         <div id=auto style=\"width:100px;content-visibility:auto\">\
           <input id=inp style=\"height:30px\"></div>",
    );
    assert_eq!(rect(&dom, "#auto")[3], 0.0);
    let input = query_selector_id(&dom, "#inp");
    assert!(dom.set_focus(input));
    dom.resolve_layout();
    assert_eq!(
        rect(&dom, "#auto")[3],
        36.0,
        "the focused auto box lays out"
    );
    dom.clear_focus();
    dom.resolve_layout();
    assert_eq!(rect(&dom, "#auto")[3], 0.0, "leaving focus skips it again");
}

#[test]
fn auto_remembered_size_keeps_the_last_rendered_size() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div id=a style=\"content-visibility:auto;contain-intrinsic-size:auto 20px;padding:5px;border:3px solid\">\
           <div style=\"height:50px\"></div></div>\
         <div style=\"height:10000px\"></div>\
         <div id=b style=\"content-visibility:auto;contain-intrinsic-size:auto 20px;padding:5px;border:3px solid\">\
           <div style=\"height:60px\"></div></div>",
    );
    assert_eq!(
        rect(&dom, "#a")[3],
        66.0,
        "rendered box is its content size"
    );
    assert_eq!(
        rect(&dom, "#b")[3],
        36.0,
        "never rendered uses the intrinsic size"
    );
    dom.set_page_scroll(0.0, 5000.0);
    assert_eq!(rect(&dom, "#a")[3], 66.0, "keeps its last rendered size");
    assert_eq!(rect(&dom, "#b")[3], 36.0);
}

#[test]
fn shown_auto_boxes_keep_layout_and_paint_containment() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div id=auto style=\"content-visibility:auto;margin-left:50px;width:100px;height:50px\">\
           <div id=abs style=\"position:absolute;left:10px;top:20px;width:10px;height:10px\"></div>\
           <div id=wide style=\"width:200px;height:100px;background:red\"></div></div>",
    );
    assert_rect(&dom, "#abs", [60.0, 20.0, 10.0, 10.0]);
    let wide = query_selector_id(&dom, "#wide") as i32;
    let body = query_selector_id(&dom, "body") as i32;
    assert_eq!(
        dom.element_from_point(50.0, 25.0),
        wide,
        "inside the box hits the child"
    );
    assert_eq!(
        dom.element_from_point(180.0, 25.0),
        body,
        "paint containment clips the overflow"
    );
}

#[test]
fn nested_and_column_auto_boxes_keep_their_positions() {
    let nested = laid_out(
        "<!DOCTYPE html><style>body{margin:0}</style>\
         <div style=\"height:10000px\"></div>\
         <div id=outer style=\"content-visibility:auto\">\
           <div id=inner style=\"content-visibility:auto\"><div id=ic style=\"height:40px\"></div></div>\
           <div id=oc style=\"height:30px\"></div></div>",
    );
    assert_rect(&nested, "#outer", [0.0, 10000.0, 800.0, 0.0]);
    assert_rect(&nested, "#inner", [0.0, 10000.0, 800.0, 0.0]);
    assert_rect(&nested, "#ic", [0.0, 10000.0, 800.0, 40.0]);
    assert_rect(&nested, "#oc", [0.0, 10000.0, 800.0, 30.0]);

    let columns = laid_out(
        "<!DOCTYPE html><style>body{margin:0}\n         .sp{height:10000px}.cols{columns:2;column-fill:auto;column-gap:0;width:200px;height:100px}</style>\
         <div class=sp></div><div class=cols>\
         <div id=a style=\"content-visibility:auto\"><div id=ac style=\"height:50px\"></div></div>\
         <div id=b style=\"height:40px\"></div></div>\
         <div id=tail style=\"height:20px\"></div>",
    );
    assert_rect(&columns, "#a", [0.0, 10000.0, 100.0, 0.0]);
    assert_rect(&columns, "#ac", [0.0, 10000.0, 100.0, 50.0]);
    assert_rect(&columns, "#b", [0.0, 10000.0, 100.0, 40.0]);
    assert_rect(&columns, "#tail", [0.0, 10100.0, 800.0, 20.0]);
}

#[test]
fn captures_show_auto_contents_beyond_the_viewport() {
    let page = |style: &str| {
        format!(
            "<!DOCTYPE html><style>body{{margin:0}}</style>\
             <div style=\"height:10000px\"></div>\
             <div id=auto style=\"{style}\">\
               <div style=\"width:100px;height:50px;background:rgb(255,0,0)\"></div></div>"
        )
    };
    let auto = laid_out(&page("content-visibility:auto"));
    let shown = laid_out(&page("content-visibility:visible;contain:layout paint"));
    assert_eq!(
        auto.render_scene_clip(0, 10000, 200, 100, true, true, true),
        shown.render_scene_clip(0, 10000, 200, 100, true, true, true),
        "a clip beyond the viewport shows the contents"
    );
    assert_eq!(
        auto.render_scene(0, 10000, 0, 0, true, true),
        shown.render_scene(0, 10000, 0, 0, true, true),
        "a frame beyond the viewport shows the contents"
    );
    assert_eq!(
        auto.record_pdf_scenes(800, 600, 0, 0, 0, 0),
        shown.record_pdf_scenes(800, 600, 0, 0, 0, 0),
        "printing shows the contents"
    );
}

#[test]
fn many_auto_sections_do_not_lay_out_again_without_changes() {
    let mut html = String::from("<!DOCTYPE html><style>body{margin:0}</style>");
    for _ in 0..5000 {
        html.push_str(
            "<section style=\"content-visibility:auto\"><div style=\"height:100px\"></div></section>",
        );
    }
    let dom = laid_out(&html);
    let passes = crate::wave_doc::LAYOUT_PASSES.get();
    dom.resolve_layout();
    dom.resolve_layout();
    assert_eq!(
        crate::wave_doc::LAYOUT_PASSES.get(),
        passes,
        "no state change lays the page out again"
    );
}

#[test]
fn hidden_contents_are_not_painted_or_hit() {
    let hidden_page = |inner: &str| {
        format!(
            "<!DOCTYPE html><style>body{{margin:0}}</style>\
             <div id=hidden style=\"width:100px;height:100px;content-visibility:hidden;\
             background:rgb(255,0,0)\">{inner}</div>"
        )
    };
    let visible = laid_out(&hidden_page(""));
    let hidden = laid_out(&hidden_page(
        "<div id=inside style=\"width:50px;height:50px;background:rgb(0,0,255)\"></div>text",
    ));
    let scene = |dom: &DomHandle| dom.render_scene(0, 0, 0, 0, false, true);
    assert_eq!(
        scene(&hidden),
        scene(&visible),
        "hidden contents changed the painted scene"
    );
    let inside = query_selector_id(&hidden, "#inside") as i32;
    let container = query_selector_id(&hidden, "#hidden") as i32;
    let hit = hidden.element_from_point(25.0, 25.0);
    assert_ne!(hit, inside, "a hidden descendant took the hit");
    assert_eq!(hit, container, "the hidden container itself keeps the hit");
}

#[test]
fn details_without_summary_renders_a_default_line() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0;font:10px/10px monospace}</style>\
         <details id=a></details><details id=c open></details>\
         <details id=d open><div id=dc style=\"height:20px\"></div></details>",
    );
    assert_rect(&dom, "#a", [0.0, 0.0, 800.0, 10.0]);
    assert_rect(&dom, "#c", [0.0, 10.0, 800.0, 10.0]);
    assert_rect(&dom, "#d", [0.0, 20.0, 800.0, 30.0]);
    assert_rect(&dom, "#dc", [0.0, 30.0, 800.0, 20.0]);

    let hidden_summary = laid_out(
        "<!DOCTYPE html><style>body{margin:0;font:10px/10px monospace}</style>\
         <details id=e><summary style=\"display:none\">s</summary></details>",
    );
    assert_rect(&hidden_summary, "#e", [0.0, 0.0, 800.0, 0.0]);
}

#[test]
fn closed_details_keeps_content_boxes_but_hides_them() {
    let bare = laid_out(
        "<!DOCTYPE html><style>body{margin:0;font:10px/10px monospace}</style>\
         <details id=b><div id=b1 style=\"height:20px\"></div></details>",
    );
    assert_rect(&bare, "#b", [0.0, 0.0, 800.0, 10.0]);
    assert_rect(&bare, "#b1", [0.0, 10.0, 800.0, 20.0]);
    let b1 = query_selector_id(&bare, "#b1") as i32;
    assert_ne!(
        bare.element_from_point(10.0, 15.0),
        b1,
        "closed details content took the hit"
    );

    let with_summary = laid_out(
        "<!DOCTYPE html><style>body{margin:0;font:10px/10px monospace}</style>\
         <details id=b><summary id=s>s</summary><div id=b1 style=\"height:20px\"></div></details>",
    );
    assert_rect(&with_summary, "#b", [0.0, 0.0, 800.0, 10.0]);
    assert_rect(&with_summary, "#s", [0.0, 0.0, 800.0, 10.0]);
    assert_rect(&with_summary, "#b1", [0.0, 10.0, 800.0, 20.0]);

    let open = laid_out(
        "<!DOCTYPE html><style>body{margin:0;font:10px/10px monospace}</style>\
         <details id=b open><summary id=s>s</summary><div id=b1 style=\"height:20px\"></div></details>",
    );
    assert_rect(&open, "#b", [0.0, 0.0, 800.0, 30.0]);
    assert_rect(&open, "#b1", [0.0, 10.0, 800.0, 20.0]);
}

#[test]
fn script_style_changes_and_details_toggle_match_fresh_documents() {
    let style_page = |style: &str| {
        format!(
            "<!DOCTYPE html><style>body{{margin:0}}</style>\
             <div id=box style=\"width:100px;{style}\">\
               <div id=child style=\"height:50px\"></div></div>"
        )
    };
    let live = laid_out(&style_page("content-visibility:hidden"));
    let box_id = query_selector_id(&live, "#box");
    assert!(live.set_attribute(box_id, "style", "width:100px;content-visibility:visible"));
    live.resolve_layout();
    let fresh = laid_out(&style_page("content-visibility:visible"));
    assert_eq!(
        rects(&live, &["#box", "#child"]),
        rects(&fresh, &["#box", "#child"]),
        "content-visibility change did not match a fresh document"
    );

    let live = laid_out(&style_page("contain:size"));
    let box_id = query_selector_id(&live, "#box");
    assert!(live.set_attribute(box_id, "style", "width:100px;contain:none"));
    live.resolve_layout();
    let fresh = laid_out(&style_page("contain:none"));
    assert_eq!(
        rects(&live, &["#box", "#child"]),
        rects(&fresh, &["#box", "#child"]),
        "contain change did not match a fresh document"
    );

    let details_page = |open: bool| {
        format!(
            "<!DOCTYPE html><style>{MONO}</style>\
             <details id=d{}><summary>s</summary>\
               <div id=dc style=\"height:20px\"></div></details>",
            if open { " open" } else { "" }
        )
    };
    let live = laid_out(&details_page(false));
    let details = query_selector_id(&live, "#d");
    assert!(live.set_attribute(details, "open", ""));
    live.resolve_layout();
    let fresh = laid_out(&details_page(true));
    assert_eq!(
        rects(&live, &["#d", "#dc"]),
        rects(&fresh, &["#d", "#dc"]),
        "opening details did not match a fresh document"
    );
    assert!(live.remove_attribute(details, "open"));
    live.resolve_layout();
    let fresh = laid_out(&details_page(false));
    assert_eq!(
        rects(&live, &["#d", "#dc"]),
        rects(&fresh, &["#d", "#dc"]),
        "closing details did not match a fresh document"
    );
}

#[test]
fn containment_comes_from_every_property_that_causes_it() {
    let inner = "<i style=\"display:block;width:50px;height:30px\"></i>";
    let boxed = |style: &str| format!("<div id=box style=\"{style}\">{inner}</div>");
    let flex = format!(
        "<div style=\"display:flex\">{}{}</div>",
        boxed("container-type:inline-size"),
        "<div id=next style=\"align-self:flex-start;width:10px;height:5px\"></div>"
    );
    let grid = format!(
        "<div style=\"display:grid;grid-template-columns:auto 1fr\">{}</div>",
        boxed("container-type:inline-size")
    );
    let cases = [
        (boxed("container-type:size"), 800.0, 0.0),
        (boxed("container-type:inline-size"), 800.0, 30.0),
        (boxed("container-type:inline-size;float:left"), 0.0, 30.0),
        (boxed("display:inline-block;container-type:size"), 0.0, 0.0),
        (flex.clone(), 0.0, 30.0),
        (grid, 0.0, 30.0),
        (
            boxed("display:inline-block;container-type:inline-size;min-width:20px"),
            20.0,
            30.0,
        ),
        (boxed("float:left;contain:inline-size"), 0.0, 30.0),
        (boxed("contain:strict"), 800.0, 0.0),
        (
            boxed("content-visibility:hidden;contain-intrinsic-size:70px 40px"),
            800.0,
            40.0,
        ),
        (
            boxed("display:inline-block;contain:size;contain-intrinsic-size:70px 40px"),
            70.0,
            40.0,
        ),
    ];
    for (body, width, height) in cases {
        let html = format!("<!DOCTYPE html><style>body{{margin:0}}</style>{body}");
        let dom = laid_out(&html);
        let got = rect(&dom, "#box");
        assert!(
            (got[2] - width).abs() < 0.01 && (got[3] - height).abs() < 0.01,
            "box size: got {got:?}, want {width}x{height}"
        );
    }
    let flex_html = format!("<!DOCTYPE html><style>body{{margin:0}}</style>{flex}");
    let flex_dom = laid_out(&flex_html);
    assert_eq!(
        rect(&flex_dom, "#next")[0],
        0.0,
        "next flex item starts at x 0"
    );
}

#[test]
fn default_summary_line_adds_the_details_label() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0;font:10px/10px monospace}</style>\
         <details id=a></details>",
    );
    let details_node = dom
        .resolve_node_id(query_selector_id(&dom, "#a"))
        .expect("details node");
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let details_box = find_box(boxes, details_node).expect("details box");
    let mut texts = Vec::new();
    let mut stack = vec![details_box];
    while let Some(id) = stack.pop() {
        if let Some(node) = boxes.get(id) {
            if let Some(text) = boxes.synthetic_text_of(id, node) {
                texts.push((text, id));
            }
        }
        stack.extend(boxes.children(id));
    }
    assert!(
        texts.iter().any(|(text, _)| *text == "Details"),
        "default summary has the label: {texts:?}"
    );
    let marker_box = texts
        .iter()
        .find(|(text, _)| *text != "Details")
        .expect("marker text")
        .1;
    let label_box = texts
        .iter()
        .find(|(text, _)| *text == "Details")
        .expect("label text")
        .1;
    let tree = doc.layout.fragments();
    let fragment_id = tree
        .fragments_for_node(details_node)
        .first()
        .copied()
        .expect("details fragment");
    let mut marker_width = 0.0;
    let mut total_width = 0.0;
    for line in tree.lines_for(tree.get(fragment_id).expect("details fragment")) {
        for item in tree.line_items(line) {
            if let LineItem::TextRun {
                generated_by,
                width,
                ..
            } = item
            {
                total_width += *width;
                if *generated_by == Some(marker_box) {
                    marker_width += *width;
                }
            }
        }
    }
    assert!(
        total_width > marker_width,
        "line {total_width} vs marker {marker_width}"
    );
    assert!(total_width > 0.0, "default summary line has text runs");
    assert_ne!(marker_box, label_box);
}

#[test]
fn toggling_offscreen_auto_to_visible_styles_and_lays_out_descendants() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}         #spacer{height:5000px}         #box{content-visibility:auto;contain-intrinsic-size:auto 40px}         .tall{height:90px}</style>         <div id=spacer></div>         <div id=box><div id=child class=tall></div></div>",
    );
    assert_rect(&dom, "#box", [0.0, 5000.0, 800.0, 40.0]);
    let box_id = query_selector_id(&dom, "#box");
    assert!(dom.set_attribute(box_id, "style", "content-visibility:visible"));
    dom.flush_styles();
    dom.resolve_layout();
    assert_rect(&dom, "#box", [0.0, 5000.0, 800.0, 90.0]);
    assert_rect(&dom, "#child", [0.0, 5000.0, 800.0, 90.0]);
}

#[test]
fn focusing_an_auto_container_directly_lays_it_out() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}         #spacer{height:5000px}         #box{content-visibility:auto;contain-intrinsic-size:auto 40px}         #child{height:110px}</style>         <div id=spacer></div>         <div id=box tabindex=0><div id=child></div></div>",
    );
    assert_rect(&dom, "#box", [0.0, 5000.0, 800.0, 40.0]);
    let box_id = query_selector_id(&dom, "#box");
    assert!(dom.set_focus(box_id));
    dom.resolve_layout();
    assert_rect(&dom, "#box", [0.0, 5000.0, 800.0, 110.0]);
}

#[test]
fn restyle_after_geometry_read_updates_materialized_descendant() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}         #spacer{height:5000px}         #box{content-visibility:auto;contain-intrinsic-size:auto 40px}         #child{height:60px}         body.big #child{height:130px}</style>         <div id=spacer></div>         <div id=box><div id=child></div></div>",
    );
    assert_rect(&dom, "#child", [0.0, 5000.0, 800.0, 60.0]);
    let body = query_selector_id(&dom, "body");
    assert!(dom.set_attribute(body, "class", "big"));
    dom.flush_styles();
    dom.resolve_layout();
    assert_rect(&dom, "#child", [0.0, 5000.0, 800.0, 130.0]);
}
