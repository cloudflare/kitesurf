// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the SVG DOM measures. The letters of the test font are as wide as they are high, with a
//! fifth of that below the baseline, so the size of a text says where each of them is.

use super::form_control_baseline::deliver_ahem;
use crate::layout::svg_geometry::TEXT_LAYOUTS;
use crate::svg_snapshot::SERIALIZATIONS;
use crate::test_support::query_selector_id;
use crate::DomHandle;

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const PAGE: &str = r##"<!DOCTYPE html><style>body { margin: 8px }</style>
<svg id=s width=300 height=200 viewBox="0 0 150 100">
<g id=g transform="translate(10,5)">
<rect id=r x=5 y=6 width=20 height=10 stroke=red stroke-width=4 /><circle id=c cx=60 cy=20 r=8 />
</g>
<path id=p d="M10 60 C 20 40, 40 40, 50 60"/>
<text id=t x=70 y=80 font-family=Ahem font-size=10>abcd</text>
<g id=e></g>
<rect id=h x=1 y=1 width=5 height=5 style="display:none"/>
<image id=im x=3 y=4 width=10 height=11 />
<use id=u href="#r" x=100 />
<line id=l x1=5 y1=90 x2=45 y2=90 />
<defs><rect id=dr x=2 y=3 width=4 height=5 /></defs>
</svg>"##;

fn page(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    deliver_ahem(&dom);
    dom.resolve_layout();
    dom
}

fn svg(content: &str) -> DomHandle {
    page(&format!(
        "<!DOCTYPE html><style>body {{ margin: 0 }}</style>\
         <svg id=s width=400 height=300 font-family=Ahem font-size=10>{content}</svg>"
    ))
}

fn id(dom: &DomHandle, name: &str) -> u32 {
    query_selector_id(dom, &format!("#{name}"))
}

/// Add an element with `attributes` as a script does, and with `text` in it unless that is empty.
/// The page has no styles or layout for it yet.
fn add(dom: &DomHandle, parent: u32, tag: &str, attributes: &[(&str, &str)], text: &str) -> u32 {
    let element = dom.create_element_ns(SVG_NS, tag);
    for (name, value) in attributes {
        assert!(dom.set_attribute(element, name, value));
    }
    if !text.is_empty() {
        assert!(dom.append_child_node(element, dom.create_text_node(text)));
    }
    assert!(dom.append_child_node(parent, element));
    element
}

#[track_caller]
fn assert_near<const N: usize>(got: &[f32], want: [f32; N], what: &str) {
    let is_near = |(got, want): (&f32, &f32)| (got - want).abs() < 0.02;
    let is_same = got.len() == N && got.iter().zip(&want).all(is_near);
    assert!(is_same, "{what}: got {got:?}, want {want:?}");
}

#[track_caller]
fn assert_box(dom: &DomHandle, name: &str, want: [f32; 4]) {
    assert_near(&dom.svg_box(id(dom, name)), want, name);
}

fn length(dom: &DomHandle, node: u32) -> f32 {
    dom.svg_text_length(node, 0, u32::MAX)[1]
}

fn matrix(dom: &DomHandle, name: &str, to_document: bool) -> Vec<f32> {
    let matrix = dom.svg_matrix(id(dom, name), to_document);
    matrix.iter().map(|&number| number as f32).collect()
}

#[test]
fn a_box_is_the_fill_of_an_element_in_its_own_user_space() {
    let dom = page(PAGE);
    assert_box(&dom, "r", [5.0, 6.0, 20.0, 10.0]);
    assert_box(&dom, "c", [52.0, 12.0, 16.0, 16.0]);
    assert_box(&dom, "g", [5.0, 6.0, 63.0, 22.0]);
    assert_box(&dom, "p", [10.0, 45.0, 40.0, 15.0]);
    assert_box(&dom, "t", [70.0, 72.0, 40.0, 10.0]);
    assert_box(&dom, "im", [3.0, 4.0, 10.0, 11.0]);
    assert_box(&dom, "u", [105.0, 6.0, 20.0, 10.0]);
    assert_box(&dom, "l", [5.0, 90.0, 40.0, 0.0]);
    assert_box(&dom, "dr", [2.0, 3.0, 4.0, 5.0]);
    assert_box(&dom, "s", [3.0, 4.0, 122.0, 86.0]);
}

