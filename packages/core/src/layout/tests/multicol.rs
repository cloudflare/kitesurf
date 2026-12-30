// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Multi-column layout geometry, client rects, and hit testing.

use crate::DomHandle;

const BASE_STYLE: &str = "body{margin:0}.item{background:#8a8;height:20px;break-inside:avoid}\
     .h30{height:30px}.h40{height:40px}.h90{height:90px}";

fn page(body: &str) -> String {
    format!("<!DOCTYPE html><style>{BASE_STYLE}</style><body>{body}</body>")
}

fn rects(body: &str, selectors: &[&str]) -> Vec<(f32, f32, f32, f32)> {
    let dom = DomHandle::new(&page(body), "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    selectors
        .iter()
        .map(|selector| {
            let id = dom.query_selector(selector).expect("query parses");
            assert!(id > 0, "selector must match: {selector}");
            dom.test_get_inline_aware_rect(id as u32)
        })
        .collect()
}

fn client_rects(body: &str, selector: &str) -> Vec<(f32, f32, f32, f32)> {
    let dom = DomHandle::new(&page(body), "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id > 0, "selector must match: {selector}");
    dom.test_client_rects(id as u32)
}

fn assert_rect(actual: (f32, f32, f32, f32), expected: (f32, f32, f32, f32), label: &str) {
    let close = (actual.0 - expected.0).abs() < 0.02
        && (actual.1 - expected.1).abs() < 0.02
        && (actual.2 - expected.2).abs() < 0.02
        && (actual.3 - expected.3).abs() < 0.02;
    assert!(close, "{label}: got {actual:?}, want {expected:?}");
}

fn assert_rects(
    actual: &[(f32, f32, f32, f32)],
    expected: &[(f32, f32, f32, f32)],
    labels: &[&str],
) {
    assert_eq!(actual.len(), expected.len(), "rect count");
    for (index, (got, want)) in actual.iter().zip(expected).enumerate() {
        let label = labels.get(index).copied().unwrap_or("rect");
        assert_rect(*got, *want, label);
    }
}

fn ahem_doc(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    super::form_control_baseline::deliver_ahem(&dom);
    dom.resolve_layout();
    dom
}

fn line_rects(dom: &DomHandle, selector: &str) -> Vec<(f32, f32, f32, f32)> {
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id > 0, "selector must match: {selector}");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let scroll = wave_layout::query::ScrollState::default();
    let mut out = Vec::new();
    let mut stack: Vec<_> = tree.fragments_for_node(node).to_vec();
    while let Some(frag_id) = stack.pop() {
        let Some(fragment) = tree.get(frag_id) else {
            continue;
        };
        if let Some(origin) = wave_layout::query::absolute_border_rect(tree, frag_id, &scroll) {
            for line in tree.lines_for(fragment) {
                out.push((
                    origin.x + line.rect.x,
                    origin.y + line.rect.y,
                    line.rect.width,
                    line.rect.height,
                ));
            }
        }
        stack.extend(tree.children(frag_id));
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    out
}

fn assert_line_start(actual: (f32, f32, f32, f32), x: f32, y: f32, label: &str) {
    assert!(
        (actual.0 - x).abs() < 0.02 && (actual.1 - y).abs() < 0.02,
        "{label}: got {actual:?}, want start ({x}, {y})"
    );
}

#[test]
fn inline_only_multicol_balances_lines() {
    let words = vec!["AAAAAAAAAA"; 8].join(" ");
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0}}</style>\
         <div id=m style=\"columns:2;column-gap:0;width:200px;font:10px/10px Ahem\">{words}</div>"
    );
    let dom = ahem_doc(&html);
    let id = dom.query_selector("#m").expect("query parses") as u32;
    assert_rect(
        dom.test_get_inline_aware_rect(id),
        (0.0, 0.0, 200.0, 40.0),
        "inline multicol container",
    );
    let lines = line_rects(&dom, "#m");
    assert_eq!(lines.len(), 8, "line count: {lines:?}");
    assert_line_start(lines[4], 100.0, 0.0, "line 5");
}

#[test]
fn inline_only_multicol_keeps_breaks_and_inline_block() {
    let line = "AAAAAAAAAA";
    let body = format!(
        "{line}<br>{line}<br>{line}<br>{line}<br>{line}<br>\
         <span id=ib style=\"display:inline-block;vertical-align:top;width:20px;height:10px\"></span>AAAAAAAA<br>\
         {line}<br>{line}"
    );
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0}}</style>\
         <div id=m style=\"columns:2;column-gap:0;width:200px;font:10px/10px Ahem\">{body}</div>"
    );
    let dom = ahem_doc(&html);
    let id = dom.query_selector("#m").expect("query parses") as u32;
    assert_rect(
        dom.test_get_inline_aware_rect(id),
        (0.0, 0.0, 200.0, 40.0),
        "inline multicol with breaks",
    );
    let lines = line_rects(&dom, "#m");
    assert_eq!(lines.len(), 8, "line count: {lines:?}");
    assert_line_start(lines[4], 100.0, 0.0, "line 5");
    let ib = dom.query_selector("#ib").expect("query parses") as u32;
    assert_rect(
        dom.test_get_inline_aware_rect(ib),
        (100.0, 10.0, 20.0, 10.0),
        "inline block in line 6",
    );
}

#[test]
fn inline_only_multicol_matches_fresh_after_text_change() {
    let words = vec!["AAAAAAAAAA"; 8].join(" ");
    let style = "columns:2;column-gap:0;width:200px;font:10px/10px Ahem";
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0}}</style>\
         <div id=m style=\"{style}\">short</div>"
    );
    let dom = ahem_doc(&html);
    let id = dom.query_selector("#m").expect("query parses") as u32;
    assert!(dom.set_node_text(id, &words));
    dom.resolve_layout();
    let fresh_html = format!(
        "<!DOCTYPE html><style>body{{margin:0}}</style>\
         <div id=m style=\"{style}\">{words}</div>"
    );
    let fresh = ahem_doc(&fresh_html);
    let fresh_id = fresh.query_selector("#m").expect("query parses") as u32;
    assert_rect(
        dom.test_get_inline_aware_rect(id),
        fresh.test_get_inline_aware_rect(fresh_id),
        "container after text change",
    );
    let changed = line_rects(&dom, "#m");
    let expected = line_rects(&fresh, "#m");
    assert_eq!(changed.len(), expected.len(), "line count");
    for (index, (got, want)) in changed.iter().zip(&expected).enumerate() {
        assert_rect(
            *got,
            *want,
            &format!("line {} after text change", index + 1),
        );
    }
}

#[test]
fn columns_balance_fixed_height_boxes() {
    let body = "<div id=case style='width:300px;column-count:3;column-gap:10px'>\
        <div class=item id=Aa></div><div class=item id=Ab></div>\
        <div class=item id=Ac></div><div class=item id=Ad></div>\
        <div class=item id=Ae></div></div>";
    let r = rects(body, &["#case", "#Aa", "#Ab", "#Ac", "#Ad", "#Ae"]);
    assert_rects(
        &r,
        &[
            (0.0, 0.0, 300.0, 40.0),
            (0.0, 0.0, 93.33, 20.0),
            (0.0, 20.0, 93.33, 20.0),
            (103.33, 0.0, 93.33, 20.0),
            (103.33, 20.0, 93.33, 20.0),
            (206.67, 0.0, 93.33, 20.0),
        ],
        &["container", "Aa", "Ab", "Ac", "Ad", "Ae"],
    );
}

#[test]
fn column_width_auto_count_and_both_specified() {
    let e = "<div id=case style='width:300px;column-width:100px;column-gap:10px'>\
        <div class=item id=Ea></div><div class=item id=Eb></div>\
        <div class=item id=Ec></div><div class=item id=Ed></div></div>";
    assert_rects(
        &rects(e, &["#case", "#Ea", "#Eb", "#Ec", "#Ed"]),
        &[
            (0.0, 0.0, 300.0, 40.0),
            (0.0, 0.0, 145.0, 20.0),
            (0.0, 20.0, 145.0, 20.0),
            (155.0, 0.0, 145.0, 20.0),
            (155.0, 20.0, 145.0, 20.0),
        ],
        &["E container", "Ea", "Eb", "Ec", "Ed"],
    );

    let f = "<div id=case style='width:300px;column-width:80px;column-gap:10px'>\
        <div class=item id=Fa></div><div class=item id=Fb></div>\
        <div class=item id=Fc></div><div class=item id=Fd></div></div>";
    assert_rects(
        &rects(f, &["#case", "#Fa", "#Fb", "#Fc", "#Fd"]),
        &[
            (0.0, 0.0, 300.0, 40.0),
            (0.0, 0.0, 93.33, 20.0),
            (0.0, 20.0, 93.33, 20.0),
            (103.33, 0.0, 93.33, 20.0),
            (103.33, 20.0, 93.33, 20.0),
        ],
        &["F container", "Fa", "Fb", "Fc", "Fd"],
    );

    let g = "<div id=case style='width:300px;column-count:2;column-width:200px;column-gap:10px'>\
        <div class=item id=Ga></div><div class=item id=Gb></div></div>";
    assert_rects(
        &rects(g, &["#case", "#Ga", "#Gb"]),
        &[
            (0.0, 0.0, 300.0, 40.0),
            (0.0, 0.0, 300.0, 20.0),
            (0.0, 20.0, 300.0, 20.0),
        ],
        &["G container", "Ga", "Gb"],
    );
}

