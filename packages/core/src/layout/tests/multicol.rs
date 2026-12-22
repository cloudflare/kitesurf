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