#[test]
fn what_is_empty_or_not_rendered_has_an_empty_box() {
    let dom = page(PAGE);
    assert_box(&dom, "e", [0.0; 4]);
    assert_box(&dom, "h", [0.0; 4]);
    let loose = dom.create_element_ns(SVG_NS, "rect");
    for side in ["x", "y", "width", "height"] {
        assert!(dom.set_attribute(loose, side, "7"));
    }
    assert_near(&dom.svg_box(loose), [0.0; 4], "in no document");
    assert!(dom.set_attribute(id(&dom, "s"), "style", "display:none"));
    assert_box(&dom, "r", [0.0; 4]);
    assert_eq!(length(&dom, id(&dom, "t")), 0.0);
}

#[test]
fn characters_of_a_text_are_measured_one_by_one() {
    let dom = page(PAGE);
    let text = id(&dom, "t");
    assert_near(&dom.svg_text_length(text, 0, 4), [4.0, 40.0], "all");
    assert_near(&dom.svg_text_length(text, 1, 2), [4.0, 20.0], "two");
    assert_near(&dom.svg_text_length(text, 3, 9), [4.0, 10.0], "the last");
    let second = [80.0, 80.0, 90.0, 80.0, 80.0, 72.0, 10.0, 10.0, 0.0];
    assert_near(&dom.svg_character(text, 1), second, "the second");
    assert!(dom.svg_character(text, 4).is_empty());
    assert_eq!(dom.svg_character_at(text, 85.0, 78.0), 1);
    assert_eq!(dom.svg_character_at(text, 85.0, 60.0), -1);
}

#[test]
fn a_tspan_is_measured_without_the_rest_of_its_text() {
    let dom = svg(
        "<text id=t x=10 y=20> ab <tspan id=a x=50 dy=5>cd<tspan id=b>e</tspan></tspan> \
         <a id=c href='#'>f</a> </text>",
    );
    assert_box(&dom, "a", [50.0, 17.0, 30.0, 10.0]);
    assert_box(&dom, "b", [70.0, 17.0, 10.0, 10.0]);
    assert_box(&dom, "c", [90.0, 17.0, 10.0, 10.0]);
    assert_near(
        &dom.svg_text_length(id(&dom, "a"), 1, 2),
        [3.0, 20.0],
        "tspan",
    );
    let count = dom.svg_text_length(id(&dom, "t"), 0, 0)[0];
    assert_eq!(count, 8.0, "white space collapses: ab cde f");
}

#[test]
fn a_font_is_as_high_as_whole_pixels_at_the_size_at_which_it_shows() {
    let label = "<text id=t y=50 font-size=11>a</text>";
    assert_box(&svg(label), "t", [0.0, 41.0, 11.0, 11.0]);
    let doubled = svg(&format!("<g transform=scale(2)>{label}</g>"));
    assert_box(&doubled, "t", [0.0, 41.0, 11.0, 11.0]);
    let larger = svg(&format!("<g transform=scale(4)>{label}</g>"));
    assert_box(&larger, "t", [0.0, 41.25, 11.0, 11.0]);
}

#[test]
fn a_text_is_laid_out_with_all_that_it_inherits() {
    let dom = svg(
        "<style>.big text { font-size: 20px } #end { text-anchor: end }</style>\
         <g class=big><text id=big y=40>ab</text></g>\
         <g text-anchor=middle filter='url(#none)'><text id=middle x=100 y=40>ab</text></g>\
         <text id=end x=100 y=40 visibility=hidden>ab</text>\
         <text id=half x='50%' y='10%'>50%</text>\
         <defs><path id=arc d='M0 100H50'/><text id=held y=40>ab</text></defs>\
         <text id=along><textPath href='#arc'>ab</textPath></text>",
    );
    assert_box(&dom, "big", [0.0, 24.0, 40.0, 20.0]);
    assert_box(&dom, "middle", [90.0, 32.0, 20.0, 10.0]);
    assert_box(&dom, "end", [80.0, 32.0, 20.0, 10.0]);
    assert_box(&dom, "half", [200.0, 22.0, 30.0, 10.0]);
    assert_box(&dom, "held", [0.0, 32.0, 20.0, 10.0]);
    // A text on a path is only placed to half a unit, which is enough to see that it moves with
    // the path.
    let start = || dom.svg_box(id(&dom, "along"))[0];
    assert!(start().abs() < 1.0, "{}", start());
    assert!(dom.set_attribute(id(&dom, "arc"), "d", "M30 100H80"));
    assert!((start() - 30.0).abs() < 1.0, "{}", start());
}