#[test]
fn column_fill_auto_and_balance_with_definite_height() {
    let b = "<div id=case style='width:300px;column-count:3;column-gap:10px;height:100px;column-fill:balance'>\
        <div class=item id=Ba></div><div class=item id=Bb></div><div class=item id=Bc></div>\
        <div class=item id=Bd></div><div class=item id=Be></div><div class=item id=Bf></div></div>";
    assert_rects(
        &rects(b, &["#case", "#Ba", "#Bb", "#Bc", "#Bd", "#Be", "#Bf"]),
        &[
            (0.0, 0.0, 300.0, 100.0),
            (0.0, 0.0, 93.33, 20.0),
            (0.0, 20.0, 93.33, 20.0),
            (103.33, 0.0, 93.33, 20.0),
            (103.33, 20.0, 93.33, 20.0),
            (206.67, 0.0, 93.33, 20.0),
            (206.67, 20.0, 93.33, 20.0),
        ],
        &["B container", "Ba", "Bb", "Bc", "Bd", "Be", "Bf"],
    );

    let c = "<div id=case style='width:300px;column-count:3;column-gap:10px;height:100px;column-fill:auto'>\
        <div class=item id=Ca></div><div class=item id=Cb></div><div class=item id=Cc></div>\
        <div class=item id=Cd></div><div class=item id=Ce></div><div class=item id=Cf></div></div>";
    assert_rects(
        &rects(c, &["#case", "#Ca", "#Cb", "#Cc", "#Cd", "#Ce", "#Cf"]),
        &[
            (0.0, 0.0, 300.0, 100.0),
            (0.0, 0.0, 93.33, 20.0),
            (0.0, 20.0, 93.33, 20.0),
            (0.0, 40.0, 93.33, 20.0),
            (0.0, 60.0, 93.33, 20.0),
            (0.0, 80.0, 93.33, 20.0),
            (103.33, 0.0, 93.33, 20.0),
        ],
        &["C container", "Ca", "Cb", "Cc", "Cd", "Ce", "Cf"],
    );

    let d = "<div id=case style='width:300px;column-count:3;column-gap:10px;height:60px;column-fill:auto'>\
        <div class=item id=Da></div><div class=item id=Db></div><div class=item id=Dc></div>\
        <div class=item id=Dd></div><div class=item id=De></div></div>";
    assert_rects(
        &rects(d, &["#case", "#Da", "#Db", "#Dc", "#Dd", "#De"]),
        &[
            (0.0, 0.0, 300.0, 60.0),
            (0.0, 0.0, 93.33, 20.0),
            (0.0, 20.0, 93.33, 20.0),
            (0.0, 40.0, 93.33, 20.0),
            (103.33, 0.0, 93.33, 20.0),
            (103.33, 20.0, 93.33, 20.0),
        ],
        &["D container", "Da", "Db", "Dc", "Dd", "De"],
    );

    let h = "<div id=case style='width:300px;column-count:2;column-gap:10px;height:50px'>\
        <div class='item h40' id=Ha></div><div class='item h40' id=Hb></div>\
        <div class='item h40' id=Hc></div></div>";
    let expected_h = [
        (0.0, 0.0, 300.0, 50.0),
        (0.0, 0.0, 145.0, 40.0),
        (155.0, 0.0, 145.0, 40.0),
        (310.0, 0.0, 145.0, 40.0),
    ];
    assert_rects(
        &rects(h, &["#case", "#Ha", "#Hb", "#Hc"]),
        &expected_h,
        &["H container", "Ha", "Hb", "Hc"],
    );

    let i = "<div id=case style='width:300px;column-count:2;column-gap:10px;height:50px;column-fill:auto'>\
        <div class='item h40' id=Ia></div><div class='item h40' id=Ib></div>\
        <div class='item h40' id=Ic></div></div>";
    assert_rects(
        &rects(i, &["#case", "#Ia", "#Ib", "#Ic"]),
        &[
            (0.0, 0.0, 300.0, 50.0),
            (0.0, 0.0, 145.0, 40.0),
            (155.0, 0.0, 145.0, 40.0),
            (310.0, 0.0, 145.0, 40.0),
        ],
        &["I container", "Ia", "Ib", "Ic"],
    );
}

#[test]
fn column_span_all_breaks_segments() {
    let body = "<div id=case style='width:300px;column-count:3;column-gap:10px'>\
        <div class=item id=Ja></div>\
        <div class=item id=Js style='column-span:all;height:30px'></div>\
        <div class=item id=Jb></div></div>";
    assert_rects(
        &rects(body, &["#case", "#Ja", "#Js", "#Jb"]),
        &[
            (0.0, 0.0, 300.0, 70.0),
            (0.0, 0.0, 93.33, 20.0),
            (0.0, 20.0, 300.0, 30.0),
            (0.0, 50.0, 93.33, 20.0),
        ],
        &["J container", "Ja", "Js", "Jb"],
    );
}

#[test]
fn a_spanner_keeps_a_definite_height_box_at_its_size() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=m style='columns:4;column-gap:0;width:400px'>\
        <div id=z style='height:0'>\
        <div style='height:20px'></div>\
        <div style='break-before:column;height:10px'></div>\
        <div style='break-before:column;height:10px'></div>\
        <div style='column-span:all;height:10px'></div></div>\
        <div id=tall style='height:320px'></div></div>";
    assert_rects(
        &doc_client_rects(html, "#z"),
        &[
            (0.0, 0.0, 100.0, 0.0),
            (100.0, 0.0, 100.0, 0.0),
            (200.0, 0.0, 100.0, 0.0),
            (300.0, 0.0, 100.0, 0.0),
            (0.0, 20.0, 100.0, 0.0),
        ],
        &[
            "zero piece 1",
            "zero piece 2",
            "zero piece 3",
            "zero piece 4",
            "zero piece 5",
        ],
    );
    assert_rects(
        &doc_client_rects(html, "#tall"),
        &[
            (0.0, 20.0, 100.0, 80.0),
            (100.0, 20.0, 100.0, 80.0),
            (200.0, 20.0, 100.0, 80.0),
            (300.0, 20.0, 100.0, 80.0),
        ],
        &[
            "tall piece 1",
            "tall piece 2",
            "tall piece 3",
            "tall piece 4",
        ],
    );
    let nested = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=m style='columns:2;width:100px;height:100px;column-gap:0'>\
        <div id=a style='height:0'><div style='height:150px'></div></div></div>\
        <div id=m2 style='columns:2;width:100px;height:100px;column-gap:0;margin-top:10px'>\
        <div id=b style='height:20px'><div style='height:150px'></div></div></div>";
    assert_rects(
        &doc_client_rects(nested, "#a"),
        &[(0.0, 0.0, 50.0, 0.0), (50.0, 0.0, 50.0, 0.0)],
        &["zero height piece 1", "zero height piece 2"],
    );
    assert_rects(
        &doc_client_rects(nested, "#b"),
        &[(0.0, 110.0, 50.0, 20.0), (50.0, 110.0, 50.0, 0.0)],
        &["short height piece 1", "short height piece 2"],
    );
}

#[test]
fn nested_columns_skip_the_rest_of_an_outer_column() {
    let case = |name: &str, height: f32, top: f32| {
        format!(
            "<div id=m{name} style='columns:2;column-fill:auto;column-gap:0;width:200px;height:100px;margin-top:{top}px'>\
             <div style='height:8px'></div>\
             <div id=i{name} style='columns:2;column-fill:auto;column-gap:0'>\
             <div id=ib{name} style='height:{height}px;break-inside:avoid'></div></div></div>"
        )
    };
    let outside = format!(
        "<!DOCTYPE html><style>body{{margin:0}}</style>{}{}{}",
        case("1", 93.0, 0.0),
        case("2", 100.0, 10.0),
        case("3", 50.0, 10.0)
    );
    assert_rects(
        &doc_client_rects(&outside, "#i1"),
        &[(100.0, 0.0, 100.0, 93.0)],
        &["nested columns that do not fit"],
    );
    assert_rects(
        &doc_client_rects(&outside, "#i2"),
        &[(100.0, 110.0, 100.0, 100.0)],
        &["nested columns as tall as the column"],
    );
    assert_rects(
        &doc_client_rects(&outside, "#i3"),
        &[(0.0, 228.0, 100.0, 50.0)],
        &["nested columns that fit"],
    );
}

#[test]
fn nested_column_rows_break_at_the_outer_column_top() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=o style='columns:2;column-fill:auto;height:100px;gap:0;width:100px'>\
        <div id=i style='columns:2;column-fill:auto;column-height:60px;column-wrap:wrap;gap:13px 0'>\
        <div id=a style='height:100px'></div><div id=b style='height:80px'></div></div></div>";
    assert_rects(
        &doc_client_rects(html, "#i"),
        &[(0.0, 0.0, 50.0, 100.0), (50.0, 0.0, 50.0, 60.0)],
        &["row container 1", "row container 2"],
    );
    assert_rects(
        &doc_client_rects(html, "#a"),
        &[(0.0, 0.0, 25.0, 60.0), (25.0, 0.0, 25.0, 40.0)],
        &["row 1 column 1", "row 1 column 2"],
    );
    assert_rects(
        &doc_client_rects(html, "#b"),
        &[(25.0, 40.0, 25.0, 20.0), (50.0, 0.0, 25.0, 60.0)],
        &["row 2 column 1", "row 2 column 2"],
    );
}

