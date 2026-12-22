// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::wave_doc::WaveDoc;
use crate::DomHandle;
use wave_dom::NodeId;
use wave_layout::far_text::TEXT_BUDGET;
use wave_layout::fragment::{FragmentPayload, FragmentTree};
use wave_layout::FragmentId;

const PARAGRAPH_KINDS: usize = 8;

/// The inner scroller cases scroll this far, in this many steps.
const SCROLLER_CONTENT_PX: f64 = 17_000.0;
const SCROLLER_STEPS: u32 = 8;

/// A tall page whose paragraphs cover the inputs a rebuild has to replay: inline
/// boxes, percentage indents, justification, line clamping, bidi, inside markers,
/// preserved tabs and forced breaks, and one paragraph wrapped around a float.
pub(super) fn page(paragraphs: usize) -> String {
    let mut body = String::new();
    for i in 0..paragraphs {
        let words = "lorem ipsum dolor sit amet consectetur adipiscing elit ".repeat(3 + i % 5);
        let p = match i % PARAGRAPH_KINDS {
            0 => format!("<p id=p{i}>{words}<em>em {i}</em> <code>code</code> {words}</p>"),
            1 => format!(
                "<p id=p{i} class=indent>{words}<span class=ib></span> after the box \
                 <span id=s{i}>target span {i}</span> {words}</p>"
            ),
            2 => format!("<p id=p{i} class=clamp>{words}{words}{words}</p>"),
            3 => format!("<p id=p{i} dir=rtl>{words} <b>bold</b> {words}</p>"),
            4 => format!("<ul><li id=p{i} class=inside>{words}</li></ul>"),
            5 => format!("<pre id=p{i}>tab\there\tand\there<br>{words}</pre>"),
            6 => format!("<p id=p{i} class=right>{words}<sup>sup</sup> {words}</p>"),
            _ => format!("<p id=p{i} class=indent>{words}</p>"),
        };
        body.push_str(&p);
    }
    format!(
        r#"<!DOCTYPE html><html><head><style>
  body {{ margin: 8px; width: 600px; font: 16px/1.25 serif; }}
  .indent {{ text-indent: 7%; text-align: justify; }}
  .ib {{ display: inline-block; width: 37px; height: 23px; vertical-align: middle; }}
  .clamp {{ display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 2;
            overflow: hidden; }}
  .inside {{ list-style-position: inside; }}
  .right {{ text-align: right; text-align-last: center; }}
  .float {{ float: left; width: 120px; height: 60px; }}
</style></head><body>
<div class=float></div><p id=floated>{}</p>
<div style="display: flex"><p id=flexed class=indent>{measured}</p></div>
<p id=fit style="display: inline-block; width: fit-content">{measured}</p>
<table><tr><td id=cell class=indent>{measured}<span style="white-space: pre">a   b</span></td>
<td>other cell</td></tr></table>
<div style="position: relative"><p id=abs style="position: absolute; width: fit-content">
{measured}</p></div>
{body}
</body></html>"#,
        "wrapped beside the float ".repeat(12),
        measured = "measured then laid out ".repeat(9),
    )
}

pub(super) fn setup_with(html: &str, eviction: Option<f32>) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.doc_for_test()
        .borrow_mut()
        .layout
        .set_inline_eviction_enabled(eviction.is_some());
    dom.resolve_layout();
    dom
}

fn setup(eviction: Option<f32>, paragraphs: usize) -> DomHandle {
    setup_with(&page(paragraphs), eviction)
}

/// The same page loaded twice, first without eviction, then with it.
fn with_and_without_eviction(html: &str) -> (DomHandle, DomHandle) {
    (setup_with(html, None), setup_with(html, Some(2.0)))
}

fn walk_fragments(tree: &FragmentTree, id: FragmentId, out: &mut Vec<FragmentId>) {
    out.push(id);
    for child in tree.children(id) {
        walk_fragments(tree, child, out);
    }
}

fn all_fragments(tree: &FragmentTree) -> Vec<FragmentId> {
    let Some(root) = tree.root() else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    walk_fragments(tree, root, &mut ids);
    ids
}

fn is_inline_root_payload(payload: FragmentPayload) -> bool {
    matches!(
        payload,
        FragmentPayload::LineRange { .. } | FragmentPayload::EvictedInline { .. }
    )
}

fn inline_root_count(doc: &WaveDoc) -> usize {
    let tree = doc.layout.fragments();
    all_fragments(tree)
        .into_iter()
        .filter(|&id| {
            tree.get(id).is_some_and(|fragment| {
                fragment.node_id.is_some() && is_inline_root_payload(fragment.payload())
            })
        })
        .count()
}

fn evicted_count(doc: &WaveDoc) -> usize {
    let tree = doc.layout.fragments();
    all_fragments(tree)
        .into_iter()
        .filter(|&id| {
            tree.get(id).is_some_and(|fragment| {
                matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
            })
        })
        .count()
}

fn evicted_root_count(dom: &DomHandle) -> usize {
    let doc = dom.doc_for_test().borrow();
    evicted_count(&doc)
}

pub(super) fn is_evicted(dom: &DomHandle, id: &str) -> bool {
    let doc = dom.doc_for_test().borrow();
    let Some(node) = doc.dom.get_element_by_id(id) else {
        return false;
    };
    let tree = doc.layout.fragments();
    let Some(&frag_id) = tree.fragments_for_node(node).first() else {
        return false;
    };
    tree.get(frag_id)
        .is_some_and(|fragment| matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }))
}

fn has_line_range(dom: &DomHandle, id: &str) -> bool {
    let doc = dom.doc_for_test().borrow();
    let Some(node) = doc.dom.get_element_by_id(id) else {
        return false;
    };
    let tree = doc.layout.fragments();
    let Some(&frag_id) = tree.fragments_for_node(node).first() else {
        return false;
    };
    tree.get(frag_id)
        .is_some_and(|fragment| matches!(fragment.payload(), FragmentPayload::LineRange { .. }))
}