#[test]
fn outlines_have_a_length_and_points_on_it() {
    let dom = page(PAGE);
    let length = |name: &str| dom.svg_outline_length(id(&dom, name)) as f32;
    let lengths = [length("p"), length("l"), length("r"), length("c")];
    assert_near(&lengths, [52.68, 40.0, 60.0, 50.27], "lengths");
    assert_eq!(length("t"), 0.0, "a text is no shape");
    let point = |name: &str, distance: f64| {
        let point = dom.svg_point_at_length(id(&dom, name), distance);
        point.iter().map(|&side| side as f32).collect::<Vec<_>>()
    };
    assert_near(&point("p", 10.0), [15.63, 51.78], "on the path");
    assert_near(&point("p", -5.0), [10.0, 60.0], "before it");
    assert_near(&point("p", 500.0), [50.0, 60.0], "after it");
    assert_near(&point("r", 25.0), [25.0, 11.0], "right side");
    assert_near(&point("c", 0.0), [68.0, 20.0], "start of a circle");
    assert!(point("e", 1.0).is_empty());
}

#[test]
fn a_path_in_no_document_is_measured_up_to_its_first_error() {
    let dom = svg("");
    let path = dom.create_element_ns(SVG_NS, "path");
    for (data, want) in [
        ("M0 0H3V4", 7.0),
        ("M0 0 0 0H9", 9.0),
        ("M0 0H8L x", 8.0),
        ("MNaN,NaNL5,5", 0.0),
        ("", 0.0),
    ] {
        assert!(dom.set_attribute(path, "d", data));
        assert_eq!(dom.svg_outline_length(path), want, "{data}");
    }
    assert!(dom.set_attribute(path, "d", "M0 0 0 0H9"));
    assert_eq!(dom.svg_point_at_length(path, 0.0), [0.0, 0.0]);
}

#[test]
fn points_are_in_the_fill_or_in_the_stroke() {
    let dom = svg("<rect id=r x=5 y=6 width=20 height=10 stroke-width=4 />\
         <path id=o fill-rule=evenodd d='M0 0H30V30H0ZM10 10H20V20H10Z'/>");
    let contains = |name: &str, x: f64, y: f64, in_stroke: bool| {
        dom.svg_shape_contains(id(&dom, name), x, y, in_stroke)
    };
    assert!(contains("r", 6.0, 7.0, false));
    assert!(!contains("r", 4.0, 7.0, false));
    assert!(contains("r", 4.0, 7.0, true));
    assert!(!contains("r", 15.0, 11.0, true));
    assert!(contains("o", 5.0, 5.0, false));
    assert!(!contains("o", 15.0, 15.0, false), "a hole");
}

#[test]
fn matrices_lead_to_the_nearest_viewport_and_to_the_document() {
    let dom = page(PAGE);
    let own = matrix(&dom, "r", false);
    assert_near(&own, [2.0, 0.0, 0.0, 2.0, 20.0, 10.0], "ctm");
    let screen = matrix(&dom, "r", true);
    assert_near(&screen, [2.0, 0.0, 0.0, 2.0, 28.0, 18.0], "screen");
    let nested = page(
        "<!DOCTYPE html><style>body { margin: 0 } #s { display: block; border: 1px solid;\
         padding: 2px; transform: translate(5px) } #s g { transform: translate(1px, 2px) }</style>\
         <svg id=s width=100 height=100><svg id=n x=10 y=20 width=40 height=40 viewBox='0 0 10 10'>\
         <g id=g transform=scale(9)></g></svg></svg>",
    );
    let own = matrix(&nested, "g", false);
    assert_near(&own, [4.0, 0.0, 0.0, 4.0, 14.0, 28.0], "nested ctm");
    let screen = matrix(&nested, "g", true);
    assert_near(&screen, [4.0, 0.0, 0.0, 4.0, 22.0, 31.0], "nested screen");
}

#[test]
fn matrices_and_boxes_agree_with_the_rect_that_is_drawn() {
    let dom = page(PAGE);
    for name in ["r", "c", "p"] {
        let [a, _, _, d, e, f] = matrix(&dom, name, true)[..] else {
            panic!("{name} has no matrix");
        };
        let [x, y, width, height] = dom.svg_box(id(&dom, name))[..] else {
            panic!("{name} has no box");
        };
        let rect = dom.test_get_inline_aware_rect(id(&dom, name));
        let drawn = [rect.0, rect.1, rect.2, rect.3];
        let measured = [a * x + e, d * y + f, a * width, d * height];
        assert_near(&measured, drawn, name);
    }
}