#[test]
fn a_negative_margin_keeps_its_box_above_the_column_start() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=m style='columns:2;column-fill:auto;column-gap:0;width:200px;height:100px'>\
        <div id=a style='height:20px'></div>\
        <div id=b style='height:20px;break-before:column;margin-top:-10px'></div></div>";
    assert_rects(
        &doc_client_rects(html, "#a"),
        &[(0.0, 0.0, 100.0, 20.0)],
        &["first box"],
    );
    assert_rects(
        &doc_client_rects(html, "#b"),
        &[(100.0, -10.0, 100.0, 20.0)],
        &["negative margin box"],
    );
}

#[test]
fn forced_and_avoid_column_breaks() {
    let k = "<div id=case style='width:300px;column-count:3;column-gap:10px;height:100px'>\
        <div class=item id=Ka></div>\
        <div class=item id=Kb style='break-before:column'></div>\
        <div class=item id=Kc style='break-before:column'></div></div>";
    assert_rects(
        &rects(k, &["#case", "#Ka", "#Kb", "#Kc"]),
        &[
            (0.0, 0.0, 300.0, 100.0),
            (0.0, 0.0, 93.33, 20.0),
            (103.33, 0.0, 93.33, 20.0),
            (206.67, 0.0, 93.33, 20.0),
        ],
        &["K container", "Ka", "Kb", "Kc"],
    );

    let l = "<div id=case style='width:300px;column-count:2;column-gap:10px;height:50px'>\
        <div class='item h30' id=La></div>\
        <div id=Lb style='break-inside:avoid'>\
        <div class=item id=Lb1></div><div class=item id=Lb2></div></div></div>";
    assert_rects(
        &rects(l, &["#case", "#La", "#Lb", "#Lb1", "#Lb2"]),
        &[
            (0.0, 0.0, 300.0, 50.0),
            (0.0, 0.0, 145.0, 30.0),
            (155.0, 0.0, 145.0, 40.0),
            (155.0, 0.0, 145.0, 20.0),
            (155.0, 20.0, 145.0, 20.0),
        ],
        &["L container", "La", "Lb", "Lb1", "Lb2"],
    );
}

#[test]
fn split_block_has_one_client_rect_per_column() {
    let body = "<div id=case style='width:200px;column-count:2;column-gap:10px;height:50px'>\
        <div id=Mb style='height:80px'>\
        <div class=item id=Mi1></div><div class=item id=Mi2></div>\
        <div class=item id=Mi3></div><div class=item id=Mi4></div></div></div>";
    assert_rects(
        &client_rects(body, "#Mb"),
        &[(0.0, 0.0, 95.0, 40.0), (105.0, 0.0, 95.0, 40.0)],
        &["Mb first column", "Mb second column"],
    );
    assert_rect(
        rects(body, &["#Mb"])[0],
        (0.0, 0.0, 200.0, 40.0),
        "Mb bounds",
    );
    assert_rects(
        &rects(body, &["#case", "#Mi1", "#Mi2", "#Mi3", "#Mi4"]),
        &[
            (0.0, 0.0, 200.0, 50.0),
            (0.0, 0.0, 95.0, 20.0),
            (0.0, 20.0, 95.0, 20.0),
            (105.0, 0.0, 95.0, 20.0),
            (105.0, 20.0, 95.0, 20.0),
        ],
        &["M container", "Mi1", "Mi2", "Mi3", "Mi4"],
    );
}

#[test]
fn unbreakable_inline_block_and_float_stay_in_column() {
    let n = "<div id=case style='width:200px;column-count:2;column-gap:10px;height:50px;line-height:0;font-size:0'>\
        <div class='item h30' id=Na></div>\
        <div id=Nline><span id=Nib style='display:inline-block;vertical-align:top;width:40px;height:30px'></span></div></div>";
    assert_rects(
        &rects(n, &["#case", "#Na", "#Nline", "#Nib"]),
        &[
            (0.0, 0.0, 200.0, 50.0),
            (0.0, 0.0, 95.0, 30.0),
            (105.0, 0.0, 95.0, 30.0),
            (105.0, 0.0, 40.0, 30.0),
        ],
        &["N container", "Na", "Nline", "Nib"],
    );

    let o = "<div id=case style='width:200px;column-count:2;column-gap:10px;height:100px'>\
        <div id=Of style='float:left;width:30px;height:20px'></div>\
        <div id=Oline style='line-height:10px;font-size:0'>\
        <span id=Oib style='display:inline-block;vertical-align:top;width:80px;height:10px'></span></div>\
        <div style='height:120px'></div></div>";
    assert_rects(
        &rects(o, &["#case", "#Of", "#Oline", "#Oib"]),
        &[
            (0.0, 0.0, 200.0, 100.0),
            (0.0, 0.0, 30.0, 20.0),
            (0.0, 0.0, 95.0, 30.0),
            (0.0, 20.0, 80.0, 10.0),
        ],
        &["O container", "Of", "Oline", "Oib"],
    );
}

#[test]
fn scroll_container_is_monolithic_in_columns() {
    let body = "<div id=case style='width:100px;column-count:2;column-gap:0;height:100px'>\
        <div id=Qs style='overflow:scroll;width:50px'><div style='height:200px'></div></div></div>";
    assert_rect(
        rects(body, &["#case"])[0],
        (0.0, 0.0, 100.0, 100.0),
        "Q container",
    );
    assert_rect(
        rects(body, &["#Qs"])[0],
        (0.0, 0.0, 50.0, 200.0),
        "Qs bounds",
    );
    assert_eq!(
        client_rects(body, "#Qs"),
        vec![(0.0, 0.0, 50.0, 200.0)],
        "scroll box must not be split"
    );
}

#[test]
fn auto_height_fill_auto_is_single_column() {
    let body = "<div id=case style='width:300px;column-count:3;column-gap:10px;column-fill:auto'>\
        <div class=item id=Ra></div><div class=item id=Rb></div>\
        <div class=item id=Rc></div><div class=item id=Rd></div></div>";
    assert_rects(
        &rects(body, &["#case", "#Ra", "#Rb", "#Rc", "#Rd"]),
        &[
            (0.0, 0.0, 300.0, 80.0),
            (0.0, 0.0, 93.33, 20.0),
            (0.0, 20.0, 93.33, 20.0),
            (0.0, 40.0, 93.33, 20.0),
            (0.0, 60.0, 93.33, 20.0),
        ],
        &["R container", "Ra", "Rb", "Rc", "Rd"],
    );
}

#[test]
fn min_height_clamps_container_not_balance() {
    let x1 = "<div id=case style='width:300px;column-count:3;column-gap:10px;min-height:100px'>\
        <div class=item id=X1a></div><div class=item id=X1b></div>\
        <div class=item id=X1c></div><div class=item id=X1d></div></div>";
    assert_rects(
        &rects(x1, &["#case", "#X1a", "#X1b", "#X1c", "#X1d"]),
        &[
            (0.0, 0.0, 300.0, 100.0),
            (0.0, 0.0, 93.33, 20.0),
            (0.0, 20.0, 93.33, 20.0),
            (103.33, 0.0, 93.33, 20.0),
            (103.33, 20.0, 93.33, 20.0),
        ],
        &["X1 container", "X1a", "X1b", "X1c", "X1d"],
    );

    let s = "<div id=case style='width:100px;column-count:2;column-gap:0;height:20px;max-height:40px;min-height:100px'>\
        <div id=Sb style='height:200px'></div></div>";
    assert_rects(
        &rects(s, &["#case", "#Sb"]),
        &[(0.0, 0.0, 100.0, 100.0), (0.0, 0.0, 100.0, 100.0)],
        &["S container", "Sb bounds"],
    );
    assert_rects(
        &client_rects(s, "#Sb"),
        &[(0.0, 0.0, 50.0, 100.0), (50.0, 0.0, 50.0, 100.0)],
        &["Sb first column", "Sb second column"],
    );
}

#[test]
fn margins_truncate_at_column_start_and_auto_height_balances() {
    let p = "<div id=case style='width:200px;column-count:2;column-gap:10px;height:100px;column-fill:auto'>\
        <div class='item h90' id=Pa style='margin-bottom:10px'></div>\
        <div class=item id=Pb style='margin-top:10px'></div></div>";
    assert_rects(
        &rects(p, &["#case", "#Pa", "#Pb"]),
        &[
            (0.0, 0.0, 200.0, 100.0),
            (0.0, 0.0, 95.0, 90.0),
            (105.0, 0.0, 95.0, 20.0),
        ],
        &["P container", "Pa", "Pb"],
    );

    let x2 = "<div id=case style='width:300px;column-count:3;column-gap:10px;height:100px;column-fill:auto'>\
        <div class=item id=X2a style='margin-top:10px'></div>\
        <div class=item id=X2b style='height:80px'></div>\
        <div class=item id=X2c style='margin-top:10px'></div></div>";
    assert_rects(
        &rects(x2, &["#case", "#X2a", "#X2b", "#X2c"]),
        &[
            (0.0, 0.0, 300.0, 100.0),
            (0.0, 10.0, 93.33, 20.0),
            (103.33, 0.0, 93.33, 80.0),
            (206.67, 0.0, 93.33, 20.0),
        ],
        &["X2 container", "X2a", "X2b", "X2c"],
    );

    let x3 = "<div id=case style='width:300px;column-count:3;column-gap:10px'>\
        <div class=item id=X3a style='margin-top:10px'></div>\
        <div class=item id=X3b style='height:80px'></div></div>";
    assert_rects(
        &rects(x3, &["#case", "#X3a", "#X3b"]),
        &[
            (0.0, 0.0, 300.0, 80.0),
            (0.0, 10.0, 93.33, 20.0),
            (103.33, 0.0, 93.33, 80.0),
        ],
        &["X3 container", "X3a", "X3b"],
    );
}