fn page_height(dom: &DomHandle) -> i32 {
    let html = dom.query_selector("html").expect("selector parses") as u32;
    dom.test_get_inline_aware_rect(html).3 as i32
}

fn fragment_boxes(doc: &WaveDoc) -> Vec<(Option<u32>, (f32, f32, f32, f32))> {
    let tree = doc.layout.fragments();
    all_fragments(tree)
        .into_iter()
        .filter_map(|id| {
            let fragment = tree.get(id)?;
            Some((
                fragment.node_id.map(NodeId::raw),
                (
                    fragment.border_rect.x,
                    fragment.border_rect.y,
                    fragment.border_rect.width,
                    fragment.border_rect.height,
                ),
            ))
        })
        .collect()
}

fn assert_boxes_match(keep: &DomHandle, evict: &DomHandle) {
    let left = {
        let doc = keep.doc_for_test().borrow();
        fragment_boxes(&doc)
    };
    let right = {
        let doc = evict.doc_for_test().borrow();
        fragment_boxes(&doc)
    };
    assert_eq!(left.len(), right.len(), "fragment count differs");
    for (left_item, right_item) in left.iter().zip(right.iter()) {
        let (left_node, left_rect) = left_item;
        let (right_node, right_rect) = right_item;
        assert_eq!(left_node, right_node, "fragment node differs");
        let close = (left_rect.0 - right_rect.0).abs() < 0.05
            && (left_rect.1 - right_rect.1).abs() < 0.05
            && (left_rect.2 - right_rect.2).abs() < 0.05
            && (left_rect.3 - right_rect.3).abs() < 0.05;
        assert!(
            close,
            "fragment rect differs: {left_rect:?} vs {right_rect:?}"
        );
    }
}

fn assert_scenes_match(keep: &DomHandle, evict: &DomHandle, scrolls: &[i32]) {
    for &scroll_y in scrolls {
        assert_eq!(
            keep.render_scene(0, scroll_y, 0, 0, false, true),
            evict.render_scene(0, scroll_y, 0, 0, false, true),
            "scene differs at scroll {scroll_y}"
        );
    }
}

fn assert_boxes_match_at_widths(
    keep: &DomHandle,
    evict: &DomHandle,
    widths: &[u32],
    stay_evicted: Option<&str>,
) {
    for &width in widths {
        for dom in [keep, evict] {
            dom.set_viewport(width, 600);
            dom.resolve_layout();
        }
        if let Some(id) = stay_evicted {
            assert!(
                is_evicted(evict, id),
                "{id} should stay evicted at {width}px"
            );
        }
        assert_boxes_match(keep, evict);
    }
}

#[test]
fn rebuilt_sideways_lr_margin_spacer_matches_live_layout() {
    let html = r#"<!DOCTYPE html><html><body style="margin:0">
        <div style="height:5000px"></div>
        <p id="p" style="margin:0;writing-mode:sideways-lr;direction:ltr;height:200px">
          <span style="margin-bottom:40px">hello</span>
        </p>
    </body></html>"#;
    let keep = setup_with(html, None);
    let evict = setup_with(html, Some(2.0));
    assert!(is_evicted(&evict, "p"), "the far paragraph starts evicted");
    let keep_p = keep.query_selector("#p").expect("selector parses") as u32;
    let evict_p = evict.query_selector("#p").expect("selector parses") as u32;
    let keep_span = keep.query_selector("#p span").expect("selector parses") as u32;
    let evict_span = evict.query_selector("#p span").expect("selector parses") as u32;
    let keep_rect = keep.test_get_inline_aware_rect(keep_span);
    assert!(
        keep_rect.2 > 0.0 && keep_rect.3 > 0.0,
        "precondition: the span has a box: {keep_rect:?}"
    );
    let p_y = keep.test_get_inline_aware_rect(keep_p).1 as i32;
    assert_scenes_match(&keep, &evict, &[p_y]);
    assert!(
        has_line_range(&evict, "p"),
        "painting must reshape the root"
    );
    let evict_rect = evict.test_get_inline_aware_rect(evict_span);
    assert_eq!(
        keep_rect, evict_rect,
        "the rebuilt root differs from a live layout"
    );
}

#[test]
fn rebuilt_cells_and_sticky_boxes_match_live_layout() {
    let html = "<!DOCTYPE html><style>body { margin: 0; font: 16px/20px serif }\
        td { height: 90px; border: 1px solid } #pin { position: sticky; top: 0; padding: 5px 60px }\
        th { position: sticky; top: 0 } p { overflow-wrap: break-word; white-space: pre-wrap }\
        </style><div style='height: 5000px'></div><table style='width: 500px'><tr>\
        <th id=head>a sticky <u>head</u> cell<th>b<tr><td id=cell>some words in a <u>cell</u>\
        <td style='width: 400px'>c</table><div id=pin style='width: 200px'>text in a padded \
        <u>sticky</u> box</div><p id=words style='width: 60px'>incomprehensible\nwords</p>\
        <div style='height: 900px'></div>";
    let keep = setup_with(html, None);
    let evict = setup_with(html, Some(2.0));
    assert!(is_evicted(&evict, "cell") && is_evicted(&evict, "words"));
    assert_scenes_match(&keep, &evict, &[4990, 5200]);
    assert_eq!(evicted_root_count(&evict), 0);
    for selector in [
        "#head", "#head u", "#cell", "#cell u", "#pin", "#pin u", "#words",
    ] {
        let rects = [&keep, &evict].map(|dom| {
            let node = dom.query_selector(selector).expect("selector parses");
            dom.test_client_rects(node as u32)
        });
        assert_eq!(rects[0], rects[1], "{selector}");
    }
}