#[test]
fn lengths_are_in_user_units() {
    let dom = svg("<svg id=n viewBox='0 0 80 60'><rect id=r /></svg>");
    let length = |name: &str, attribute: &str, length: &str| {
        dom.svg_length(id(&dom, name), attribute, length)
    };
    assert_eq!(length("s", "width", "100%"), Some(400.0));
    assert_eq!(length("n", "width", "50%"), Some(200.0));
    assert_eq!(length("r", "width", "25%"), Some(20.0));
    assert_eq!(length("r", "y", "50%"), Some(30.0));
    assert_eq!(length("r", "x", " 1in "), Some(96.0));
    // Chrome 159.0.8154.113 gives 20 for 2em here: the svg font-size is 10.
    assert_eq!(length("r", "x", "2em"), Some(20.0));
    assert_eq!(length("r", "x", "10vw"), Some(80.0));
    assert_eq!(length("r", "x", "wide"), None);
}

#[test]
fn a_symbol_fills_the_use_that_shows_it() {
    let dom = page(
        "<!DOCTYPE html><svg style='display:none'><symbol id=star viewBox='0 0 10 10'>\
         <rect x=1 y=1 width=8 height=8 /></symbol></svg>\
         <svg width=100 height=100><use id=u href='#star' x=5 y=5 width=20 height=20 />\
         <g id=loop><use href='#loop'/><rect width=3 height=3 /></g></svg>",
    );
    assert_box(&dom, "u", [7.0, 7.0, 16.0, 16.0]);
    let [.., width, height] = dom.svg_box(id(&dom, "loop"))[..] else {
        panic!("no box");
    };
    assert_eq!([width, height], [3.0, 3.0], "a loop ends");
}

#[test]
fn a_change_shows_in_the_next_read() {
    let dom = svg("<g id=g><text id=t y=40>ab</text></g>");
    let text = id(&dom, "t");
    assert_box(&dom, "g", [0.0, 32.0, 20.0, 10.0]);
    assert!(dom.set_node_text(text, "abcd"));
    assert_box(&dom, "g", [0.0, 32.0, 40.0, 10.0]);
    assert!(dom.set_attribute(text, "x", "7"));
    assert_box(&dom, "g", [7.0, 32.0, 40.0, 10.0]);
    assert!(dom.set_attribute(id(&dom, "g"), "font-size", "20"));
    assert_box(&dom, "g", [7.0, 24.0, 80.0, 20.0]);
    assert!(dom.set_attribute(text, "transform", "translate(3)"));
    assert_box(&dom, "t", [7.0, 24.0, 80.0, 20.0]);
    assert_box(&dom, "g", [10.0, 24.0, 80.0, 20.0]);
    let rule = add(&dom, id(&dom, "s"), "style", &[], "#t { font-size: 5px }");
    assert_box(&dom, "t", [7.0, 36.0, 20.0, 5.0]);
    assert!(dom.drop_node(rule));
    assert_box(&dom, "t", [7.0, 24.0, 80.0, 20.0]);
    assert!(dom.set_attribute(text, "style", "display:none"));
    assert_box(&dom, "g", [0.0; 4]);
    assert!(dom.remove_attribute(text, "style"));
    let rect = add(
        &dom,
        id(&dom, "g"),
        "rect",
        &[("width", "4"), ("height", "4")],
        "",
    );
    assert_box(&dom, "g", [0.0, 0.0, 90.0, 44.0]);
    assert!(dom.remove_node(rect));
    assert_box(&dom, "g", [10.0, 24.0, 80.0, 20.0]);
}

#[test]
fn an_svg_that_was_just_added_can_be_measured() {
    let dom = page("<!DOCTYPE html><body></body>");
    let body = query_selector_id(&dom, "body");
    let root = add(&dom, body, "svg", &[("width", "200"), ("height", "50")], "");
    let label = [("font-family", "Ahem"), ("font-size", "10"), ("y", "40")];
    let text = add(&dom, root, "text", &label, "abc");
    assert_near(&dom.svg_box(text), [0.0, 32.0, 30.0, 10.0], "label");
    let half = [("width", "50%"), ("height", "50%")];
    let rect = add(&dom, root, "rect", &half, "");
    assert_near(&dom.svg_box(rect), [0.0, 0.0, 100.0, 25.0], "half");
}