#[test]
fn bordered_block_split_slices_edges() {
    let body = "<div id=case style='width:200px;column-count:2;column-gap:10px;height:50px'>\
        <div id=Tb style='border:2px solid;padding:4px;height:70px'>\
        <div class=item id=Ti1></div><div class=item id=Ti2></div>\
        <div class=item id=Ti3></div><div class=item id=Ti4></div></div></div>";
    assert_rects(
        &client_rects(body, "#Tb"),
        &[(0.0, 0.0, 95.0, 46.0), (105.0, 0.0, 95.0, 36.0)],
        &["Tb first column", "Tb second column"],
    );
    assert_rects(
        &rects(body, &["#case", "#Ti1", "#Ti2", "#Ti3", "#Ti4"]),
        &[
            (0.0, 0.0, 200.0, 50.0),
            (6.0, 6.0, 83.0, 20.0),
            (6.0, 26.0, 83.0, 20.0),
            (111.0, 0.0, 83.0, 20.0),
            (111.0, 20.0, 83.0, 20.0),
        ],
        &["T container", "Ti1", "Ti2", "Ti3", "Ti4"],
    );
}

#[test]
fn nested_columns_use_normal_gap() {
    let body = "<div id=outer style='width:784px;column-count:2;column-fill:auto;height:100px'>\
        <div id=inner style='height:50px'></div></div>";
    assert_rects(
        &rects(body, &["#outer", "#inner"]),
        &[(0.0, 0.0, 784.0, 100.0), (0.0, 0.0, 384.0, 50.0)],
        &["outer", "inner"],
    );
}

#[test]
fn split_box_hit_test_in_each_column() {
    let body = "<div id=case style='width:200px;column-count:2;column-gap:10px;height:50px'>\
        <div id=Mb style='height:80px'>\
        <div class=item id=Mi1></div><div class=item id=Mi2></div>\
        <div class=item id=Mi3></div><div class=item id=Mi4></div></div></div>";
    let dom = DomHandle::new(&page(body), "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let block = dom.query_selector("#Mb").expect("query parses");
    assert!(block > 0);
    let walks_to = |hit: i32, target: i32| -> bool {
        if hit < 0 {
            return false;
        }
        let mut cur = hit as u32;
        for _ in 0..16 {
            if cur as i32 == target {
                return true;
            }
            match dom.parent_id(cur) {
                p if p < 0 => return false,
                p => cur = p as u32,
            }
        }
        false
    };
    assert!(
        walks_to(dom.element_from_point(50.0, 10.0), block),
        "column 1 hits the split block"
    );
    assert!(
        walks_to(dom.element_from_point(150.0, 10.0), block),
        "column 2 hits the split block"
    );
    assert!(
        !walks_to(dom.element_from_point(300.0, 10.0), block),
        "outside the container does not hit the split block"
    );
}

#[test]
fn column_height_uses_the_column_bottom_not_the_nearest_cut() {
    let t1 = "<div id=case style='width:200px;column-count:2;height:100px;column-gap:0'>\
        <div id=Ta style='height:20px'></div><div id=Tb style='height:60px'></div></div>";
    assert_rects(
        &client_rects(t1, "#Tb"),
        &[(0.0, 20.0, 100.0, 20.0), (100.0, 0.0, 100.0, 40.0)],
        &["T1 Tb first column", "T1 Tb second column"],
    );

    let t2 = "<div id=case style='width:200px;column-count:2;height:100px;column-gap:0'>\
        <div id=Ta style='height:20px'></div>\
        <div id=Tb style='height:60px;break-inside:avoid'></div></div>";
    assert_rects(
        &client_rects(t2, "#Tb"),
        &[(100.0, 0.0, 100.0, 60.0)],
        &["T2 Tb"],
    );

    let t3 = "<div id=case style='width:300px;column-count:3;height:100px;column-gap:0'>\
        <div id=Ta style='height:200px'></div></div>";
    assert_rects(
        &client_rects(t3, "#Ta"),
        &[
            (0.0, 0.0, 100.0, 66.67),
            (100.0, 0.0, 100.0, 66.67),
            (200.0, 0.0, 100.0, 66.66),
        ],
        &["T3 Ta first", "T3 Ta second", "T3 Ta third"],
    );
}

#[test]
fn column_balance_splits_only_when_an_avoid_box_starts_the_column() {
    let t4 = "<div id=case style='width:500px;column-count:3;height:30px;column-gap:10px'>\
        <div id=Ta style='break-inside:avoid;min-height:40px'></div>\
        <div id=Tb style='break-inside:avoid;min-height:40px'></div></div>";
    assert_rects(
        &client_rects(t4, "#Ta"),
        &[(0.0, 0.0, 160.0, 30.0), (170.0, 0.0, 160.0, 10.0)],
        &["T4 Ta first", "T4 Ta second"],
    );
    assert_rects(
        &client_rects(t4, "#Tb"),
        &[(340.0, 0.0, 160.0, 30.0), (510.0, 0.0, 160.0, 10.0)],
        &["T4 Tb first", "T4 Tb second"],
    );

    let t7 = "<div id=case style='width:500px;column-count:3;height:100px;column-gap:10px'>\
        <div id=Ta style='height:50px'></div><div id=Tb style='height:50px'></div>\
        <div id=Tc style='height:50px'></div><div id=Td style='height:50px'></div></div>";
    assert_rects(
        &client_rects(t7, "#Tb"),
        &[(0.0, 50.0, 160.0, 16.67), (170.0, 0.0, 160.0, 33.33)],
        &["T7 Tb first", "T7 Tb second"],
    );
    assert_rects(
        &client_rects(t7, "#Tc"),
        &[(170.0, 33.33, 160.0, 33.34), (340.0, 0.0, 160.0, 16.66)],
        &["T7 Tc first", "T7 Tc second"],
    );
    assert_rects(
        &client_rects(t7, "#Td"),
        &[(340.0, 16.66, 160.0, 50.0)],
        &["T7 Td"],
    );

    let t10 = "<div id=case style='width:500px;column-count:3;height:50px;column-gap:10px'>\
        <div id=Ta style='break-inside:avoid;min-height:40px'></div></div>";
    assert_rects(
        &client_rects(t10, "#Ta"),
        &[(0.0, 0.0, 160.0, 40.0)],
        &["T10 Ta"],
    );
}

fn doc_rects(html: &str, selectors: &[&str]) -> Vec<(f32, f32, f32, f32)> {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    selectors
        .iter()
        .map(|selector| {
            let id = dom.query_selector(selector).expect("query parses");
            assert!(id > 0, "selector must match: {selector}");
            dom.test_get_inline_aware_rect(id as u32)
        })
        .collect()
}

fn doc_client_rects(html: &str, selector: &str) -> Vec<(f32, f32, f32, f32)> {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id > 0, "selector must match: {selector}");
    dom.test_client_rects(id as u32)
}

#[test]
fn vertical_rl_columns_place_and_split() {
    let v1 = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-rl}\
        .m{columns:2;column-gap:0;inline-size:200px;block-size:100px}\
        .m>div{width:40px;height:50px}</style>\
        <div class=m id=m><div id=a></div><div id=b></div></div>";
    assert_rects(
        &doc_rects(v1, &["#m", "#a", "#b"]),
        &[
            (700.0, 0.0, 100.0, 200.0),
            (760.0, 0.0, 40.0, 50.0),
            (760.0, 100.0, 40.0, 50.0),
        ],
        &["v1 m", "v1 a", "v1 b"],
    );
    let v2 = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-rl}\
        .m{columns:2;column-gap:0;inline-size:200px;block-size:100px;direction:rtl}\
        .m>div{width:40px;height:50px}</style>\
        <div class=m id=m><div id=a></div><div id=b></div></div>";
    assert_rects(
        &doc_rects(v2, &["#m", "#a", "#b"]),
        &[
            (700.0, 0.0, 100.0, 200.0),
            (760.0, 150.0, 40.0, 50.0),
            (760.0, 50.0, 40.0, 50.0),
        ],
        &["v2 m", "v2 a", "v2 b"],
    );
    let v3 = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-rl}\
        .m{columns:2;column-gap:0;inline-size:200px;block-size:100px}\
        .m>div{width:40px;height:120px}</style>\
        <div class=m id=m><div id=a></div><div id=b></div></div>";
    assert_rects(
        &doc_rects(v3, &["#m", "#a", "#b"]),
        &[
            (700.0, 0.0, 100.0, 200.0),
            (760.0, 0.0, 40.0, 120.0),
            (760.0, 100.0, 40.0, 120.0),
        ],
        &["v3 m", "v3 a", "v3 b"],
    );
    let v10 = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-rl}\
        .m{columns:2;column-fill:auto;column-gap:0;inline-size:200px;block-size:100px}\
        .m>div{width:40px;height:60px}</style>\
        <div class=m id=m><div id=a></div><div id=b></div><div id=c></div></div>";
    assert_rects(
        &doc_rects(v10, &["#m", "#a", "#b"]),
        &[
            (700.0, 0.0, 100.0, 200.0),
            (760.0, 0.0, 40.0, 60.0),
            (720.0, 0.0, 40.0, 60.0),
        ],
        &["v10 m", "v10 a", "v10 b"],
    );
    assert_rects(
        &doc_client_rects(v10, "#c"),
        &[(700.0, 0.0, 20.0, 60.0), (780.0, 100.0, 20.0, 60.0)],
        &["v10 c first", "v10 c second"],
    );
}