#[test]
fn rebuilt_layouts_reproduce_their_lines_and_glyphs() {
    let keep = setup_with(&page(24), None);
    let evict = setup_with(&page(24), Some(2.0));
    assert!(
        is_evicted(&evict, "p23"),
        "precondition: the last paragraph starts evicted"
    );
    for id in ["p0", "p5", "p12", "p23"] {
        let selector = format!("#{id}");
        let keep_id = keep.query_selector(&selector).expect("selector parses") as u32;
        let evict_id = evict.query_selector(&selector).expect("selector parses") as u32;
        let y = keep.test_get_inline_aware_rect(keep_id).1 as i32;
        assert_scenes_match(&keep, &evict, &[y]);
        assert!(
            has_line_range(&evict, id),
            "{id} did not reshape when painted"
        );
        assert_eq!(
            keep.test_get_inline_aware_rect(keep_id),
            evict.test_get_inline_aware_rect(evict_id),
            "rect differs for {id}"
        );
    }
}

#[test]
fn offscreen_layouts_are_evicted_without_changing_paint_or_geometry() {
    let keep = setup(None, 120);
    let evict = setup(Some(2.0), 120);
    let (total, far) = {
        let doc = evict.doc_for_test().borrow();
        (inline_root_count(&doc), evicted_count(&doc))
    };
    assert!(
        far > total / 2,
        "a resolve at the top should evict most of a long page ({far} of {total})"
    );
    assert_eq!(evicted_root_count(&keep), 0);

    let height = page_height(&keep);
    assert!(
        is_evicted(&evict, "p119"),
        "precondition: the bottom starts evicted"
    );
    assert_scenes_match(&keep, &evict, &[0, height / 3, height / 2, height - 600]);
    assert!(
        !is_evicted(&evict, "p119"),
        "painting the bottom rebuilds it"
    );

    for i in (1..120).step_by(PARAGRAPH_KINDS * 3) {
        let span = format!("#s{i}");
        let paragraph = format!("#p{i}");
        let p_id = keep.query_selector(&paragraph).expect("selector parses") as u32;
        let y = keep.test_get_inline_aware_rect(p_id).1 as i32;
        assert_scenes_match(&keep, &evict, &[y]);
        let a =
            keep.test_get_inline_aware_rect(
                keep.query_selector(&span).expect("selector parses") as u32
            );
        let b = evict.test_get_inline_aware_rect(
            evict.query_selector(&span).expect("selector parses") as u32,
        );
        assert!(a.2 > 0.0, "precondition: {span} has a box");
        assert_eq!(a, b, "{span} geometry differs after eviction");
    }
}

#[test]
fn width_changes_match_a_document_that_never_evicts() {
    let html = page(120).replace("width: 600px;", "");
    let (keep, evict) = with_and_without_eviction(&html);
    let far = {
        let doc = evict.doc_for_test().borrow();
        evicted_count(&doc)
    };
    assert!(
        far > 60,
        "precondition: most of the page is evicted ({far})"
    );

    for width in [530, 140, 700] {
        evict.set_viewport(width, 600);
        evict.resolve_layout();
        keep.set_viewport(width, 600);
        keep.resolve_layout();
        assert_boxes_match(&keep, &evict);
        assert!(
            is_evicted(&evict, "p119"),
            "the far paragraph stays evicted at {width}px"
        );
    }
    let height = page_height(&keep);
    assert_scenes_match(&keep, &evict, &[0, height / 2, height - 600]);
}

#[test]
fn quirks_width_changes_match_a_document_that_never_evicts() {
    let html = page(120)
        .replace("<!DOCTYPE html>", "")
        .replace("width: 600px;", "");
    let (keep, evict) = with_and_without_eviction(&html);
    assert!(is_evicted(&evict, "p62"), "a far quirks paragraph evicts");

    for width in [530, 140, 700] {
        evict.set_viewport(width, 600);
        evict.resolve_layout();
        keep.set_viewport(width, 600);
        keep.resolve_layout();
        assert_boxes_match(&keep, &evict);
    }
    let height = page_height(&keep);
    assert_scenes_match(&keep, &evict, &[height - 600]);
}

#[test]
fn restyling_an_evicted_paragraph_lays_out_the_new_style() {
    let (keep, evict) = with_and_without_eviction(&page(120));
    for id in ["p60", "p64", "p72"] {
        assert!(is_evicted(&evict, id), "precondition: {id} is evicted");
    }

    let restyle = |dom: &DomHandle| {
        let rect =
            |selector: &str| dom.test_bounding_rect(dom.query_selector(selector).unwrap() as u32);
        let reshape = || {
            for selector in ["#p60", "#p64", "#p72"] {
                let id = dom.query_selector(selector).unwrap() as u32;
                let y = dom.test_get_inline_aware_rect(id).1 as i32;
                dom.render_scene(0, y, 0, 0, false, true);
            }
        };
        reshape();
        let before = [rect("#p60"), rect("#p64 em"), rect("#p72 em")];
        for (selector, style) in [
            ("#p60", "white-space: nowrap"),
            ("#p64 em", "padding: 0 200px"),
            ("#p72 em", "border: 6px solid red"),
        ] {
            let id = dom.query_selector(selector).unwrap() as u32;
            assert!(dom.set_attribute(id, "style", style));
        }
        dom.resolve_layout();
        reshape();
        let after = [rect("#p60"), rect("#p64 em"), rect("#p72 em")];
        assert!(
            after[0].3 < before[0].3,
            "nowrap is one line: {:?} -> {:?}",
            before[0],
            after[0]
        );
        assert!(
            after[1].2 > before[1].2,
            "padding widens the span: {:?} -> {:?}",
            before[1],
            after[1]
        );
        assert!(
            after[2].2 > before[2].2,
            "border widens the span: {:?} -> {:?}",
            before[2],
            after[2]
        );
        after
    };
    assert_eq!(restyle(&keep), restyle(&evict));
    assert_boxes_match(&keep, &evict);
    let height = page_height(&keep);
    assert_scenes_match(&keep, &evict, &[height - 600]);
}