#[test]
fn an_svg_in_a_shadow_tree_built_before_its_host_is_added_is_drawn() {
    let dom = page("<!DOCTYPE html><body></body>");
    dom.resolve_layout();
    let snapshots = SERIALIZATIONS.get();
    let host = dom.create_element("div");
    let shadow = u32::try_from(dom.attach_shadow(host, "open")).expect("shadow root");
    let markup = "<p><svg width='20' height='10'></svg></p>";
    dom.apply_ops(&format!(
        r#"[{{"kind":"setInnerHtml","node":{shadow},"html":"{markup}"}}]"#
    ))
    .expect("ops applied");
    assert!(dom.append_child_node(query_selector_id(&dom, "body"), host));
    dom.resolve_layout();
    assert_eq!(SERIALIZATIONS.get() - snapshots, 1);
}

#[test]
fn labels_cost_the_same_however_many_there_are() {
    const LABELS: usize = 500;
    let dom = svg("<g id=axis></g>");
    let axis = id(&dom, "axis");
    let (texts, snapshots) = (TEXT_LAYOUTS.get(), SERIALIZATIONS.get());
    for index in 1..=LABELS {
        let label = add(&dom, axis, "text", &[], "abc");
        assert_eq!(length(&dom, label), 30.0);
        assert!(dom.set_attribute(label, "y", &format!("{}", index * 10)));
        assert_near(
            &dom.svg_box(axis),
            [0.0, 2.0, 30.0, index as f32 * 10.0],
            "axis",
        );
    }
    let laid_out = TEXT_LAYOUTS.get() - texts;
    assert_eq!(laid_out, 2 * LABELS, "one for each change of a label");
    assert_eq!(SERIALIZATIONS.get() - snapshots, 0, "nothing draws it yet");
    dom.resolve_layout();
    assert_eq!(SERIALIZATIONS.get() - snapshots, 1);
    dom.svg_box(axis);
    assert_eq!(TEXT_LAYOUTS.get() - texts, laid_out, "nothing changed");
}

#[test]
fn points_follow_the_path_that_is_asked() {
    let dom = svg("<path id=p d='M0 0H100'/><path id=q d='M0 5H100'/>");
    let (p, q) = (id(&dom, "p"), id(&dom, "q"));
    let height = |path: u32, distance: f64| {
        let point = dom.svg_point_at_length(path, distance);
        assert!((point[0] - distance).abs() < 1e-6, "{point:?}");
        point[1]
    };
    for step in 0..100 {
        assert_eq!(height(p, f64::from(step)), 0.0);
    }
    assert_eq!(height(q, 1.0), 5.0);
    assert!(dom.set_attribute(q, "d", "M0 9H100"));
    assert_eq!(height(q, 1.0), 9.0);
}

#[test]
fn nested_svg_sizes_resolve_from_the_outside_in() {
    let dom = page(
        "<!DOCTYPE html><style>body { margin: 0 }</style>\
         <svg id=s width=400 height=200><svg id=a width='50%' height='50%'>\
         <svg id=b width='50%' height='50%'><svg id=c width='50%' height='50%'>\
         <rect id=r width='100%' height='100%'/></svg></svg></svg>",
    );
    for (name, width) in [("a", 200.0), ("b", 100.0), ("c", 50.0)] {
        assert_eq!(dom.svg_length(id(&dom, name), "width", "50%"), Some(width));
        assert_eq!(
            dom.svg_length(id(&dom, name), "height", "50%"),
            Some(width / 2.0)
        );
    }
    assert_box(&dom, "r", [0.0, 0.0, 50.0, 25.0]);
}

#[test]
fn a_nested_svg_percentage_uses_the_parent_view_box() {
    let dom = page(
        "<!DOCTYPE html><style>body { margin: 0 }</style>\
         <svg id=s width=400 height=200 viewBox='0 0 200 100'>\
         <svg id=n width='50%' height='50%'><rect id=r width='100%' height='100%'/></svg></svg>",
    );
    assert_eq!(dom.svg_length(id(&dom, "n"), "width", "50%"), Some(100.0));
    assert_eq!(dom.svg_length(id(&dom, "n"), "height", "50%"), Some(50.0));
    assert_box(&dom, "r", [0.0, 0.0, 100.0, 50.0]);
}