#[test]
fn vertical_lr_columns_place_and_split() {
    let v4 = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-lr}\
        .m{columns:2;column-gap:10px;inline-size:200px;block-size:100px}\
        .m>div{width:40px;height:120px}</style>\
        <div class=m id=m><div id=a></div><div id=b></div></div>";
    assert_rects(
        &doc_rects(v4, &["#m", "#a", "#b"]),
        &[
            (0.0, 0.0, 100.0, 200.0),
            (0.0, 0.0, 40.0, 120.0),
            (0.0, 105.0, 40.0, 120.0),
        ],
        &["v4 m", "v4 a", "v4 b"],
    );
    let v5 = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-lr}\
        .m{columns:2;column-gap:10px;inline-size:200px;block-size:100px;direction:rtl}\
        .m>div{width:40px;height:120px}</style>\
        <div class=m id=m><div id=a></div><div id=b></div></div>";
    assert_rects(
        &doc_rects(v5, &["#m", "#a", "#b"]),
        &[
            (0.0, 0.0, 100.0, 200.0),
            (0.0, 80.0, 40.0, 120.0),
            (0.0, -25.0, 40.0, 120.0),
        ],
        &["v5 m", "v5 a", "v5 b"],
    );
    let v11 = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-lr}\
        .m{columns:2;column-fill:auto;column-gap:0;inline-size:200px;block-size:100px;direction:rtl}\
        .m>div{width:40px;height:60px}</style>\
        <div class=m id=m><div id=a></div><div id=b></div><div id=c></div></div>";
    assert_rects(
        &doc_rects(v11, &["#m", "#a", "#b"]),
        &[
            (0.0, 0.0, 100.0, 200.0),
            (0.0, 140.0, 40.0, 60.0),
            (40.0, 140.0, 40.0, 60.0),
        ],
        &["v11 m", "v11 a", "v11 b"],
    );
    assert_rects(
        &doc_client_rects(v11, "#c"),
        &[(80.0, 140.0, 20.0, 60.0), (0.0, 40.0, 20.0, 60.0)],
        &["v11 c first", "v11 c second"],
    );
    let v14 = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-lr}\
        .m{columns:2;column-fill:auto;column-gap:0;inline-size:160px;block-size:60px}\
        .c{position:relative;inline-size:80px;block-size:120px}\
        .a{position:absolute;inset-block-end:0;inset-inline-end:0;width:20px;height:40px}</style>\
        <div class=m id=m><div class=c id=c><div class=a id=a></div></div></div>";
    assert_rects(
        &doc_client_rects(v14, "#c"),
        &[(0.0, 0.0, 60.0, 80.0), (0.0, 80.0, 60.0, 80.0)],
        &["v14 c first", "v14 c second"],
    );
    assert_rects(
        &doc_rects(v14, &["#a"]),
        &[(40.0, 120.0, 20.0, 40.0)],
        &["v14 a"],
    );
    let v14b = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-lr}\
        .m{columns:2;column-fill:auto;column-gap:0;inline-size:160px;block-size:60px}\
        .c{position:relative;inline-size:80px;block-size:120px}\
        .a{position:absolute;inset-block-start:0;inset-inline-start:0;width:20px;height:40px}</style>\
        <div class=m id=m><div class=c id=c><div class=a id=a></div></div></div>";
    assert_rects(
        &doc_rects(v14b, &["#a"]),
        &[(0.0, 0.0, 20.0, 40.0)],
        &["v14b a"],
    );
}

#[test]
fn vertical_avoid_splits_along_block_axis() {
    let html = |mode: &str, dir: &str| {
        format!(
            "<!DOCTYPE html><style>body{{margin:0;writing-mode:{mode}}}\
            .m{{columns:3;column-gap:10px;inline-size:500px;block-size:30px;direction:{dir}}}\
            .m>div{{width:40px;height:160px;break-inside:avoid;min-block-size:40px}}</style>\
            <div class=m id=m><div id=a></div><div id=b></div></div>"
        )
    };
    let rl_ltr = html("vertical-rl", "ltr");
    assert_rects(
        &doc_rects(&rl_ltr, &["#m"]),
        &[(770.0, 0.0, 30.0, 500.0)],
        &["v6 m"],
    );
    assert_rects(
        &doc_client_rects(&rl_ltr, "#a"),
        &[(770.0, 0.0, 30.0, 160.0), (790.0, 170.0, 10.0, 160.0)],
        &["v6 a first", "v6 a second"],
    );
    assert_rects(
        &doc_client_rects(&rl_ltr, "#b"),
        &[(770.0, 340.0, 30.0, 160.0), (790.0, 510.0, 10.0, 160.0)],
        &["v6 b first", "v6 b second"],
    );
    let rl_rtl = html("vertical-rl", "rtl");
    assert_rects(
        &doc_client_rects(&rl_rtl, "#a"),
        &[(770.0, 340.0, 30.0, 160.0), (790.0, 170.0, 10.0, 160.0)],
        &["v7 a first", "v7 a second"],
    );
    assert_rects(
        &doc_client_rects(&rl_rtl, "#b"),
        &[(770.0, 0.0, 30.0, 160.0), (790.0, -170.0, 10.0, 160.0)],
        &["v7 b first", "v7 b second"],
    );
    let lr_ltr = html("vertical-lr", "ltr");
    assert_rects(
        &doc_client_rects(&lr_ltr, "#a"),
        &[(0.0, 0.0, 30.0, 160.0), (0.0, 170.0, 10.0, 160.0)],
        &["v8 a first", "v8 a second"],
    );
    assert_rects(
        &doc_client_rects(&lr_ltr, "#b"),
        &[(0.0, 340.0, 30.0, 160.0), (0.0, 510.0, 10.0, 160.0)],
        &["v8 b first", "v8 b second"],
    );
    let lr_rtl = html("vertical-lr", "rtl");
    assert_rects(
        &doc_client_rects(&lr_rtl, "#a"),
        &[(0.0, 340.0, 30.0, 160.0), (0.0, 170.0, 10.0, 160.0)],
        &["v9 a first", "v9 a second"],
    );
    assert_rects(
        &doc_client_rects(&lr_rtl, "#b"),
        &[(0.0, 0.0, 30.0, 160.0), (0.0, -170.0, 10.0, 160.0)],
        &["v9 b first", "v9 b second"],
    );
}

#[test]
fn horizontal_rtl_columns_place_from_inline_end() {
    let rtl = "<!DOCTYPE html><style>body{margin:0}\
        .m{columns:2;column-gap:10px;width:200px;height:100px;direction:rtl}\
        .m>div{width:60px;height:40px}</style>\
        <div class=m id=m><div id=a></div><div id=b></div></div>";
    assert_rects(
        &doc_rects(rtl, &["#m", "#a", "#b"]),
        &[
            (0.0, 0.0, 200.0, 100.0),
            (140.0, 0.0, 60.0, 40.0),
            (35.0, 0.0, 60.0, 40.0),
        ],
        &["v13 m", "v13 a", "v13 b"],
    );
    let ltr = "<!DOCTYPE html><style>body{margin:0}\
        .m{columns:2;column-gap:10px;width:200px;height:100px}\
        .m>div{width:60px;height:40px}</style>\
        <div class=m id=m><div id=a></div><div id=b></div></div>";
    assert_rects(
        &doc_rects(ltr, &["#m", "#a", "#b"]),
        &[
            (0.0, 0.0, 200.0, 100.0),
            (0.0, 0.0, 60.0, 40.0),
            (105.0, 0.0, 60.0, 40.0),
        ],
        &["v15 m", "v15 a", "v15 b"],
    );
}