/// The fidelity page plus paragraphs holding absolutely positioned boxes whose
/// static position comes from their line.
fn annotated_page() -> String {
    let words = "lorem ipsum dolor sit amet consectetur adipiscing elit ".repeat(4);
    let annotated: String = (0..40)
        .map(|i| {
            format!(
                "<p id=o{i} class=rel><a class=self href=#o{i}>§</a>{words}\
                 <span class=anno>note {i}</span>{words}<b class=pin></b> end</p>"
            )
        })
        .collect();
    page(120)
        .replace("width: 600px;", "")
        .replace(
            "</style>",
            ".rel { position: relative; }\n\
             .anno { position: absolute; display: block; right: 0.3em; top: 0.2em; }\n\
             .self { position: absolute; top: 0; left: -2.5em; }\n\
             .pin { position: absolute; right: 4px; top: auto; width: 3px; height: 3px; }\n</style>",
        )
        .replace(
            "</body>",
            &format!("{annotated}<p id=static>{words}<i class=static>s</i>{words}</p></body>"),
        )
}

#[test]
fn width_changes_place_absolute_boxes_of_evicted_roots() {
    let (keep, evict) = with_and_without_eviction(&annotated_page());
    assert!(
        is_evicted(&evict, "o39"),
        "a root with placeable boxes evicts"
    );
    for width in [530, 140, 700] {
        evict.set_viewport(width, 600);
        evict.resolve_layout();
        assert!(
            is_evicted(&evict, "o39"),
            "the root stays evicted at {width}px"
        );
        keep.set_viewport(width, 600);
        keep.resolve_layout();
        assert_boxes_match(&keep, &evict);
    }
    let height = page_height(&keep);
    assert_scenes_match(&keep, &evict, &[height - 600]);
}

#[test]
fn block_level_absolute_box_without_block_inset_matches_live_layout() {
    let html = annotated_page().replace("right: 0.3em; top: 0.2em;", "right: 0.3em;");
    let (keep, evict) = with_and_without_eviction(&html);
    assert!(
        is_evicted(&evict, "o39"),
        "precondition: the far root is evicted"
    );
    let height = page_height(&keep);
    assert_scenes_match(&keep, &evict, &[height - 600]);
    assert_boxes_match(&keep, &evict);
}

/// Roots with absolutely positioned boxes at their static inline position, at four
/// alignment inputs: an IDL pre block, plain, RTL and centred text.
fn static_offset_page() -> String {
    let words = "lorem ipsum dolor sit amet consectetur adipiscing elit ".repeat(4);
    let statics: String = (0..40)
        .map(|i| match i % 4 {
            0 => format!(
                "<pre id=st{i}><code class=idl>interface I{i} {{\n  attribute long a;\n}};</code></pre>"
            ),
            1 => format!("<p id=st{i}>{words}<i class=static>s</i>{words}</p>"),
            2 => format!("<p id=st{i} dir=rtl>{words}<i class=static>s</i> {words}</p>"),
            _ => format!("<p id=st{i} class=center>{words}<i class=static>s</i>{words}</p>"),
        })
        .collect();
    page(120)
        .replace("width: 600px;", "")
        .replace(
            "</style>",
            "pre, p { position: relative; }\n\
             code.idl::before { content: 'IDL'; position: absolute; top: auto; \
             margin: -0.7em 0 0 -3.75em; width: 1.5em; }\n\
             .static { position: absolute; }\n\
             .center { text-align: center; }\n</style>",
        )
        .replace("</body>", &format!("{statics}</body>"))
}

/// The far roots of `static_offset_page` that the scan evicts at the top.
const FAR_STATIC_ROOTS: [&str; 4] = ["st36", "st37", "st38", "st39"];

/// The fixture laid out twice: once with eviction off, once evicting far roots.
fn static_offset_pair() -> (DomHandle, DomHandle) {
    let html = static_offset_page();
    (setup_with(&html, None), setup_with(&html, Some(2.0)))
}

/// Dirties `roots` on both documents, so the next resolve re-collects them.
fn dirty_roots(keep: &DomHandle, evict: &DomHandle, roots: &[&str]) {
    for dom in [keep, evict] {
        for id in roots {
            let root = dom.query_selector(&format!("#{id}")).unwrap() as u32;
            assert!(dom.set_attribute(root, "style", "padding-bottom: 1px"));
        }
    }
}

#[test]
fn evicted_roots_place_boxes_at_their_static_inline_position() {
    let (keep, evict) = static_offset_pair();
    for id in FAR_STATIC_ROOTS {
        assert!(
            is_evicted(&evict, id),
            "{id} evicts with its static offsets"
        );
    }
    assert_boxes_match(&keep, &evict);
}

#[test]
fn same_width_relayout_places_static_boxes_from_recorded_offsets() {
    let (keep, evict) = static_offset_pair();
    dirty_roots(&keep, &evict, &FAR_STATIC_ROOTS);

    evict.resolve_layout();
    keep.resolve_layout();
    for id in FAR_STATIC_ROOTS {
        assert!(is_evicted(&evict, id), "{id} stays evicted");
    }
    assert_boxes_match(&keep, &evict);
}

#[test]
fn new_alignment_inputs_rebuild_static_box_offsets() {
    let (keep, evict) = static_offset_pair();
    for width in [530, 140, 700] {
        evict.set_viewport(width, 600);
        evict.resolve_layout();
        keep.set_viewport(width, 600);
        keep.resolve_layout();
        assert_boxes_match(&keep, &evict);
    }
    let height = page_height(&keep);
    assert_scenes_match(&keep, &evict, &[height - 600]);
}

/// A page of fractional-width table cells, whose content slots round.
fn rounded_cell_page() -> String {
    let mut body = String::new();
    for i in 0..160 {
        let pad = 3.37 + (i % 7) as f32 * 1.13;
        body.push_str(&format!(
            "<table style=\"border-spacing: 1.3px; width: {:.2}%\"><tr>\
             <td style=\"padding: 0 {pad}px\">{}</td><td>{}</td><td>cell {i}</td></tr></table>",
            61.7 + (i % 9) as f32 * 3.9,
            "words that wrap in a cell ".repeat(1 + i % 4),
            "more words ".repeat(2 + i % 3),
        ));
    }
    format!(
        "<!DOCTYPE html><html><head><style>body {{ margin: 7.7px; font: 16px/1.25 serif; }}\
         </style></head><body><div style=\"display: flow-root; padding: 0 1.9px\">{body}</div>\
         </body></html>"
    )
}