#[test]
fn thirty_nested_percent_svgs_finish() {
    let mut html = String::from(
        "<!DOCTYPE html><style>body { margin: 0 }</style><svg id=s width=400 height=200>",
    );
    for _ in 0..30 {
        html.push_str("<svg width='50%' height='50%'>");
    }
    html.push_str("<rect id=r width='100%' height='100%'/></svg>");
    let dom = page(&html);
    let want = 400.0 / 1_073_741_824.0;
    assert_eq!(dom.svg_length(id(&dom, "r"), "width", "100%"), Some(want));
    let width = dom.svg_box(id(&dom, "r"))[2] as f64;
    assert!((width - want).abs() < 1e-9, "{width} vs {want}");
}

#[test]
fn deeply_nested_svgs_return_a_matrix_without_overflow() {
    // Box building goes one level deeper per element, and only the wasm stops before the stack ends.
    let run = std::thread::Builder::new().stack_size(256 << 20).spawn(|| {
        let dom = page("<!DOCTYPE html><style>body { margin: 0 }</style><body></body>");
        let body = query_selector_id(&dom, "body");
        let size = [("width", "400"), ("height", "200")];
        let mut node = add(&dom, body, "svg", &size, "");
        for _ in 0..5_000 {
            let attributes = [("width", "50%"), ("height", "50%")];
            node = add(&dom, node, "svg", &attributes, "");
        }
        let matrix = dom.svg_matrix(node, true);
        assert_eq!(matrix.len(), 6);
        assert!(matrix.iter().all(|number| number.is_finite()), "{matrix:?}");
    });
    run.expect("thread").join().expect("test");
}

#[test]
fn a_huge_circle_has_a_bounded_outline_and_box() {
    use crate::layout::svg_geometry::ellipse_outline;
    use kurbo::{Arc, Point, Shape as _, Vec2};
    let radius = 1e50;
    let outline = ellipse_outline(Point::ZERO, Vec2::new(radius, radius));
    let count = outline.segments().count();
    assert!(count <= 64, "{count} segments");
    let bounds = outline.bounding_box();
    assert!(bounds.width().is_finite() && bounds.height().is_finite());
    let want = 2.0 * radius;
    assert!((bounds.width() - want).abs() / want < 1e-6, "{bounds:?}");
    let mut reference = 1;
    for turn in 0..4 {
        reference += 1;
        let angle = std::f64::consts::FRAC_PI_2 * f64::from(turn);
        let quarter = Arc::new(
            Point::ZERO,
            Vec2::new(50.0, 50.0),
            angle,
            std::f64::consts::FRAC_PI_2,
            0.0,
        );
        quarter.to_cubic_beziers(1e-3, |_, _, _| reference += 1);
    }
    let small = ellipse_outline(Point::ZERO, Vec2::new(50.0, 50.0));
    assert_eq!(small.segments().count(), reference, "plain tolerance");
    let dom = svg("<circle id=c cx=0 cy=0 r='1e50'/><circle id=i cx=0 cy=0 r='1e308in'/>");
    assert_eq!(dom.svg_length(id(&dom, "c"), "r", "1e50"), Some(1e50));
    assert_eq!(dom.svg_length(id(&dom, "i"), "r", "1e308in"), None);
    assert_eq!(dom.svg_box(id(&dom, "i")), vec![0.0; 4]);
    assert_eq!(dom.svg_outline_length(id(&dom, "i")), 0.0);
}
#[test]
fn inherited_font_size_comes_from_the_svg_tree_like_chrome() {
    let dom = page(
        "<!DOCTYPE html><style>body { margin: 0 }</style>\
         <svg id=s width=400 height=300 font-size=10>\
         <rect id=r x='2em' width=4 height=4 />\
         <defs><rect id=dr x='2em' width=4 height=4 /></defs>\
         <symbol id=sym><rect id=sr x='2em' width=4 height=4 /></symbol>\
         <foreignObject id=fo width=100 height=100>\
         <div id=d style='width:2em;height:2em'>x</div></foreignObject>\
         <rect id=h x='2em' width=4 height=4 style='display:none' />\
         </svg>",
    );
    for name in ["r", "dr", "sr", "h"] {
        assert_eq!(
            dom.svg_length(id(&dom, name), "x", "2em"),
            Some(20.0),
            "{name}"
        );
    }
    assert_eq!(dom.svg_length(id(&dom, "d"), "width", "2em"), Some(20.0));
    assert_box(&dom, "r", [20.0, 0.0, 4.0, 4.0]);
}