#[test]
fn nested_columns_cap_height_and_use_own_columns() {
    let n3 = "<!DOCTYPE html><style>body{margin:0}\
        .o{columns:2;column-fill:auto;height:100px;width:400px;column-gap:0}\
        .i{columns:2;column-fill:auto}.i>div{height:50px}</style>\
        <div class=o id=o><div class=i id=i><div id=a></div><div id=b></div>\
        <div id=c></div><div id=d></div></div></div>";
    assert_rects(
        &doc_rects(n3, &["#o", "#i", "#a", "#b", "#c", "#d"]),
        &[
            (0.0, 0.0, 400.0, 100.0),
            (0.0, 0.0, 200.0, 100.0),
            (0.0, 0.0, 92.0, 50.0),
            (0.0, 50.0, 92.0, 50.0),
            (108.0, 0.0, 92.0, 50.0),
            (108.0, 50.0, 92.0, 50.0),
        ],
        &["n3 o", "n3 i", "n3 a", "n3 b", "n3 c", "n3 d"],
    );
    let n4 = "<!DOCTYPE html><style>body{margin:0}\
        .o{columns:2;column-fill:auto;height:100px;width:400px;column-gap:0}\
        .i{columns:2}.i>div{height:30px}</style>\
        <div class=o id=o><div class=i id=i><div id=a></div><div id=b></div>\
        <div id=c></div><div id=d></div></div></div>";
    assert_rects(
        &doc_rects(n4, &["#o", "#i", "#a", "#b", "#c", "#d"]),
        &[
            (0.0, 0.0, 400.0, 100.0),
            (0.0, 0.0, 200.0, 60.0),
            (0.0, 0.0, 92.0, 30.0),
            (0.0, 30.0, 92.0, 30.0),
            (108.0, 0.0, 92.0, 30.0),
            (108.0, 30.0, 92.0, 30.0),
        ],
        &["n4 o", "n4 i", "n4 a", "n4 b", "n4 c", "n4 d"],
    );
    let n5 = "<!DOCTYPE html><style>body{margin:0}\
        .o{columns:2;column-fill:auto;height:100px;width:400px;column-gap:0}\
        .i{columns:2;column-fill:auto;height:150px}.i>div{height:50px}</style>\
        <div class=o id=o><div class=i id=i><div id=a></div><div id=b></div>\
        <div id=c></div><div id=d></div></div></div>";
    assert_rects(
        &doc_client_rects(n5, "#i"),
        &[(0.0, 0.0, 200.0, 100.0), (200.0, 0.0, 200.0, 50.0)],
        &["n5 i first", "n5 i second"],
    );
    assert_rects(
        &doc_rects(n5, &["#a", "#b", "#c", "#d"]),
        &[
            (0.0, 0.0, 92.0, 50.0),
            (0.0, 50.0, 92.0, 50.0),
            (108.0, 0.0, 92.0, 50.0),
            (108.0, 50.0, 92.0, 50.0),
        ],
        &["n5 a", "n5 b", "n5 c", "n5 d"],
    );
    let n6 = "<!DOCTYPE html><style>body{margin:0;writing-mode:vertical-rl}\
        .o{columns:2;column-fill:auto;inline-size:400px;block-size:100px;column-gap:0}\
        .i{columns:2;column-fill:auto;inline-size:200px}.i>div{width:50px;height:50px}</style>\
        <div class=o id=o><div class=i id=i><div id=a></div><div id=b></div>\
        <div id=c></div><div id=d></div></div></div>";
    assert_rects(
        &doc_rects(n6, &["#o", "#i", "#a", "#b", "#c", "#d"]),
        &[
            (700.0, 0.0, 100.0, 400.0),
            (700.0, 0.0, 100.0, 200.0),
            (750.0, 0.0, 50.0, 50.0),
            (700.0, 0.0, 50.0, 50.0),
            (750.0, 108.0, 50.0, 50.0),
            (700.0, 108.0, 50.0, 50.0),
        ],
        &["n6 o", "n6 i", "n6 a", "n6 b", "n6 c", "n6 d"],
    );
}

#[test]
fn size_containment_is_monolithic_in_columns() {
    let contained = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:10;width:100px;column-gap:0'>\
        <div><div id=inner style='contain:size;height:100px'></div>\
        <div style='break-before:column'></div></div></div>";
    assert_rect(
        doc_rects(contained, &["#case"])[0],
        (0.0, 0.0, 100.0, 100.0),
        "contained container",
    );
    assert_rect(
        doc_rects(contained, &["#inner"])[0],
        (0.0, 0.0, 10.0, 100.0),
        "contained child",
    );
    assert_eq!(doc_client_rects(contained, "#inner").len(), 1);

    let plain = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:10;width:100px;column-gap:0'>\
        <div><div id=inner style='height:100px'></div>\
        <div style='break-before:column'></div></div></div>";
    assert_rect(
        doc_rects(plain, &["#case"])[0],
        (0.0, 0.0, 100.0, 11.13),
        "plain container",
    );

    let two_contained = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div id=child style='contain:size;height:100px'></div></div>";
    assert_rect(
        doc_rects(two_contained, &["#case"])[0],
        (0.0, 0.0, 100.0, 100.0),
        "two contained container",
    );
    assert_eq!(doc_client_rects(two_contained, "#child").len(), 1);

    let two_plain = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div id=child style='height:100px'></div></div>";
    assert_rect(
        doc_rects(two_plain, &["#case"])[0],
        (0.0, 0.0, 100.0, 50.0),
        "two plain container",
    );
}

#[test]
fn balancing_honours_forced_and_avoided_breaks() {
    let forced = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:3;width:100px;column-gap:0'>\
        <div style='break-after:column;height:10px'></div>\
        <div id=second style='height:100px'></div></div>";
    assert_rect(
        doc_rects(forced, &["#case"])[0],
        (0.0, 0.0, 100.0, 50.0),
        "forced container",
    );
    assert_rects(
        &doc_client_rects(forced, "#second"),
        &[(33.33, 0.0, 33.33, 50.0), (66.67, 0.0, 33.33, 50.0)],
        &["forced second 1", "forced second 2"],
    );

    let overflow = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div style='break-after:column;height:10px'></div>\
        <div style='break-after:column;height:10px'></div>\
        <div style='break-after:column;height:10px'></div>\
        <div id=last style='contain:size;height:100px'></div></div>";
    assert_rect(
        doc_rects(overflow, &["#case"])[0],
        (0.0, 0.0, 100.0, 100.0),
        "overflow container",
    );
    assert_rect(
        doc_rects(overflow, &["#last"])[0],
        (150.0, 0.0, 50.0, 100.0),
        "overflow last",
    );

    let avoid = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div style='height:25px'></div><div style='height:50px'></div>\
        <div id=third style='break-before:avoid;height:25px'></div>\
        <div id=fourth style='height:50px'></div></div>";
    assert_rect(
        doc_rects(avoid, &["#case"])[0],
        (0.0, 0.0, 100.0, 100.0),
        "avoid container",
    );
    assert_rect(
        doc_rects(avoid, &["#third"])[0],
        (0.0, 75.0, 50.0, 25.0),
        "avoid third",
    );
    assert_rect(
        doc_rects(avoid, &["#fourth"])[0],
        (50.0, 0.0, 50.0, 50.0),
        "avoid fourth",
    );

    let inner_forced = "<!DOCTYPE html><style>body{margin:8px}</style>\
        <div id=case style='columns:2;width:100px;height:100px;column-gap:0'><div>\
        <div style='break-before:column;height:20px'></div>\
        <div style='break-before:column;height:40px'></div>\
        <div id=third style='break-before:column;height:100px'></div></div></div>";
    assert_rect(
        doc_rects(inner_forced, &["#case"])[0],
        (8.0, 8.0, 100.0, 100.0),
        "inner forced container",
    );
    assert_rect(
        doc_rects(inner_forced, &["#third"])[0],
        (108.0, 8.0, 50.0, 100.0),
        "inner forced third",
    );
}

#[test]
fn max_height_limits_auto_column_height() {
    let auto = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;column-fill:auto;width:200px;column-gap:0;max-height:200px'>\
        <div id=child style='height:400px'></div></div>";
    assert_rects(
        &doc_client_rects(auto, "#child"),
        &[(0.0, 0.0, 100.0, 200.0), (100.0, 0.0, 100.0, 200.0)],
        &["auto child 1", "auto child 2"],
    );

    let stretch = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;column-fill:auto;width:100px;column-gap:0;max-height:100px'>\
        <div id=child style='height:200px'></div></div>";
    assert_rects(
        &doc_client_rects(stretch, "#child"),
        &[(0.0, 0.0, 50.0, 100.0), (50.0, 0.0, 50.0, 100.0)],
        &["stretch child 1", "stretch child 2"],
    );
}

#[test]
fn auto_height_uses_the_chosen_column_height() {
    let overflow = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div id=outer style='height:20px'><div id=inner style='height:200px'></div></div></div>";
    assert_rect(
        doc_rects(overflow, &["#case"])[0],
        (0.0, 0.0, 100.0, 100.0),
        "overflow container",
    );
    assert_rect(
        doc_rects(overflow, &["#outer"])[0],
        (0.0, 0.0, 50.0, 20.0),
        "overflow outer",
    );

    let single = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div id=child style='height:20px'></div></div>";
    assert_rect(
        doc_rects(single, &["#case"])[0],
        (0.0, 0.0, 100.0, 10.0),
        "single container",
    );

    let siblings = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div id=first style='height:20px'><div style='height:200px'></div></div>\
        <div id=second style='height:20px'></div></div>";
    assert_rect(
        doc_rects(siblings, &["#case"])[0],
        (0.0, 0.0, 100.0, 100.0),
        "siblings container",
    );
    assert_rects(
        &doc_rects(siblings, &["#first", "#second"]),
        &[(0.0, 0.0, 50.0, 20.0), (0.0, 20.0, 50.0, 20.0)],
        &["siblings first", "siblings second"],
    );
}