#[test]
fn rounded_content_slots_do_not_count_as_floats() {
    let (keep, evict) = with_and_without_eviction(&rounded_cell_page());
    for width in [613, 800] {
        evict.set_viewport(width, 600);
        evict.resolve_layout();
        keep.set_viewport(width, 600);
        keep.resolve_layout();
        assert_boxes_match(&keep, &evict);
    }
}

#[test]
fn editing_an_evicted_paragraph_lays_out_the_new_text() {
    let keep = setup(None, 120);
    let evict = setup(Some(2.0), 120);
    let edit = |dom: &DomHandle| {
        let p = dom.query_selector("#p119").unwrap() as u32;
        let text = dom.child_ids(p)[0];
        assert!(dom.set_node_text(text, &"replacement words ".repeat(40)));
        dom.resolve_layout();
        dom.test_bounding_rect(p)
    };
    assert!(
        is_evicted(&evict, "p119"),
        "precondition: the last paragraph is evicted"
    );
    assert_eq!(edit(&keep), edit(&evict));
    assert_boxes_match(&keep, &evict);
    let height = page_height(&keep);
    assert_scenes_match(&keep, &evict, &[height - 600]);
}

/// An evicted inline root with horizontal inline margins rebuilds the exact same
/// margin offsets and span rect as a non-evicted root.
#[test]
fn evicted_inline_margin_offsets_match_without_eviction() {
    let html = r#"<!DOCTYPE html><html><head><style>
      body { margin: 0; font: 16px monospace; }
      #spacer { height: 5000px; }
      #s { margin-left: 50px; }
    </style></head><body>
      <div id="spacer"></div>
      <p id="far">xx<span id="s">yy</span> zz</p>
    </body></html>"#;
    let (keep, evict) = with_and_without_eviction(html);
    assert!(
        is_evicted(&evict, "far"),
        "precondition: #far below 5000px spacer must be evicted"
    );
    let far_id = keep.query_selector("#far").unwrap() as u32;
    let far_y = keep.test_get_inline_aware_rect(far_id).1 as i32;
    assert_scenes_match(&keep, &evict, &[far_y]);
    assert!(
        has_line_range(&evict, "far"),
        "painting must reshape the far paragraph"
    );
    let s_keep = keep.query_selector("#s").unwrap() as u32;
    let s_evict = evict.query_selector("#s").unwrap() as u32;
    let rect_keep = keep.test_get_inline_aware_rect(s_keep);
    let rect_evict = evict.test_get_inline_aware_rect(s_evict);
    assert!(
        rect_keep.0 >= 50.0,
        "precondition: margin-left must shift #s: {rect_keep:?}"
    );
    assert_eq!(
        rect_keep, rect_evict,
        "evicted inline margin rect must match non-evicted rect"
    );
}

fn assert_first_pass_keeps_roots_near_the_viewport(paragraphs: usize) {
    let keep = setup(None, paragraphs);
    let evict = setup(Some(2.0), paragraphs);
    assert_eq!(evicted_root_count(&keep), 0, "precondition: eager shaping");
    assert!(!is_evicted(&evict, "p0"), "the first paint needs p0 shaped");
    let last = format!("p{}", paragraphs - 1);
    assert!(is_evicted(&evict, &last), "far roots are evicted");
    assert!(
        !is_evicted(&evict, "floated"),
        "lines shaped by a float stay live"
    );
    assert_boxes_match(&keep, &evict);
    assert_scenes_match(&keep, &evict, &[0]);
}

#[test]
fn the_first_pass_keeps_only_roots_near_the_viewport() {
    assert_first_pass_keeps_roots_near_the_viewport(120);
    let keep = setup(None, 120);
    let evict = setup(Some(2.0), 120);
    assert_boxes_match(&keep, &evict);
}

#[test]
fn a_first_pass_longer_than_its_window_keeps_only_roots_near_the_viewport() {
    assert_first_pass_keeps_roots_near_the_viewport(2600);
}

#[test]
fn a_flex_measure_evicts_roots_before_the_final_layout() {
    let html = page(2600)
        .replacen(
            "<body>",
            "<body><div style=\"display: flex\"><div style=\"flex: 1 1 66%; overflow: hidden\">",
            1,
        )
        .replacen("</body>", "</div></div></body>", 1);
    let keep = setup_with(&html, None);
    let evict = setup_with(&html, Some(2.0));
    assert_boxes_match(&keep, &evict);
    assert_scenes_match(&keep, &evict, &[0]);
}

#[test]
fn reshaping_a_root_does_not_materialize_the_rest() {
    let dom = setup(Some(2.0), 120);
    assert!(
        is_evicted(&dom, "p30") && is_evicted(&dom, "p119"),
        "precondition: far paragraphs start evicted"
    );
    let p30 = dom.query_selector("#p30").expect("selector parses") as u32;
    let y = dom.test_get_inline_aware_rect(p30).1;
    dom.set_page_scroll(0.0, y as f64);
    let reshaped = {
        let mut doc = dom.doc_for_test().borrow_mut();
        let WaveDoc {
            dom: document,
            layout,
            text,
            ..
        } = &mut *doc;
        layout.ensure_visible_inline_shaped(document, text)
    };
    assert!(reshaped > 0, "the visible paragraph must reshape");
    assert!(has_line_range(&dom, "p30"), "p30 must be shaped");
    assert!(is_evicted(&dom, "p119"), "a far paragraph stays evicted");
}

#[test]
fn printing_releases_far_rebuilt_layouts_before_returning() {
    let dom = setup(Some(2.0), 120);
    assert!(is_evicted(&dom, "p112"));
    let pdf = dom.record_pdf_scenes(400, 300, 10, 10, 10, 10);
    assert!(!pdf.is_empty(), "the fixture must produce PDF scenes");
    assert!(
        is_evicted(&dom, "p112"),
        "printing must not retain offscreen shaped text on an idle document"
    );
}

#[test]
fn scrolling_through_clipped_strips_matches_a_document_that_never_evicts() {
    let keep = setup_with(&page(240), None);
    let evict = setup_with(&page(240), Some(2.0));
    let height = page_height(&keep);
    assert!(
        is_evicted(&evict, "p239"),
        "precondition: the bottom starts evicted"
    );
    assert!(
        !keep
            .render_scene_clip(0, 0, 800, 600, false, true, false)
            .is_empty(),
        "precondition: the top strip renders"
    );
    assert!(!is_evicted(&evict, "p0"), "precondition: the top is shaped");
    for step in 1..=8 {
        let y = (height - 600) * step / 8;
        let expected = keep.render_scene_clip(0, y, 800, 600, false, true, false);
        let actual = evict.render_scene_clip(0, y, 800, 600, false, true, false);
        assert!(!actual.is_empty(), "the strip at {y} renders");
        assert_eq!(actual, expected, "strip at {y} differs");
    }
    assert!(
        has_line_range(&evict, "p239"),
        "scrolling to the bottom reshapes the last paragraph"
    );
}

const LONG_PAGE: usize = 600;
/// What one frame can add to the text that a page keeps before the next one drops some.
/// The text around the screen is much less.
const FRAME_SLACK: usize = 512 * 1024;

fn text_bytes(dom: &DomHandle) -> usize {
    let doc = dom.doc_for_test().borrow();
    doc.layout.fragments().text_bytes()
}

#[test]
fn scrolling_down_and_up_a_long_page_keeps_few_lines_and_paints_the_same() {
    const STOPS: i32 = 40;
    let (keep, evict) = with_and_without_eviction(&page(LONG_PAGE));
    let all = text_bytes(&keep);
    assert!(all > 2 * TEXT_BUDGET, "the page has only {all} bytes");
    let end = page_height(&keep) - 600;
    for stop in (0..=STOPS).chain((0..STOPS).rev()) {
        assert_scenes_match(&keep, &evict, &[end * stop / STOPS]);
        let kept = text_bytes(&evict);
        assert!(kept <= TEXT_BUDGET + FRAME_SLACK, "{kept} bytes at {stop}");
        assert!(stop < STOPS || is_evicted(&evict, "p0"), "the top is far");
    }
    assert!(has_line_range(&evict, "p0"));
    assert_boxes_match(&keep, &evict);
}

#[test]
fn captures_far_away_leave_the_lines_that_are_on_screen() {
    let (keep, evict) = with_and_without_eviction(&page(LONG_PAGE));
    let height = page_height(&keep);
    for y in (0..height).step_by(600) {
        evict.render_scene_clip(0, y, 800, 600, false, true, false);
        assert!(has_line_range(&evict, "p0"), "after the capture at {y}");
    }
    assert!(
        is_evicted(&evict, "p300"),
        "a capture in the middle is gone"
    );
}

#[test]
fn a_capture_taller_than_the_shaped_rows_has_all_of_its_text() {
    let (keep, evict) = with_and_without_eviction(&page(120));
    for y in [0, 3000] {
        let [want, got] =
            [&keep, &evict].map(|dom| dom.render_scene_clip(0, y, 800, 2560, false, true, true));
        assert!(
            !want.is_empty() && want == got,
            "the capture at {y} differs"
        );
    }
}

/// Scrolls `#box` down by an eighth of its content per step, by either path.
fn assert_inner_scroll_matches_without_eviction(scroll: impl Fn(&DomHandle, u32, f64)) {
    let paragraphs: String = (0..240)
        .map(|i| format!("<p id=q{i}>{}</p>", "words inside a scroller ".repeat(8)))
        .collect();
    let html = format!(
        "<!DOCTYPE html><body style=\"margin: 0; font: 16px/1.25 serif\">\
         <div id=box style=\"height: 600px; width: 600px; overflow: auto\">{paragraphs}</div>"
    );
    let keep = setup_with(&html, None);
    let dom = setup_with(&html, Some(2.0));
    assert!(!is_evicted(&dom, "q0"), "precondition: the top is shaped");
    assert!(
        is_evicted(&dom, "q239"),
        "precondition: the bottom is evicted"
    );
    assert_scenes_match(&keep, &dom, &[0]);
    let scroller = dom.query_selector("#box").expect("query parses") as u32;
    let keep_scroller = keep.query_selector("#box").expect("query parses") as u32;
    for step in 1..=SCROLLER_STEPS {
        let y = SCROLLER_CONTENT_PX * f64::from(step) / f64::from(SCROLLER_STEPS);
        scroll(&dom, scroller, y);
        scroll(&keep, keep_scroller, y);
        assert_scenes_match(&keep, &dom, &[0]);
    }
    let scrolled = {
        let doc = dom.doc_for_test().borrow();
        let node = doc
            .dom
            .query_selector(doc.dom.root(), "#box")
            .expect("selector parses")
            .expect("the scroller");
        let tree = doc.layout.fragments();
        let frag = tree
            .fragments_for_node(node)
            .first()
            .copied()
            .expect("scroller fragment");
        doc.layout.scroll().get(frag).y
    };
    assert!(
        scrolled > 15_000.0,
        "precondition: the box scrolled ({scrolled})"
    );
    let visible = (0..240)
        .find(|&i| {
            let id = dom
                .query_selector(&format!("#q{i}"))
                .expect("selector parses") as u32;
            let (_, y, _, h) = dom.test_get_inline_aware_rect(id);
            y < scrolled + 600.0 && y + h > scrolled
        })
        .expect("a paragraph is visible");
    let id = format!("q{visible}");
    assert!(
        has_line_range(&dom, &id),
        "{id} should be reshaped when scrolled into view"
    );
}

#[test]
fn setting_an_inner_scroll_offset_matches_without_eviction() {
    assert_inner_scroll_matches_without_eviction(|dom, scroller, y| {
        assert!(dom.write_scroll_offset(scroller, 0.0, y).is_some());
    });
}

#[test]
fn scrolling_an_inner_scroller_by_a_delta_matches_without_eviction() {
    assert_inner_scroll_matches_without_eviction(|dom, scroller, _| {
        dom.scroll_node_by(scroller, 0.0, 2_200.0);
    });
}