#[test]
fn column_breaks_stay_outside_block_start_border_and_padding() {
    let border_padding = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div id=child style='padding-top:50px;border-top:50px solid'></div></div>";
    assert_rect(
        doc_rects(border_padding, &["#case"])[0],
        (0.0, 0.0, 100.0, 100.0),
        "border padding container",
    );
    assert_eq!(doc_client_rects(border_padding, "#child").len(), 1);

    let tall = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div id=child style='padding-top:40px;border-top:40px solid;height:20px'></div></div>";
    assert_rect(
        doc_rects(tall, &["#case"])[0],
        (0.0, 0.0, 100.0, 80.0),
        "tall container",
    );
    assert_eq!(doc_client_rects(tall, "#child").len(), 2);

    let inline = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:3;width:100px;column-gap:0;font-size:0;line-height:0'>\
        <div id=child style='padding-top:20px'>\
        <span style='display:inline-block;vertical-align:top;width:20px;height:40px'></span>\
        </div></div>";
    assert_rect(
        doc_rects(inline, &["#case"])[0],
        (0.0, 0.0, 100.0, 60.0),
        "inline container",
    );
    assert_eq!(doc_client_rects(inline, "#child").len(), 1);
}

#[test]
fn float_margins_count_in_columns() {
    let wide = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div id=float style='float:left;width:100%;height:20px;margin:40px 0'></div></div>";
    assert_rect(
        doc_rects(wide, &["#case"])[0],
        (0.0, 0.0, 100.0, 50.0),
        "wide float container",
    );
    assert_rects(
        &doc_client_rects(wide, "#float"),
        &[(0.0, 40.0, 50.0, 10.0), (50.0, 0.0, 50.0, 10.0)],
        &["start of the float", "rest of the float"],
    );

    let narrow = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:2;width:100px;column-gap:0'>\
        <div id=float style='float:left;width:100%;height:20px;margin:10px 0'></div></div>";
    assert_rect(
        doc_rects(narrow, &["#case"])[0],
        (0.0, 0.0, 100.0, 20.0),
        "narrow float container",
    );

    let line = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=case style='columns:1;width:100px;column-gap:0;line-height:20px;font-size:0'>\
        <div id=float style='float:left;width:50px;height:20px;margin:40px 0'></div>\
        <div><span style='display:inline-block;vertical-align:top;width:20px;height:10px'></span></div></div>";
    assert_rect(
        doc_rects(line, &["#case"])[0],
        (0.0, 0.0, 100.0, 100.0),
        "line float container",
    );
}

fn fragment_baseline(html: &str, selector: &str) -> Option<f32> {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id > 0, "selector must match: {selector}");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let fragment = tree.fragments_for_node(node).first().copied()?;
    tree.get(fragment)?.first_baseline()
}

#[test]
fn multicol_first_baseline_is_the_highest_column_baseline() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=m style='columns:2;column-gap:0;width:100px;height:100px;column-fill:auto;font-size:0'>\
        <div style='break-after:column;line-height:40px'>\
        <span style='display:inline-block;width:10px;height:40px'></span></div>\
        <div style='line-height:10px'>\
        <span style='display:inline-block;width:10px;height:10px'></span></div></div>";
    let baseline = fragment_baseline(html, "#m").expect("baseline");
    assert!(
        (baseline - 10.0).abs() < 0.02,
        "multicol first baseline: got {baseline}, want 10"
    );
}

#[test]
fn multicol_intrinsic_width_uses_column_count_and_width() {
    let narrow = "<!DOCTYPE html><style>body{margin:0;line-height:0}</style>\
        <div id=case style='display:inline-block;vertical-align:top;column-count:2;column-gap:25%;font-size:0;line-height:0'>\
        <div style='display:inline-block;width:20px;height:10px'></div></div>";
    assert_rect(
        doc_rects(narrow, &["#case"])[0],
        (0.0, 0.0, 40.0, 10.0),
        "narrow intrinsic",
    );

    let wide = "<!DOCTYPE html><style>body{margin:0;line-height:0}</style>\
        <div id=case style='display:inline-block;vertical-align:top;column-count:2;column-gap:25%;font-size:0;line-height:0'>\
        <div style='display:inline-block;width:120px;height:10px'></div></div>";
    assert_rect(
        doc_rects(wide, &["#case"])[0],
        (0.0, 0.0, 240.0, 10.0),
        "wide intrinsic",
    );

    let width_only = "<!DOCTYPE html><style>body{margin:0;line-height:0}</style>\
        <div id=case style='display:inline-block;vertical-align:top;column-width:100px;font-size:0;line-height:0'>\
        <div style='display:inline-block;width:20px;height:10px'></div></div>";
    assert_rect(
        doc_rects(width_only, &["#case"])[0],
        (0.0, 0.0, 100.0, 10.0),
        "width only intrinsic",
    );
}

#[test]
fn column_offset_keeps_a_leading_margin() {
    let html = "<!DOCTYPE html><style>body{margin:0}</style>\
        <div id=m style='columns:2;column-gap:0;width:100px'>\
        <div id=c style='height:20px;margin-top:8px;break-inside:avoid'></div></div>";
    assert_rects(
        &doc_rects(html, &["#m", "#c"]),
        &[(0.0, 0.0, 100.0, 28.0), (0.0, 8.0, 50.0, 20.0)],
        &["margin m", "margin c"],
    );
}

#[test]
fn orphans_and_widows_avoid_short_column_fragments() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
        #m{columns:2;column-gap:0;width:400px;line-height:20px;font-size:15px}\
        .sp{column-span:all;height:30px}\
        .s{display:inline-block;vertical-align:1px;width:30px;height:10px}</style>\
        <div id=m>\
        <span class=s id=a1></span><br><span class=s id=a2></span><br>\
        <div class=sp id=sp></div>\
        <span class=s id=b1></span><br><span class=s id=b2></span><br>\
        <span class=s id=b3></span><br><span class=s id=b4></span><br>\
        <span class=s id=b5></span><br><span class=s id=b6></span></div>";
    assert_rects(
        &doc_rects(
            html,
            &[
                "#a1", "#a2", "#sp", "#b1", "#b2", "#b3", "#b4", "#b5", "#b6",
            ],
        ),
        &[
            (0.0, 5.0, 30.0, 10.0),
            (0.0, 25.0, 30.0, 10.0),
            (0.0, 40.0, 400.0, 30.0),
            (0.0, 75.0, 30.0, 10.0),
            (0.0, 95.0, 30.0, 10.0),
            (0.0, 115.0, 30.0, 10.0),
            (200.0, 75.0, 30.0, 10.0),
            (200.0, 95.0, 30.0, 10.0),
            (200.0, 115.0, 30.0, 10.0),
        ],
        &["a1", "a2", "sp", "b1", "b2", "b3", "b4", "b5", "b6"],
    );
}

/// A page with columns 100px wide.
fn narrow_columns(body: &str) -> String {
    format!(
        "<!DOCTYPE html><style>body{{margin:0}}\
         .m{{columns:2;column-gap:0;width:200px;column-fill:auto}}\
         .k{{box-decoration-break:clone;border:5px solid}}</style>{body}"
    )
}

#[test]
fn cloned_edges_come_back_in_each_column() {
    let split = narrow_columns(
        "<div class=m style='height:100px'><div style='height:80px'></div>\
         <div id=a class=k><div id=a1 style='height:50px'></div></div></div>",
    );
    assert_rects(
        &doc_client_rects(&split, "#a"),
        &[(0.0, 80.0, 100.0, 20.0), (100.0, 0.0, 100.0, 50.0)],
        &["box first", "box second"],
    );
    assert_rects(
        &doc_client_rects(&split, "#a1"),
        &[(5.0, 85.0, 90.0, 10.0), (105.0, 5.0, 90.0, 40.0)],
        &["content first", "content second"],
    );
    let nested = narrow_columns(
        "<div class=m style='height:100px'><div id=d class=k><div id=e class=k>\
         <div id=f style='height:150px'></div></div></div></div>",
    );
    for (id, first, second) in [("#d", 100.0, 90.0), ("#e", 90.0, 80.0), ("#f", 80.0, 70.0)] {
        let heights: Vec<f32> = doc_client_rects(&nested, id).iter().map(|r| r.3).collect();
        assert_eq!(heights, [first, second], "{id}");
    }
    let no_room = narrow_columns(
        "<div class=m style='height:100px'><div style='height:90px'></div>\
         <div id=a class=k><div style='height:50px'></div></div></div>",
    );
    assert_rects(
        &doc_client_rects(&no_room, "#a"),
        &[(100.0, 0.0, 100.0, 60.0)],
        &["box without room"],
    );
}

#[test]
fn cloned_edges_count_in_balanced_and_in_low_columns() {
    let balanced = narrow_columns(
        "<div class=m style='column-fill:balance'>\
         <div id=a class=k><div style='height:100px'></div></div></div>",
    );
    assert_rects(
        &doc_client_rects(&balanced, "#a"),
        &[(0.0, 0.0, 100.0, 65.0), (100.0, 0.0, 100.0, 55.0)],
        &["balanced first", "balanced second"],
    );
    let low = narrow_columns(
        "<div class=m style='height:8px'><div id=a class=k><div style='height:3px'></div></div></div>",
    );
    assert_rects(
        &doc_client_rects(&low, "#a"),
        &[
            (0.0, 0.0, 100.0, 11.0),
            (100.0, 0.0, 100.0, 11.0),
            (200.0, 0.0, 100.0, 11.0),
        ],
        &["low first", "low second", "low third"],
    );
}