#[test]
fn evicted_shrink_to_fit_roots_measure_the_same_boxes() {
    let fitted: String = (0..40)
        .map(|i| {
            let pin = if i % 2 == 0 {
                "<b style=\"position:absolute;right:4px\">pin</b>"
            } else {
                ""
            };
            format!("<p id=c{i} style=\"width: fit-content;position:relative\">box {i} sized to its content{pin}</p>")
        })
        .collect();
    let html = page(120)
        .replace("width: 600px;", "")
        .replace("</body>", &format!("{fitted}</body>"));
    let (keep, evict) = with_and_without_eviction(&html);
    assert!(
        is_evicted(&evict, "c39"),
        "precondition: the boxes start evicted"
    );
    for width in [530, 700] {
        evict.set_viewport(width, 600);
        evict.resolve_layout();
        assert!(
            is_evicted(&evict, "c39"),
            "the boxes stay evicted at {width}px"
        );
        keep.set_viewport(width, 600);
        keep.resolve_layout();
        assert_boxes_match(&keep, &evict);
    }
}

#[test]
fn printing_evicted_roots_matches_printing_live_ones() {
    let keep = setup(None, 120);
    let evict = setup(Some(2.0), 120);
    for dom in [&keep, &evict] {
        dom.set_media_type("print");
    }
    let pdf = |dom: &DomHandle| dom.record_pdf_scenes(400, 300, 10, 10, 10, 10);
    let expected = pdf(&keep);
    assert!(!expected.is_empty(), "the fixture must produce PDF scenes");
    assert_eq!(pdf(&evict), expected);
}

#[test]
fn a_failed_print_does_not_keep_its_rows_shaped() {
    let dom = setup(Some(2.0), 120);
    assert!(
        is_evicted(&dom, "p119"),
        "precondition: the bottom starts evicted"
    );

    // Holding the font borrow makes the print fail part way through.
    let fonts = dom.rbi_font_bytes.borrow_mut();
    assert!(dom.record_pdf_scenes(400, 300, 10, 10, 10, 10).is_empty());
    drop(fonts);
    assert!(
        is_evicted(&dom, "p119"),
        "failed printing releases shaped text"
    );
    assert!(
        dom.doc_for_test()
            .borrow()
            .layout
            .inline_keep_extent()
            .is_none(),
        "the failed print released its keep extent"
    );
    let p119 = dom.query_selector("#p119").expect("selector parses") as u32;
    let y = dom.test_get_inline_aware_rect(p119).1 as i32;
    dom.render_scene(0, y, 0, 0, false, true);
    assert!(
        has_line_range(&dom, "p119"),
        "painting the bottom rebuilds it"
    );
    dom.doc_for_test().borrow_mut().resolve_layout_full(0.0);
    dom.layout_dirty.set(false);
    assert!(
        is_evicted(&dom, "p119"),
        "the next layout pass evicts the far root again"
    );
}

/// The fidelity page plus a paragraph whose absolutely positioned pin loses its
/// horizontal inset.
fn pinned_page() -> String {
    let annotated: String = (0..40)
        .map(|i| {
            format!(
                "<p id=o{i} class=rel>words before the pin \
                 <b id=pin{i} style=\"position:absolute;right:4px\">pin</b> after</p>"
            )
        })
        .collect();
    page(120)
        .replace("</style>", ".rel { position: relative; }</style>")
        .replace("</body>", &format!("{annotated}</body>"))
}

#[test]
fn removing_an_absolute_inset_rebuilds_the_static_inline_position() {
    let (keep, evict) = with_and_without_eviction(&pinned_page());
    assert!(is_evicted(&evict, "o39"), "the pin initially has an inset");
    for dom in [&keep, &evict] {
        let pin = dom.query_selector("#pin39").unwrap() as u32;
        assert!(dom.set_attribute(pin, "style", "position:absolute;right:auto"));
        dom.resolve_layout();
    }
    assert_boxes_match(&keep, &evict);
}

#[test]
fn a_zero_height_viewport_lays_out_and_reshapes_visible_roots() {
    let dom = DomHandle::new(&page(2600), "https://test.example/");
    dom.set_viewport(800, 0);
    dom.doc_for_test()
        .borrow_mut()
        .layout
        .set_inline_eviction_enabled(true);
    dom.resolve_layout();
    let total = {
        let doc = dom.doc_for_test().borrow();
        inline_root_count(&doc)
    };
    assert!(total > 256, "the layout pass must visit many roots");
    let p0 = dom.query_selector("#p0").expect("selector parses") as u32;
    let y = dom.test_get_inline_aware_rect(p0).1;
    dom.set_page_scroll(0.0, y as f64);
    let reshaped = {
        let mut doc = dom.doc_for_test().borrow_mut();
        let WaveDoc {
            dom: document,
            layout,
            text,
            ..
        } = &mut *doc;
        layout.ensure_visible_inline_shaped(document, text)
    };
    assert!(
        reshaped > 0,
        "visible roots reshape with a zero-height viewport"
    );
    assert!(
        has_line_range(&dom, "p0"),
        "the first paragraph must be shaped"
    );
}

#[test]
fn roots_in_the_keep_extent_stay_shaped_until_it_is_cleared() {
    let dom = DomHandle::new(&page(2600), "https://test.example/");
    dom.set_viewport(800, 600);
    let set_keep_extent = |extent: Option<(f32, f32)>| {
        dom.doc_for_test()
            .borrow_mut()
            .layout
            .set_inline_keep_extent(extent)
    };
    set_keep_extent(Some((0.0, f32::MAX)));
    dom.resolve_layout();
    assert_eq!(
        evicted_root_count(&dom),
        0,
        "the pass evicted a root in the extent"
    );
    dom.render_scene(0, 0, 0, 0, false, true);
    assert_eq!(
        evicted_root_count(&dom),
        0,
        "a scan evicted a root in the extent"
    );
    set_keep_extent(None);
    dom.doc_for_test().borrow_mut().resolve_layout_full(0.0);
    dom.layout_dirty.set(false);
    assert!(
        evicted_root_count(&dom) > 0,
        "clearing the extent evicts far roots"
    );
}

#[test]
fn inflow_inline_boxes_match_live_layout_across_resizes() {
    let words = "token alpha beta gamma delta epsilon zeta ";
    let fixed: String = (0..40)
        .map(|i| {
            format!(
                "<p id=ib{i} class=ibp>{words}<span class=chip>t{i}</span> \
                 {words}<span class=toggle></span> end {i}</p>"
            )
        })
        .collect();
    let html = page(120)
        .replace("width: 600px;", "")
        .replace(
            "</style>",
            ".ibp { text-align: left; text-indent: 12px; }\n\
             .chip { display: inline-block; width: 24px; height: 22px; vertical-align: baseline; }\n\
             .toggle { display: inline-block; width: 18px; height: 0px; vertical-align: baseline; }\n\
             .pct { display: inline-block; width: 20%; height: 18px; vertical-align: middle; }\n\
             </style>",
        )
        .replace(
            "</body>",
            &format!("{fixed}<p id=ibpct class=ibp>before <span class=pct></span> after</p></body>"),
        );
    let (keep, evict) = with_and_without_eviction(&html);
    assert!(
        is_evicted(&evict, "ib39"),
        "precondition: fixed in-flow inline-box root evicts"
    );
    assert!(
        is_evicted(&evict, "ibpct"),
        "precondition: percentage in-flow inline-box root evicts"
    );
    assert_boxes_match_at_widths(&keep, &evict, &[530, 140, 700], Some("ib39"));
    let height = page_height(&keep);
    assert_scenes_match(&keep, &evict, &[0, height / 2, height - 600]);
}

#[test]
fn fixed_inline_margin_spacers_invalidate_on_style_change() {
    let body: String = (0..120)
        .map(|i| {
            format!(
                "<p id=m{i} style=\"position:relative\">lead \
                 <span id=ms{i} style=\"margin-left:14px;margin-right:10px\">term {i}</span> \
                 <span style=\"position:absolute;top:0;right:0\">tag</span> \
                 trailing words that wrap across lines in a narrow viewport</p>"
            )
        })
        .collect();
    let html =
        format!("<!DOCTYPE html><html><body style=\"margin:0;width:400px\">{body}</body></html>");
    let (keep, evict) = with_and_without_eviction(&html);
    assert!(
        is_evicted(&evict, "m119"),
        "far margin-spacer root with abspos should evict"
    );

    assert_boxes_match_at_widths(&keep, &evict, &[300, 500, 400], Some("m119"));

    for dom in [&keep, &evict] {
        let span = dom.query_selector("#ms119").unwrap() as u32;
        assert!(dom.set_attribute(span, "style", "margin-left:140px;margin-right:10px"));
        dom.resolve_layout();
    }
    assert_boxes_match(&keep, &evict);
}

#[test]
fn percentage_inline_margin_spacers_match_live_layout() {
    let body: String = (0..120)
        .map(|i| {
            format!(
                "<p id=pm{i} style=\"position:relative\">lead \
                 <span style=\"margin-left:20%\">pct {i}</span> \
                 <span style=\"position:absolute;top:0;right:0\">tag</span> \
                 trailing words that wrap across lines</p>\
                 <p id=pm_plain{i}>lead <span style=\"margin-left:40%\">pct {i}</span> \
                 trailing words that wrap across lines</p>"
            )
        })
        .collect();
    let html = format!("<!DOCTYPE html><html><body style=\"margin:0\">{body}</body></html>");
    let (keep, evict) = with_and_without_eviction(&html);
    assert!(
        is_evicted(&evict, "pm_plain119"),
        "percentage-margin-only far root evicts"
    );
    assert_boxes_match_at_widths(&keep, &evict, &[300, 600], None);
}

#[test]
fn inflow_inline_boxes_in_flex_stay_evicted_on_resize() {
    let items: String = (0..40)
        .map(|i| {
            format!(
                "<div style=\"display:flex\"><p id=fc{i} style=\"flex:1;height:60px;margin:0\">lead \
                 <span style=\"margin:0 8px\">m{i}</span> \
                 <span style=\"display:inline-block;width:24px;height:18px\">b</span> \
                 tail {i} words that wrap when narrow</p></div>"
            )
        })
        .collect();
    let html = page(120).replace("width: 600px;", "").replace(
        "</body>",
        &format!(
            "{items}<div style=\"display:flex\"><p style=\"flex:1;height:60px;margin:0\">\
             <span id=fcpct style=\"display:inline-block;width:50%;height:14px\"></span> \
             pct</p></div></body>"
        ),
    );
    let (keep, evict) = with_and_without_eviction(&html);
    assert!(
        is_evicted(&evict, "fc39"),
        "precondition: flex in-flow inline-box root starts evicted"
    );
    assert_boxes_match_at_widths(&keep, &evict, &[530, 320, 700], Some("fc39"));
}

#[test]
fn percentage_inflow_inline_block_in_flex_matches_without_eviction() {
    let words = "alpha beta gamma delta epsilon zeta eta theta";
    let row = |i: usize| {
        format!(
            "<div style=\"display:flex\"><p id=ai{i} style=\"margin:0\">pre \
             <span style=\"display:inline-block;width:24px;height:14px\"></span> \
             <span style=\"display:inline-block;width:50%\">{words}</span> \
             post {i} words that wrap around the line</p></div>"
        )
    };
    let html = format!(
        "<!DOCTYPE html><html><head><style>body{{margin:0;font:16px/1.25 serif}}</style></head>\
         <body><div style=\"height:2000px\"></div>{}{}</body></html>",
        row(0),
        row(1)
    );
    let (keep, evict) = with_and_without_eviction(&html);
    assert!(is_evicted(&evict, "ai1"), "precondition: ai1 is evicted");
    assert_boxes_match_at_widths(&keep, &evict, &[600, 480, 720], None);
    assert_scenes_match(&keep, &evict, &[1900]);
}