#[test]
fn end_padding_moves_to_the_next_column_as_a_whole() {
    let html = narrow_columns(
        "<div class=m style='height:100px'><div id=a style='padding:60px 0;height:30px'></div>\
         <div id=b style='height:3px'></div></div>",
    );
    assert_rects(
        &doc_client_rects(&html, "#a"),
        &[(0.0, 0.0, 100.0, 90.0), (100.0, 0.0, 100.0, 60.0)],
        &["padded first", "padded second"],
    );
    assert_rects(
        &doc_rects(&html, &["#b"]),
        &[(100.0, 60.0, 100.0, 3.0)],
        &["after"],
    );
}

#[test]
fn table_spacing_does_not_continue_in_the_next_column() {
    let table = |border: &str, rows: &str| {
        narrow_columns(&format!(
            "<style>td{{padding:0}}table{{width:100%;border-spacing:10px;{border}}}\
             td div{{height:20px}}</style><div class=m style='height:35px'>\
             <table id=t>{rows}</table><div id=n style='height:5px'></div></div>"
        ))
    };
    let row = "<tr><td><div></div>";
    let plain = table("", row);
    assert_rects(
        &doc_client_rects(&plain, "#t"),
        &[(0.0, 0.0, 100.0, 35.0)],
        &["table ends with the column"],
    );
    assert_rects(
        &doc_rects(&plain, &["#n"]),
        &[(100.0, 0.0, 100.0, 5.0)],
        &["next"],
    );
    let bordered = table("border:3px solid", row);
    assert_rects(
        &doc_client_rects(&bordered, "#t"),
        &[(0.0, 0.0, 100.0, 33.0), (100.0, 0.0, 100.0, 3.0)],
        &["table", "end border"],
    );
    let two = table("", "<tr><td><div></div><tr><td><div id=second></div>");
    assert_rects(
        &doc_rects(&two, &["#second"]),
        &[(110.0, 0.0, 80.0, 20.0)],
        &["second row"],
    );
    assert_rects(
        &doc_client_rects(&two, "#t"),
        &[(0.0, 0.0, 100.0, 35.0), (100.0, 0.0, 100.0, 30.0)],
        &["first rows", "other rows"],
    );
}

#[test]
fn a_table_moves_when_only_its_first_spacing_fits() {
    let html = narrow_columns(
        "<style>td{padding:0}table{width:100%;border-spacing:10px}</style>\
         <div class=m style='height:40px'><div style='height:30px'></div>\
         <table id=t><tr><td><div style='height:20px'></div></table></div>",
    );
    assert_rects(
        &doc_client_rects(&html, "#t"),
        &[(100.0, 0.0, 100.0, 40.0)],
        &["whole table"],
    );
}

#[test]
fn wrapped_rows_count_from_the_outer_column() {
    let page = |height: u32, content: &str| {
        narrow_columns(&format!(
            "<div class=m style='height:{height}px'>\
             <div style='height:8px'></div><div style='columns:2;column-gap:0;row-gap:13px;\
             column-fill:auto;column-height:60px;column-wrap:wrap'>{content}</div></div>"
        ))
    };
    let content = "<div id=a style='height:100px'></div>\
         <div id=s style='column-span:all;height:20px'></div><div id=b style='height:80px'></div>";
    let low = page(100, content);
    assert_rects(
        &doc_rects(&low, &["#s"]),
        &[(100.0, 0.0, 100.0, 20.0)],
        &["spanner in the next outer column"],
    );
    assert_rects(
        &doc_client_rects(&low, "#b"),
        &[(100.0, 20.0, 50.0, 40.0), (150.0, 20.0, 50.0, 40.0)],
        &["after first", "after second"],
    );
    // In an outer column with room for two rows, the spanner starts the second one.
    let high = page(200, content);
    assert_rects(
        &doc_rects(&high, &["#s"]),
        &[(0.0, 81.0, 100.0, 20.0)],
        &["spanner in the second row"],
    );
}

#[test]
fn uncut_content_skips_a_first_row_that_is_too_low() {
    let page = |second: &str| {
        narrow_columns(&format!(
            "<div class=m style='height:100px'><div style='height:8px'></div>\
             <div id=i style='columns:2;column-gap:0;column-fill:auto'>\
             <div id=a style='height:50px;break-inside:avoid'></div>\
             <div id=b style='height:{second};break-inside:avoid'></div></div></div>"
        ))
    };
    let tall = page("100px");
    assert_rects(
        &doc_rects(&tall, &["#a", "#b"]),
        &[(0.0, 8.0, 50.0, 50.0), (100.0, 0.0, 50.0, 100.0)],
        &["first", "tall"],
    );
    let fits = page("90px");
    assert_rects(
        &doc_rects(&fits, &["#b"]),
        &[(50.0, 8.0, 50.0, 90.0)],
        &["second that fits"],
    );
}

#[test]
fn a_line_overflows_a_column_that_is_too_low() {
    let html = narrow_columns(
        "<div class=m style='height:10px;line-height:20px;font-size:10px'>\
         <div id=a>a<br>b<br>c</div></div>",
    );
    assert_rects(
        &doc_client_rects(&html, "#a"),
        &[
            (0.0, 0.0, 100.0, 20.0),
            (100.0, 0.0, 100.0, 20.0),
            (200.0, 0.0, 100.0, 20.0),
        ],
        &["first line", "second line", "third line"],
    );
}

#[test]
fn many_boxes_that_avoid_breaks_stay_cheap() {
    let boxes = "<p>a</p>".repeat(6000);
    let html = format!(
        "<!DOCTYPE html><style>p{{margin:0;height:10px;break-before:avoid;break-inside:avoid}}</style>\
         <div style='columns:3'>{boxes}</div>"
    );
    let started = std::time::Instant::now();
    let dom = crate::DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}

#[test]
fn multicol_intrinsic_inline_size_matches_chrome() {
    let items = "<div class=item style=\"width:80px\"></div>".repeat(6);
    let span300 = "<div class=item style=\"width:300px;column-span:all\"></div>";
    let span200 = "<div class=item style=\"width:200px;column-span:all\"></div>";
    let width = |style: &str, extra: &str, items: &str| -> (f32, f32) {
        let html = format!(
            "<!DOCTYPE html><style>body{{margin:0}}.item{{height:10px}}</style>\
             <div id=a style=\"width:min-content;{style}\">{items}{extra}</div>\
             <div id=b style=\"width:max-content;{style}\">{items}{extra}</div>"
        );
        let dom = DomHandle::new(&html, "https://example.com/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let id = |s: &str| dom.query_selector(s).expect("query parses") as u32;
        let (a, b) = (
            dom.test_get_inline_aware_rect(id("#a")),
            dom.test_get_inline_aware_rect(id("#b")),
        );
        (a.2, b.2)
    };
    let one = "<div class=item style=\"width:80px\"></div>";
    let cases: [(&str, &str, &str, (f32, f32)); 10] = [
        ("column-count:3;column-gap:14px", "", &items, (268.0, 268.0)),
        ("column-count:3;column-gap:14px", "", one, (268.0, 268.0)),
        ("column-count:3", "", &items, (272.0, 272.0)),
        (
            "column-width:100px;column-gap:14px",
            "",
            &items,
            (80.0, 100.0),
        ),
        (
            "column-width:30px;column-gap:14px",
            "",
            &items,
            (30.0, 80.0),
        ),
        (
            "column-width:100px;column-count:2;column-gap:14px",
            "",
            &items,
            (80.0, 214.0),
        ),
        (
            "column-width:100px;column-count:3;column-gap:14px",
            "",
            &items,
            (80.0, 328.0),
        ),
        (
            "column-width:50px;column-count:3;column-gap:14px",
            "",
            &items,
            (50.0, 268.0),
        ),
        (
            "column-count:3;column-gap:14px",
            span300,
            &items,
            (300.0, 300.0),
        ),
        (
            "column-count:3;column-gap:14px",
            span200,
            &items,
            (268.0, 268.0),
        ),
    ];
    for (style, extra, content, want) in cases {
        let got = width(style, extra, content);
        assert!(
            (got.0 - want.0).abs() < 0.02 && (got.1 - want.1).abs() < 0.02,
            "{style}: got {got:?}, want {want:?}"
        );
    }
    let flex = |style: &str| -> f32 {
        let html = format!(
            "<!DOCTYPE html><style>body{{margin:0}}.item{{height:10px}}</style>\
             <div style=\"display:flex;width:300px\">\
             <div id=f style=\"{style};flex:0 0 auto\">{items}</div></div>"
        );
        let dom = DomHandle::new(&html, "https://example.com/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let id = dom.query_selector("#f").expect("query parses") as u32;
        dom.test_get_inline_aware_rect(id).2
    };
    assert_eq!(flex("column-count:3;column-gap:14px"), 268.0);
    assert_eq!(
        flex("column-width:100px;column-count:3;column-gap:14px"),
        328.0
    );
}
