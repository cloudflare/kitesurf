// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pages of small boxes with the size that each formatting context gives them. Text is left out,
//! so that no number here depends on a font.

use crate::DomHandle;

const STYLE: &str = "<!DOCTYPE html><style>body{margin:0;font:16px/20px sans-serif}\
    i{display:inline-block;width:20px;height:10px;vertical-align:top}b{display:block;height:20px}\
    </style>";

/// Lay out `html` and compare the elements with an id to `want`: `id: x y width height` lines.
fn assert_boxes(html: &str, want: &str) {
    assert_page(&format!("{STYLE}{html}"), want);
}

pub(super) fn assert_page(page: &str, want: &str) {
    let dom = DomHandle::new(page, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let mut wrong = Vec::new();
    for line in want.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let (id, numbers) = line.split_once(": ").expect("a line is `id: numbers`");
        let want: Vec<f32> = numbers
            .split(' ')
            .map(|n| n.parse().expect("number"))
            .collect();
        let node = dom.query_selector(&format!("#{id}")).expect("query");
        assert!(node > 0, "no element with id {id}");
        let (x, y, width, height) = dom.test_get_inline_aware_rect(node as u32);
        let got = [x, y, width, height];
        if got.iter().zip(&want).any(|(a, b)| (a - b).abs() > 0.05) {
            wrong.push(format!("{id}: got {got:?}, want {want:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn only_the_first_line_of_a_block_is_indented() {
    assert_boxes(
        "<div style='text-indent:30px;width:200px'><i id=a></i><b></b><i id=after></i></div>\
         <div style='text-indent:30px;width:200px'><i id=float style='float:left'></i><i id=b></i></div>",
        "a: 30 0 20 10
         after: 0 40 20 10
         float: 0 60 20 10
         b: 50 60 20 10",
    );
}

#[test]
fn a_flex_box_shrinks_the_rows_of_a_grid() {
    assert_boxes(
        "<div style='display:flex;flex-direction:column;height:60px'>\
         <div id=grid style='display:grid;height:100px;grid-template-rows:1fr 1fr'>\
         <b id=top></b><b id=bottom></b></div></div>",
        "grid: 0 0 800 60
         top: 0 0 800 20
         bottom: 0 30 800 20",
    );
}

#[test]
fn space_around_centres_only_a_positioned_box_without_room() {
    assert_boxes(
        "<style>section{display:flex;width:4px;height:12px;justify-content:space-around;\
         margin-left:50px;position:relative}</style>\
         <section><div id=positioned style='position:absolute;width:8px;height:6px'></div></section>\
         <section><i id=in_flow style='flex:none'></i></section>",
        "positioned: 48 0 8 6
         in_flow: 50 12 20 10",
    );
}

#[test]
fn a_forced_column_break_keeps_the_margin_after_it() {
    assert_boxes(
        "<style>.c{columns:3;column-fill:auto;column-gap:0;width:300px;height:100px}\
         .p{break-before:column}.t{margin-top:10px}</style>\
         <div class=c><b style='margin-bottom:30px'></b><b class='p t' id=a></b></div>\
         <div class=c><b style='break-after:column;margin-bottom:30px'></b><b class=t id=b></b></div>\
         <div class=c><b></b><div id=outer style='border-top:4px solid'>\
         <b class='p t' id=c></b></div></div>\
         <div class=c><b style='height:90px'></b><b id=unforced style='margin-top:20px'></b></div>",
        "a: 100 10 100 20
         b: 100 110 100 20
         outer: 100 200 100 34
         c: 100 214 100 20
         unforced: 100 300 100 20",
    );
}

#[test]
fn percentages_in_tables_share_out_the_width() {
    assert_boxes(
        "<style>table{border-spacing:0;border-collapse:separate}td{padding:0}</style>\
         <table id=t1 style='width:200px;border-spacing:10px'>\
         <tr><td id=a1 style='padding:10%'><i></i><td id=a2><i></i></table>\
         <table style='width:200px'>\
         <tr><td id=b1 style='width:30%'><i></i><td id=b2 style='width:50%'><i></i></table>\
         <table style='width:200px'>\
         <tr><td id=c1 style='width:70%'><i></i><td id=c2 style='width:50%'><i></i></table>\
         <table id=t2><tr><td id=d1 style='width:25%'><i></i>\
         <td id=d2><i style='width:60px'></i></table>",
        "t1: 0 0 200 80
         a1: 10 10 85 60
         a2: 105 10 85 60
         b1: 0 80 75 20
         b2: 75 80 125 20
         c1: 0 100 140 20
         c2: 140 100 60 20
         t2: 0 120 80 20
         d1: 0 120 20 20
         d2: 20 120 60 20",
    );
}

#[test]
fn table_columns_and_cells_ignore_what_does_not_apply_to_them() {
    assert_boxes(
        "<style>table{border-spacing:0;border-collapse:separate}td{padding:0}</style>\
         <table><colgroup><col span=2 style='width:40px'><col style='width:60px'></colgroup>\
         <tr><td id=e1><i></i><td id=e2><i></i><td id=e3><i></i></table>\
         <table id=t3 style='width:120px;height:50px'></table>\
         <table><tr><td id=f1 style='max-height:5px;min-height:90px;height:10px'>\
         <i style='height:30px'></i></table>\
         <table><tr><td id=g1 style='min-width:50%'><i></i>\
         <td id=g2 style='max-width:10%'><i></i></table>",
        "e1: 0 0 40 20
         e2: 40 0 40 20
         e3: 80 0 60 20
         t3: 0 20 120 50
         f1: 0 70 20 30
         g1: 0 100 20 20
         g2: 20 100 20 20",
    );
}

#[test]
fn blocks_are_placed_with_their_limits_and_beside_floats() {
    assert_boxes(
        "<style>.c{display:flow-root;width:300px}.f{float:left;width:50px;height:30px}\
         .e{border:1px solid}</style>\
         <div class=c><b id=a1 style='max-width:100px;margin:0 auto'></b></div>\
         <div class=c><div class=f></div>\
         <b id=a2 style='display:flow-root;max-width:100px;margin:0 auto'></b></div>\
         <div class='c e' id=a3><div class=f></div>\
         <div style='clear:both;margin:40px 0 0'></div></div>\
         <div class='c e' id=a4><div class=f></div>\
         <div style='clear:both;margin:10px 0 15px'></div></div>\
         <div class='c e' id=a5><div class=f></div>\
         <div style='clear:both;margin:20px 0 5px'></div></div>\
         <div class=c><center><b id=a6 style='width:80px'></b></center></div>\
         <div class=c><div align=right><b id=a7 style='width:80px'></b></div></div>\
         <div style='float:left' id=a8><b class=f></b> <b class=f></b> <b class=f></b></div>",
        "a1: 100 0 100 20
         a2: 125 20 100 20
         a3: 0 50 302 42
         a4: 0 92 302 37
         a5: 0 129 302 32
         a6: 110 161 80 20
         a7: 220 181 80 20
         a8: 0 201 150 30",
    );
}

#[test]
fn a_button_fits_its_content_and_centres_it() {
    assert_boxes(
        "<style>button{padding:0;border:0;font-size:0}</style>\
         <button id=a1 style='display:block;height:50px'><i id=a2></i></button>\
         <button id=a3 style='display:flex'><i></i></button>\
         <div style='width:300px'><b id=a4 style='justify-self:end;width:80px'></b></div>\
         <div style='width:200px'><p style='margin:0'>\
         <i id=a5 style='width:50%;height:50%;padding:5%'></i></p></div>",
        "a1: 0 0 20 50
         a2: 0 20 20 10
         a3: 0 50 20 10
         a4: 220 60 80 20
         a5: 0 80 120 20",
    );
}

#[test]
fn a_box_with_only_a_ratio_adds_nothing_to_its_container() {
    assert_boxes(
        "<style>.c{display:flow-root;width:600px}</style>\
         <div class=c><div id=a1 style='float:left'><svg id=a2 viewBox='0 0 60 30'></svg></div></div>\
         <div class=c><div id=b1 style='display:grid;grid-template-columns:1fr 1fr;width:200px'>\
         <svg id=b2 viewBox='0 0 60 30'></svg></div></div>\
         <div class=c><div style='display:grid;grid-template-columns:100px;height:80px'>\
         <svg id=b3 viewBox='0 0 60 30' style='justify-self:start'></svg></div></div>\
         <div class=c><div style='display:flex'>\
         <svg id=c1 viewBox='0 0 60 30'></svg><i id=c2></i></div></div>\
         <div class=c><div style='width:max-content'>\
         <svg id=d1 viewBox='0 0 60 30' style='display:block'></svg><i></i></div></div>",
        "a1: 0 0 0 20
         b1: 0 20 200 50
         b2: 0 20 100 50
         b3: 0 70 100 50
         c1: 0 150 580.64 290.31
         c2: 580.64 150 19.36 10
         d1: 0 440.31 20 10",
    );
}

#[test]
fn a_ratio_works_with_a_size_on_the_box_or_its_container() {
    assert_boxes(
        "<style>.c{display:flow-root;width:600px}</style>\
         <div class=c><div style='float:left'>\
         <svg id=e1 viewBox='0 0 60 30' style='height:40px;vertical-align:top'></svg></div></div>\
         <div class=c><div style='float:left' id=e2>\
         <svg width=50 id=e3 style='display:block' viewBox='0 0 60 30'></svg></div></div>\
         <div class=c><div id=f1 style='display:flex;aspect-ratio:2;width:100px'><i></i></div></div>\
         <div class=c><div style='font-size:0'>\
         <div id=f2 style='display:inline-flex;aspect-ratio:2;height:50px'><i></i></div></div></div>",
        "e1: 0 0 80 40
         e2: 0 40 50 25
         e3: 0 40 50 25
         f1: 0 65 100 50
         f2: 0 115 100 50",
    );
}

#[test]
fn grid_items_with_a_set_minimum_do_not_widen_their_tracks() {
    assert_boxes(
        "<style>.g{display:grid;width:300px}</style>\
         <div class=g style='grid-template-columns:auto auto'>\
         <b id=a1 style='overflow:hidden;min-width:0'><i style='width:400px'></i></b>\
         <b id=a2></b></div>\
         <div class=g style='grid-template-columns:auto auto'>\
         <b id=b1 style='min-width:50px'><i style='width:400px'></i></b><b id=b2></b></div>\
         <div class=g style='grid-template-columns:repeat(auto-fill,minmax(0,1fr))'><b id=c1></b></div>\
         <div class=g id=d0 style='min-height:100px'>\
         <b id=d1 style='height:auto'></b><b id=d2 style='height:auto'></b></div>",
        "a1: 0 0 300 20
         a2: 300 0 0 20
         b1: 0 20 300 20
         b2: 300 20 0 20
         c1: 0 40 1 20
         d0: 0 60 300 100
         d1: 0 60 300 50
         d2: 0 110 300 50",
    );
}

#[test]
fn subgrids_know_the_line_names_of_their_parent() {
    assert_boxes(
        "<style>.g{display:grid;width:300px}</style>\
         <div class=g style='grid-template-columns:[x] 40px [y] 60px [z]'>\
         <div style='grid-column:x/z;display:grid;grid-template-columns:subgrid'>\
         <b id=e1 style='grid-column:y/z'></b></div></div>\
         <div class=g style='grid-template-columns:50px 70px;grid-template-rows:30px [m] 40px'>\
         <div style='writing-mode:vertical-lr;grid-area:1/1/3/3;display:grid;\
         grid-template-columns:subgrid;grid-template-rows:subgrid'>\
         <b id=f1 style='height:auto;grid-column:m'></b></div></div>",
        "e1: 40 0 60 20
         f1: 0 50 50 40",
    );
}

#[test]
fn balanced_columns_keep_borders_with_the_content_beside_them() {
    assert_boxes(
        "<style>.m{columns:10;column-gap:0;width:500px}.m>*{display:block}</style>\
         <div class=m id=a1><b style='height:100px'></b></div>\
         <div class=m id=a2><div style='border:solid;border-width:40px 0'><b></b></div></div>\
         <div class=m id=a3><div style='border:solid;border-width:40px 0'>\
         <b style='height:300px'></b></div></div>\
         <div class=m id=a4><div style='border-top:40px solid'><b style='height:80px'></b></div></div>\
         <div class=m id=a5><div style='border-bottom:40px solid'>\
         <b style='height:200px'></b></div></div>\
         <div class=m id=a6><div style='border-top:40px solid'><b style='height:50px'></b></div></div>\
         <div class=m id=a7 style='columns:2'><i style='height:70px'></i>\
         <b style='height:30px'></b></div>",
        "a1: 0 0 500 10
         a2: 0 10 500 100
         a3: 0 110 500 80
         a4: 0 190 500 80
         a5: 0 270 500 80
         a6: 0 350 500 50
         a7: 0 400 500 50",
    );
}

#[test]
fn balanced_columns_share_out_what_forced_breaks_leave() {
    assert_boxes(
        "<style>.m{width:100px;column-gap:0}.m div+div{break-before:column}</style>\
         <div class=m id=a1 style='columns:3'><div style='height:10px'></div>\
         <div style='height:100px'></div></div>\
         <div class=m id=a4 style='columns:4'><div style='height:30px'></div>\
         <div style='height:100px'></div></div>\
         <div class=m id=a6 style='columns:4'><div style='height:70px'></div>\
         <div style='height:100px'></div><div style='height:60px'></div></div>",
        "a1: 0 0 100 50
         a4: 0 50 100 33.34
         a6: 0 83.34 100 70",
    );
}

#[test]
fn form_controls_follow_their_line_height() {
    assert_boxes(
        "<style>input,textarea{display:block;margin:0;width:100px;box-sizing:border-box}</style>\
         <input id=a1 style='line-height:30px'>\
         <input id=a2 style='line-height:30px;height:60px;box-sizing:content-box'>\
         <input id=a3 style='line-height:30px;height:20px;box-sizing:content-box'>\
         <input id=a4 style='font-size:20px;line-height:2'>\
         <textarea id=a5 style='line-height:30px'></textarea>\
         <input id=a6 type=date style='line-height:30px'>\
         <input id=a7 type=file style='line-height:40px'>",
        "a1: 0 0 100 36
         a2: 0 36 108 66
         a3: 0 102 108 26
         a4: 0 128 100 46
         a5: 0 174 100 66
         a6: 0 240 100 36
         a7: 0 276 100 40",
    );
}

#[test]
fn a_collapsed_table_with_too_few_columns_declared_paints() {
    let html =
        "<!DOCTYPE html><style>table{border-collapse:collapse}td,col{border:1px solid}</style>\
        <table><colgroup><col></colgroup><tr><td>a<td>b<td>c<tr><td>d</table>";
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    assert!(!dom.render_scene_raw(0, 0, 0, 0, false, false).is_empty());
}

#[test]
fn a_fieldset_lays_out_its_content_below_the_legend() {
    assert_boxes(
        "<style>fieldset{margin:0;padding:5px;border:2px solid;width:200px}\
         legend{padding:0;width:30px;height:20px}</style>\
         <fieldset id=a0 style='display:flex'><legend id=a1></legend><i id=a2></i><i id=a3></i>\
         </fieldset>\
         <fieldset id=b0 style='display:grid;grid-template-columns:50px 50px'>\
         <legend id=b1></legend><i id=b2></i><i id=b3></i></fieldset>\
         <fieldset id=c0 style='position:relative;height:100px'><legend></legend>\
         <b id=c1 style='position:absolute;top:0;left:0;width:10px'></b>\
         <b id=c2 style='height:50%'></b></fieldset>\
         <fieldset id=d0 style='max-height:50px'><legend></legend><b style='height:90px'></b>\
         </fieldset>\
         <fieldset id=e0><legend style='margin:5px 0'></legend><b id=e1></b></fieldset>",
        "a0: 0 0 214 42
         a1: 7 0 30 20
         a2: 7 25 20 10
         a3: 27 25 20 10
         b0: 0 42 214 42
         b1: 7 42 30 20
         b2: 7 67 20 10
         b3: 57 67 20 10
         c0: 0 84 214 114
         c1: 2 104 10 20
         c2: 7 109 200 41
         d0: 0 198 214 64
         e0: 0 262 214 57
         e1: 7 292 200 20",
    );
}

const WIDE: &str = "<style>i{width:40px;height:20px}div{width:60px;white-space:nowrap}</style>";

#[test]
fn a_line_may_break_at_a_wbr_and_after_an_inside_marker() {
    let html = format!(
        "{WIDE}<div id=a><i></i><wbr><i id=a2></i></div><div><i></i><i id=b2></i></div>\
         <div id=c><wbr></div>\
         <p id=d style='margin:0;width:50px;display:list-item;list-style:disc inside'>\
         <i id=d2></i></p>"
    );
    assert_boxes(
        &html,
        "a: 0 0 60 40
         a2: 0 20 40 20
         b2: 40 40 40 20
         c: 0 60 60 20
         d: 0 80 50 40
         d2: 0 100 40 20",
    );
}

#[test]
fn a_line_clamp_hides_lines_but_keeps_the_box_of_its_inline_child() {
    assert_boxes(
        "<style>body{font:16px/20px monospace}</style>\
         <div id=c style='width:120px;display:-webkit-box;-webkit-box-orient:vertical;\
         -webkit-line-clamp:2;overflow:hidden'><span id=s>alpha beta gamma delta epsilon</span></div>",
        "c: 0 0 120 40
         s: 0 -1 115.2 62",
    );
}

#[test]
fn an_ellipsis_at_a_span_end_belongs_to_the_span() {
    assert_boxes(
        "<style>body{font:16px/20px monospace}</style>\
         <div style='width:100px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis'>\
         alpha<span id=s>beta</span><span style='display:inline-block;width:60px'></span></div>\
         <div style='width:100px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis'>\
         <span id=t>alpha beta gamma</span></div>\
         <div style='width:100px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis'>\
         <span id=u style='background:#eee'>alpha</span><span style='display:inline-block;width:60px'></span></div>",
        "s: 48 -1 48 22
         t: 0 19 153.6 22
         u: 0 39 48 22",
    );
}

#[test]
fn kept_spaces_at_the_end_of_a_whole_line_hang_only_across_items() {
    assert_boxes(
        "<style>body{font:20px/24px monospace}</style>\
         <div id=d style='width:125px;text-align:right;white-space:pre-wrap'>\
         <span id=s>aaaaaaaaa    </span><span id=b>  </span></div>\
         <div id=e style='width:125px;text-align:right;white-space:pre-wrap'>\
         <span id=f>aaaaaaaaa    </span></div>",
        "d: 0 0 125 24
         s: 17 -2 156 27
         b: 173 -2 24 27
         e: 0 24 125 24
         f: 0 22 156 27",
    );
}

#[test]
fn a_break_space_before_a_wbr_ends_the_line() {
    assert_boxes(
        "<style>body{font:16px/20px monospace}</style>\
         <div id=c style='width:100px;white-space:break-spaces'>\
         <span id=r>aaaaaaaaaa</span><span id=s> <wbr></span></div>\
         <div id=e style='width:100px;white-space:break-spaces'>\
         <span id=t>aaaaaaaaaa </span><wbr></div>",
        "c: 0 0 100 40
         r: 0 -1 96 22
         s: 96 -1 9.6 22
         e: 0 40 100 20
         t: 0 39 105.6 22",
    );
}

#[test]
fn a_space_and_a_wbr_at_the_end_of_a_box_do_not_start_a_line() {
    assert_boxes(
        "<style>body{font:16px/20px monospace}div{width:100px}</style>\
         <div id=a>aaaaaaaaaa<span style='padding:0 3px'> <wbr></span></div>\
         <div id=b>aaaaaaaaaaaaaaaa<span> <wbr></span></div>\
         <div id=c>aaaaaaaaaa<span> <wbr></span>b</div>",
        "a: 0 0 100 20
         b: 0 20 100 20
         c: 0 40 100 40",
    );
}

// Measured line counts. Ten characters fit in 96px.
#[test]
fn a_soft_hyphen_breaks_only_where_its_hyphen_fits() {
    assert_boxes(
        "<style>body{font:16px/20px monospace}div{width:96px}</style>\
         <div id=a>x aaaaaaaa&shy;bbb</div>\
         <div id=b>aa&shy;aaaaaaaa&shy;bbb</div>\
         <div id=c>x <u style='padding-left:4px'>aaaaaaa&shy;bbb</u></div>\
         <div id=d>aaaaaaaaaa&shy;bbb</div>\
         <div id=e>x aaaaaaa&shy;bbb</div>",
        "a: 0 0 96 60
         b: 0 60 96 60
         c: 0 120 96 60
         d: 0 180 96 40
         e: 0 220 96 40",
    );
}

#[test]
fn the_min_content_size_has_room_for_a_hyphen() {
    assert_boxes(
        "<style>body{font:16px/20px monospace}div{width:min-content}</style>\
         <div id=a>aaaa&shy;bb</div><div id=b>aaaa&shy;bbbbbb</div>",
        "a: 0 0 48 40
         b: 0 40 57.6 40",
    );
}

// These are measured widths.
#[test]
fn a_cell_with_a_width_is_as_wide_as_the_box_in_it() {
    assert_boxes(
        "<style>table{border-spacing:0}td{padding:0;width:9px}i{display:inline-block;height:20px}</style>\
         <table><tr><td id=a><i style='width:20px'></i></table>\
         <table><tr><td id=b><i style='width:20px;margin:0 5px'></i></table>\
         <table><tr><td id=c><i style='width:5px'></i></table>",
        "a: 0 0 20 20
         b: 0 20 30 20
         c: 0 40 9 20",
    );
}

#[test]
fn boxes_behind_an_ellipsis_keep_their_places() {
    let html = format!(
        "{WIDE}<style>div{{overflow:hidden;text-overflow:ellipsis}}</style>\
         <div><i></i><i id=a></i><i id=b></i></div>\
         <div><i id=c style='width:90px'></i><i id=d></i></div>\
         <div dir=rtl><i id=e></i><i id=f></i></div>"
    );
    assert_boxes(
        &html,
        "a: 40 0 40 20
         b: 80 0 40 20
         c: 0 20 90 20
         d: 90 20 40 20
         e: 20 40 40 20
         f: -20 40 40 20",
    );
}

#[test]
fn an_orthogonal_box_wraps_at_the_container_height() {
    assert_boxes(
        "<div id=o1 style='display:flex;height:25px;width:200px;line-height:20px'>\
         <div id=v1 style='writing-mode:vertical-rl'><i></i><wbr><i></i><wbr><i></i><wbr><i></i></div></div>\
         <div id=o2 style='height:25px;width:200px;line-height:20px'>\
         <div id=v2 style='float:left;writing-mode:vertical-rl'><i></i><wbr><i></i><wbr><i></i><wbr><i></i></div></div>\
         <div id=o3 style='height:25px;width:200px;line-height:20px'>\
         <div id=v3 style='display:inline-block;writing-mode:vertical-rl'>\
         <i></i><wbr><i></i><wbr><i></i><wbr><i></i></div></div>",
        "v1: 0 0 40 25
         v2: 0 25 40 25
         v3: 0 50 40 25",
    );
}

#[test]
fn a_vertical_fieldset_puts_its_legend_on_the_block_start_border() {
    assert_boxes(
        "<fieldset id=fs style='margin:0;padding:0;border:0;writing-mode:vertical-rl;\
         width:100px;height:100px'>\
         <legend id=lg style='width:20px;height:10px;padding:0;border:0'></legend>\
         <b id=fc style='width:20px;height:20px'></b></fieldset>",
        "fs: 0 0 100 100
         lg: 80 0 20 10
         fc: 60 0 20 20",
    );
}

#[test]
fn absolute_insets_keep_the_containing_block_start_side() {
    assert_boxes(
        "<div style='position:relative;writing-mode:vertical-rl;width:150px;height:200px'>\
         <div id=ab1 style='position:absolute;width:20px;height:30px;left:0;right:0'></div></div>\
         <div style='position:relative;writing-mode:vertical-rl;direction:rtl;width:150px;height:200px'>\
         <div id=ab2 style='position:absolute;width:20px;height:30px;top:0;bottom:0'></div></div>",
        "ab1: 130 0 20 30
         ab2: 130 370 20 30",
    );
}

#[test]
fn an_absolute_box_uses_the_viewport_not_the_root_box_origin() {
    assert_boxes(
        "<style>html{writing-mode:vertical-rl}</style>\
         <div id=wrap style='width:100px;height:200px'>\
         <div id=ab style='position:absolute;top:5px;left:5px;width:20px;height:30px'></div></div>",
        "wrap: 700 0 100 200
         ab: 5 5 20 30",
    );
}

#[test]
fn a_collapsed_absolute_table_keeps_its_outer_border() {
    assert_boxes(
        "<div id=cb style='position:relative;width:300px'>\
         <table id=tb style='position:absolute;left:0;top:0;border-collapse:collapse'>\
         <tr><td id=tc style='border:1px solid;padding:0'><i></i></td></tr></table></div>",
        "tb: 0 0 22 22
         tc: 0.5 0.5 21 21",
    );
}

#[test]
fn baseline_alignment_in_a_column_flex_container() {
    assert_boxes(
        "<div id=c1 style='display:flex;flex-direction:column;width:200px;align-items:baseline'>\
         <b id=a1 style='width:10px'></b><b id=b1 style='width:18px'></b></div>\
         <div id=c2 style='display:flex;flex-direction:column;width:200px;align-items:last baseline'>\
         <b id=a2 style='width:10px'></b><b id=b2 style='width:18px'></b></div>\
         <div id=c3 style='display:flex;flex-direction:column;width:200px;direction:rtl;align-items:baseline'>\
         <b id=a3 style='width:10px'></b><b id=b3 style='width:18px'></b></div>\
         <div id=c4 style='display:flex;flex-direction:column;width:200px;direction:rtl;align-items:last baseline'>\
         <b id=a4 style='width:10px'></b><b id=b4 style='width:18px'></b></div>",
        "a1: 0 0 10 20
         b1: 0 20 18 20
         a2: 182 40 10 20
         b2: 182 60 18 20
         a3: 182 80 10 20
         b3: 182 100 18 20
         a4: 0 120 10 20
         b4: 0 140 18 20",
    );
}

#[test]
fn a_subgrid_baseline_group_holds_the_frame_of_its_items() {
    assert_boxes(
        "<style>.outer{writing-mode:vertical-rl;display:grid;width:300px;\
         grid-template-rows:auto auto;grid-template-columns:50px 50px 50px;align-content:start}\
         .A,.B{display:grid;grid-row:1/span 2;grid-column:1/span 2;\
         grid-template:subgrid/subgrid;border:5px solid}\
         .item{grid-row:1;grid-column:1;align-self:last baseline;inline-size:20px;\
         line-height:0;border:5px solid;margin-block:3px 5px}\
         .empty{grid-row:1;grid-column:3;align-self:last baseline;block-size:60px;\
         inline-size:20px}</style>\
         <div class=outer>\
         <div class=A id=a1><div class=B id=b1><div class=item id=i1><i></i><br><i></i></div>\
         </div></div><div class=empty id=e1></div></div>\
         <div class=outer>\
         <div class=A id=a2><div class=B id=b2><div class=item id=i2><i></i><br><i></i></div>\
         </div></div></div>",
        "a1: 222 0 78 100
         b1: 227 5 68 90
         i1: 237 10 50 30
         e1: 232 100 60 20
         a2: 222 150 78 100
         b2: 227 155 68 90
         i2: 237 160 50 30",
    );
}

#[test]
fn a_percent_row_stays_out_of_the_remaining_height() {
    assert_boxes(
        "<table id=t1 style='border-spacing:0;height:100px'>\
         <tr id=r1 style='height:20%'><td id=a1><div id=f1 style='height:24px'></div></td>\
         <tr id=r2><td id=a2></td>\
         <tr id=r3 style='height:30px'><td id=a3></td></table>",
        "t1: 0 0 2 100
         r1: 0 0 2 26
         a1: 0 0 2 26
         f1: 1 1 0 24
         r2: 0 26 2 44
         a2: 0 26 2 44
         r3: 0 70 2 30
         a3: 0 70 2 30",
    );
}

#[test]
fn a_percentage_column_of_a_subgrid_uses_its_content_width() {
    assert_boxes(
        "<style>.grid{display:grid;width:260px;border:1px solid;grid-template-columns:100px}\
         .subgrid{display:grid;grid-template-rows:subgrid;padding:3px 5px 7px 11px;\
         border-style:solid;border-width:5px 7px 11px 3px;margin:7px 11px 3px 5px;\
         grid-template-columns:50%}\
         .cells{display:grid;grid-template-columns:repeat(auto-fill,20px);grid-auto-rows:10px}\
         </style>\
         <div class=grid><div class=subgrid id=s5><div class=cells id=c5>\
         <i></i><i></i><i></i><i></i><i></i></div></div></div>\
         <div class=grid><div class=subgrid id=s6 style='grid-template-columns:40px'>\
         <div class=cells id=c6><i></i><i></i><i></i><i></i><i></i></div></div></div>",
        "s5: 6 8 84 76
         c5: 20 16 29 50
         s6: 6 96 84 56
         c6: 20 104 40 30",
    );
}

#[test]
fn collapsed_tracks_have_no_spacing_and_rowspan_zero_reaches_the_section_end() {
    assert_boxes(
        "<table id=t2><tr style='visibility:collapse'><td id=b0></td>\
         <tr><td id=b1 style='height:20px'></td></table>\
         <table id=t3 style='border-spacing:0'>\
         <tr><td id=c0 style='height:20px'></td><td id=c1 rowspan=0 style='height:20px'></td>\
         <tr><td id=c2 style='height:20px'></td>\
         <tr><td id=c3 style='height:20px'></td></table>",
        "t2: 0 0 6 26
         b0: 2 2 2 0
         b1: 2 2 2 22
         t3: 0 26 4 66
         c0: 0 26 2 22
         c1: 2 26 2 66
         c2: 0 48 2 22
         c3: 0 70 2 22",
    );
}

#[test]
fn an_orthogonal_child_of_an_auto_block_fits_the_screen() {
    assert_boxes(
        "<div id=w1><div id=v style='writing-mode:vertical-lr'>\
         <div id=h style='writing-mode:horizontal-tb'><i></i><i></i></div></div></div>\
         <div id=w2 style='width:30px'><div id=v2 style='writing-mode:vertical-lr'>\
         <div id=h2 style='writing-mode:horizontal-tb'><i></i><i></i></div></div></div>\
         <div id=w3><div id=v3 style='writing-mode:vertical-lr'>\
         <div id=h3 style='writing-mode:horizontal-tb;width:25px'><i></i><i></i></div></div></div>",
        "w1: 0 0 800 20
         v: 0 0 40 20
         h: 0 0 40 20
         w2: 0 20 30 20
         v2: 0 20 40 20
         h2: 0 20 40 20
         w3: 0 40 800 40
         v3: 0 40 25 40
         h3: 0 40 25 40",
    );
}

#[test]
fn a_positioned_table_keeps_the_width_its_table_layout_gave_it() {
    assert_boxes(
        "<table id=t4 style='position:absolute;left:0;top:0;border-collapse:separate;border:10px solid;max-width:40px'>\
         <tr><td id=e0 style='padding:0'><div id=f0 style='width:20px;height:20px'></div></td></tr></table>",
        "t4: 0 0 44 44
         e0: 12 12 20 20
         f0: 12 12 20 20",
    );
}

#[test]
fn a_block_that_avoids_floats_keeps_its_justify_offset() {
    assert_boxes(
        "<div id=w style='display:flow-root;width:200px'>\
         <div id=a style='display:block;width:50px;height:20px;overflow:hidden;justify-self:center'></div>\
         <div id=b style='display:block;width:50px;height:20px;overflow:hidden;justify-self:end'></div>\
         </div>\
         <div id=w2 style='display:flow-root;width:200px;justify-items:center'>\
         <div id=c style='display:block;width:50px;height:20px;overflow:hidden'></div>\
         <div id=d style='display:block;width:50px;height:20px'></div></div>",
        "w: 0 0 200 40
         a: 75 0 50 20
         b: 150 20 50 20
         w2: 0 40 200 40
         c: 75 40 50 20
         d: 75 60 50 20",
    );
}

#[test]
fn only_images_in_a_cell_ignore_that_the_row_made_it_taller() {
    assert_boxes(
        "<style>table{border-spacing:0}td{padding:0;line-height:0}</style>\
         <table><tr><td id=a style='height:100px'>\
         <canvas id=x width=10 height=10 style='height:100%'></canvas>\
         <td style='height:150px'></table>\
         <table><tr><td id=b style='height:100px'>\
         <div id=y style='width:10px;height:100%'></div><td style='height:150px'></table>",
        "a: 0 0 100 150
         x: 0 25 100 100
         b: 0 150 10 150
         y: 0 150 10 150",
    );
}

#[test]
fn a_replaced_flex_item_keeps_its_natural_minimum_with_a_percent_size() {
    assert_boxes(
        "<div id=f1 style='display:flex;width:60px'>\
         <canvas id=a width=50 height=50 style='width:100%'></canvas>\
         <canvas id=b width=50 height=50 style='width:100%'></canvas></div>\
         <div id=f2 style='display:flex;width:60px'>\
         <canvas id=c width=50 height=50 style='width:50%'></canvas>\
         <canvas id=d width=50 height=50 style='flex:1'></canvas></div>",
        "f1: 0 0 60 50
         a: 0 0 50 50
         b: 50 0 50 50
         f2: 0 50 60 50
         c: 0 50 30 50
         d: 30 50 50 50",
    );
}

#[test]
fn webkit_alignment_moves_block_level_children() {
    assert_boxes(
        "<div style='text-align:-moz-center'>\
         <div id=a style='width:100px;height:20px'></div>\
         <i id=ib style='width:40px;height:10px'></i></div>\
         <div style='text-align:-webkit-center'>\
         <div id=b style='width:100px;height:20px'></div>\
         <i id=ic style='width:40px;height:10px'></i></div>\
         <center><div id=c style='width:100px;height:20px'></div></center>\
         <div style='text-align:-webkit-left'><div id=d style='width:100px;height:20px'></div></div>\
         <div style='text-align:-webkit-right'><div id=e style='width:100px;height:20px'></div></div>",
        "a: 0 0 100 20
         ib: 0 20 40 10
         b: 350 40 100 20
         ic: 380 60 40 10
         c: 350 80 100 20
         d: 0 100 100 20
         e: 700 120 100 20",
    );
}

#[test]
fn a_positioned_cell_places_its_out_of_flow_box_at_its_final_size() {
    assert_boxes(
        "<table style='border-spacing:0'><tr>\
         <td id=c1 style='position:relative;border:1px solid;padding:2px'>\
         <div id=a1 style='position:absolute;left:0;bottom:0;width:10px;height:10px'></div></td>\
         <td style='height:100px;padding:0;border:0'></td></tr></table>\
         <div style='height:10px'></div>\
         <table style='border-spacing:0'><tr>\
         <td id=c2 style='position:relative;border:1px solid;padding:2px'>\
         <div id=a2 style='position:absolute;left:0;top:0;width:10px;height:10px'></div></td>\
         <td style='height:100px;padding:0;border:0'></td></tr></table>\
         <div style='height:10px'></div>\
         <table style='border-spacing:0'><tr>\
         <td id=c3 style='position:relative;top:7px;border:1px solid;padding:2px'>\
         <div id=a3 style='position:absolute;left:0;bottom:0;width:10px;height:10px'></div></td>\
         <td style='height:20px;padding:0;border:0'></td></tr></table>",
        "c1: 0 0 6 100
         a1: 1 89 10 10
         c2: 0 110 6 100
         a2: 1 111 10 10
         c3: 0 227 6 20
         a3: 1 236 10 10",
    );
}

#[test]
fn an_inline_box_is_aligned_with_all_that_is_in_it_and_its_strut() {
    assert_boxes(
        "<style>div{font-size:0;width:30px}u{display:inline-block;width:20px;height:40px}\
         u.s{width:5px;height:10px}</style>\
         <div id=a><span style='vertical-align:middle'><u id=a1></u></span><u id=a2 class=s></u>\
         </div>\
         <div id=b><span style='vertical-align:middle'><u id=b1></u><u id=b2></u></span>\
         <u id=b3 class=s></u></div>\
         <div id=c><span style='vertical-align:top'><u id=c1></u><u id=c2></u></span>\
         <u id=c3 class=s></u></div>\
         <div id=d><span style='vertical-align:text-top'><u id=d1></u><u id=d2></u></span>\
         <u id=d3 class=s></u></div>",
        "a: 0 0 30 50
         a1: 0 0 20 40
         a2: 20 15 5 10
         b: 0 50 30 100
         b1: 0 50 20 40
         b2: 0 100 20 40
         b3: 20 115 5 10
         c: 0 150 30 100
         c1: 0 150 20 40
         c2: 0 200 20 40
         c3: 20 200 5 10
         d: 0 250 30 120
         d1: 0 260 20 40
         d2: 0 320 20 40
         d3: 20 310 5 10",
    );
}

#[test]
fn an_inline_box_has_a_strut_in_quirks_mode_with_inline_padding_or_border() {
    assert_page(
        "<style>body{margin:0;font:0/20px sans-serif}span{line-height:40px}\
         u{display:inline-block;width:5px;height:10px}</style>\
         <div id=a><span></span><u id=a1></u></div>\
         <div id=b><span style='padding-left:3px'></span><u id=b1></u></div>\
         <div id=c><span style='border-right:3px solid'></span><u id=c1></u></div>\
         <div id=d><span style='margin:0 3px'></span><u id=d1></u></div>\
         <div id=e><span style='padding:3px 0'></span><u id=e1></u></div>",
        "a: 0 0 800 10
         a1: 0 0 5 10
         b: 0 10 800 40
         b1: 3 20 5 10
         c: 0 50 800 40
         c1: 3 60 5 10
         d: 0 90 800 10
         d1: 6 90 5 10
         e: 0 100 800 10
         e1: 0 100 5 10",
    );
}

#[test]
fn checkboxes_have_no_padding_border_or_natural_size_of_their_own() {
    assert_boxes(
        "<style>div{display:flex;align-items:start;margin-bottom:2px}input{margin:0}\
         .n{appearance:none}</style>\
         <div><input id=a type=checkbox style='border:3px solid'>\
         <input id=b type=radio style='padding:4px;border:3px solid;box-sizing:content-box'>\
         <input id=c type=checkbox style='width:20px;height:20px;border:3px solid;padding:4px;\
         box-sizing:content-box'></div>\
         <div><input id=d class=n type=checkbox>\
         <input id=e class=n type=radio style='padding:4px;border:3px solid'>\
         <input id=f class=n type=checkbox style='width:20px;border:1px solid'>\
         <input id=g class=n type=checkbox style='width:20px;height:20px;border:3px solid'></div>\
         <div><input id=h type=range style='border:3px solid;padding:4px'></div>",
        "a: 0 0 13 13
         b: 13 0 13 13
         c: 26 0 20 20
         d: 0 22 0 0
         e: 0 22 14 14
         f: 14 22 20 2
         g: 34 22 20 20
         h: 0 44 143 30",
    );
}

#[test]
fn vertical_block_margin_stays_inside_across_writing_modes() {
    assert_boxes(
        "<div style='width:300px;height:100px'>\
         <div id=p style='writing-mode:vertical-rl;width:40px;height:100px'>\
         <div id=c style='width:20px;height:30px;margin-right:10px'></div></div></div>\
         <div style='width:300px;height:100px'>\
         <div id=pa style='writing-mode:vertical-rl;width:auto;height:100px'>\
         <div id=ca style='width:20px;height:30px;margin-right:10px'></div></div></div>\
         <div style='width:300px;height:100px;writing-mode:vertical-lr'>\
         <div id=pb style='writing-mode:vertical-rl;width:40px;height:100px'>\
         <div id=cb style='width:20px;height:30px;margin-right:10px'></div></div></div>\
         <div style='width:300px;height:100px;writing-mode:vertical-rl'>\
         <div id=pc style='writing-mode:vertical-rl;width:40px;height:100px'>\
         <div id=cc style='width:20px;height:30px;margin-right:10px'></div></div></div>",
        "p: 0 0 40 100
         c: 10 0 20 30
         pa: 0 100 30 100
         ca: 0 100 20 30
         pb: 0 200 40 100
         cb: 10 200 20 30
         pc: 250 300 40 100
         cc: 270 300 20 30",
    );
}

#[test]
fn vertical_align_middle_centers_a_box_with_everything_in_it() {
    // Quirks mode, so that the lines have no text box of their own.
    let dom = DomHandle::new(
        "<style>i{display:inline-block;width:20px;height:10px}span{vertical-align:middle}</style>\
         <div><i id=a0></i><span><i id=a1></i></span></div>\
         <div><i id=b0></i><span><span><span><i id=b1></i></span></span></span></div>\
         <div><i id=c0></i><span><i id=c1 style='height:60px'></i></span></div>",
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let y = |id: &str| {
        let node = dom.query_selector(id).expect("query");
        assert!(node > 0, "no element {id}");
        dom.test_get_inline_aware_rect(node as u32).1
    };
    // How far the first box is below the centered one. Only half of the x-height depends on a font.
    let once = y("#a0") - y("#a1");
    let nested = y("#b0") - y("#b1");
    let tall = y("#c0") - y("#c1");
    assert!((nested - once).abs() < 0.05, "nested {nested}, once {once}");
    assert!(
        (tall - once - 25.0).abs() < 0.05,
        "tall {tall}, once {once}"
    );
}

#[test]
fn a_parent_sizes_a_table_with_its_captions() {
    assert_boxes(
        "<style>table{border-spacing:0}td,caption{padding:0}b{width:20px}</style>\
         <div style='display:flex;height:100px'><table id=a><caption><b></b></caption>\
         <tr><td id=ac><b></b></table>\
         </div><div style='display:flex;flex-direction:column;height:100px'><table id=b style='flex:1'><caption style='caption-side:bottom'><b></b></caption>\
         <tr><td id=bc><b></b></table>\
         </div><div style='display:grid;height:100px'><table id=c><caption><b></b></caption>\
         <tr><td id=cc><b></b></table>\
         </div><div style='display:flex;height:100px'><table id=d style='height:60px'><caption><b></b></caption>\
         <tr><td id=dc><b></b></table>\
         </div><div style='display:flex;height:100px;align-items:start'><table id=e><caption><b></b></caption>\
         <tr><td id=ec><b></b></table>\
         </div>",
        "a: 0 0 20 100
         ac: 0 20 20 80
         b: 0 100 800 100
         bc: 0 100 800 80
         c: 0 200 800 100
         cc: 0 220 800 80
         d: 0 300 20 80
         dc: 0 320 20 60
         e: 0 400 20 40
         ec: 0 420 20 20",
    );
}

#[test]
fn collapsed_borders_count_in_the_size_of_a_table() {
    assert_boxes(
        "<style>table{border-spacing:0}td,caption{padding:0}b{width:20px}</style>\
         <style>table{border-collapse:collapse}td{border:10px solid}</style>\
         <div style='display:flex;height:100px'><table id=a><tr><td id=ac><b></b></table>\
         </div><div style='display:grid;height:100px;justify-items:start'><table id=b style='border:4px solid'><tr><td id=bc><b></b></table>\
         </div><div id=c style='width:fit-content'><table><tr><td><b></b></table>\
         </div><div style='float:left' id=d><table><tr><td><b></b></table>\
         </div>",
        "a: 0 0 40 100
         ac: 5 5 30 90
         b: 0 100 40 100
         bc: 5 105 30 90
         c: 0 200 40 40
         d: 0 240 40 40",
    );
}

#[test]
fn a_maximum_width_never_makes_a_table_narrower_than_its_columns() {
    assert_boxes(
        "<style>table{border-spacing:0}td,caption{padding:0}b{width:20px}</style>\
         <div style='display:flex;width:200px'><table id=a style='max-width:50px'><tr><td><b style='width:120px'></b></table>\
         <div id=ar style='width:100px;height:20px'></div></div><div style='display:flex;width:200px'><table id=b style='max-width:50px'><tr><td><b></b></table>\
         <div id=br style='width:100px;height:20px'></div></div>",
        "a: 0 0 120 20
         ar: 120 0 80 20
         b: 0 20 20 20
         br: 20 20 100 20",
    );
}

#[test]
fn the_height_of_a_cell_does_not_move_its_baseline() {
    assert_boxes(
        "<style>table{border-spacing:0}td,caption{padding:0}b{width:20px}</style>\
         <style>td{vertical-align:baseline}</style>\
         <table><tr><td id=a style='height:40px'><td><b id=ab style='height:10px'></b></table>\
         <table><tr><td id=b style='height:40px'><b id=bb></b><td><b id=bc style='height:10px'></b></table>",
        "a: 0 0 0 40
         ab: 0 0 20 10
         b: 0 40 20 40
         bb: 0 40 20 20
         bc: 20 50 20 10",
    );
}

#[test]
fn percentages_in_a_cell_refer_to_its_used_height_and_never_to_its_row() {
    let html = "<style>table{border-spacing:0}td,caption{padding:0}b{width:20px}</style>\
         <table><tr><td id=a style='height:100px'><b></b><div id=ai style='height:100%'></div></table>\
         <table><tr><td id=b style='height:10px'><b></b><div id=bi style='height:100%'><b></b></div></table>\
         <table style='height:60px'><tr><td id=c><div id=ci style='height:50%'><b style='height:40px'></b></div></table>\
         <table><tr style='height:60px'><td id=d><div id=di style='height:50%'><b></b></div></table>";
    let want = "a: 0 0 20 100
         ai: 0 20 20 100
         b: 0 100 20 40
         bi: 0 120 20 40
         c: 0 140 20 60
         ci: 0 155 20 30
         d: 0 200 20 60
         di: 0 220 20 20";
    assert_boxes(html, want);
    // Quirks mode has the same rule.
    let quirks = STYLE.trim_start_matches("<!DOCTYPE html>");
    assert_page(&format!("{quirks}{html}"), want);
}

#[test]
fn the_width_of_a_cell_counts_children_sized_from_its_height() {
    assert_boxes(
        "<style>table{border-spacing:0}td{padding:0;height:100px}.r{height:100%;aspect-ratio:1}</style>\
         <table><tr><td id=a><div class=r></div></table>\
         <table><tr><td id=b><div><div class=r></div></div></table>\
         <table style='height:100px'><tr><td id=d style='height:auto'><div class=r></div></table>\
         <table><tr><td id=e style='box-sizing:border-box;padding:5px'><div class=r></div></table>\
         <table><tr><td id=f><div class=r style='height:50%'></div></table>\
         <table><tr><td id=j><div class=r style='float:left'></div></table>",
        "a: 0 0 100 100
         b: 0 100 0 100
         d: 0 200 0 100
         e: 0 300 100 100
         f: 0 400 50 100
         j: 0 500 100 100",
    );
}

#[test]
fn a_table_item_grows_for_the_percentages_of_its_columns() {
    let table = |style: &str, id: &str| {
        format!(
            "<div style='width:600px;{style}'><table id={id}><tr><td style='width:20%'><b></b>\
             <td><b style='width:80px'></b></table></div>"
        )
    };
    let html = [
        table("display:flex;flex-direction:column;align-items:start", "a"),
        table("display:grid;justify-items:start", "b"),
        table("display:flex", "c"),
        table("display:grid;grid-template-columns:max-content", "d"),
        table(
            "display:grid;justify-items:start;grid-template-columns:100px",
            "e",
        ),
    ]
    .concat();
    assert_boxes(
        &format!("<style>table{{border-spacing:0}}td{{padding:0}}b{{width:40px}}</style>{html}"),
        "a: 0 0 200 20
         b: 0 20 200 20
         c: 0 40 120 20
         d: 0 60 120 20
         e: 0 80 120 20",
    );
}

#[test]
fn a_context_without_a_minimum_width_stays_beside_floats() {
    let case = |second: &str, id: &str, style: &str| {
        format!(
            "<div class=c><div class=f></div><div class=f style='width:{second}'></div>\
             <div id={id} style='display:flow-root;{style}'><i></i><i></i><i></i><i></i><i></i><i></i></div></div>"
        )
    };
    let html = [
        case("100px", "a", ""),
        case("100px", "b", "min-width:1px"),
        case("100px", "c", "margin-left:10px"),
        case("80px", "d", ""),
    ]
    .concat();
    assert_boxes(
        &format!(
            "<style>.c{{display:flow-root;width:100px}}.f{{float:left;width:50px;height:50px}}\
             i{{display:inline-block;width:20px;height:20px;vertical-align:top}}</style>{html}"
        ),
        "a: 100 0 0 120
         b: 0 220 100 40
         c: 100 260 0 120
         d: 80 380 20 120",
    );
}

#[test]
fn a_later_margin_moves_the_floats_before_the_next_one() {
    assert_boxes(
        "<style>.g{width:75px;height:9px;float:left}p{margin:16px 0}</style>\
         <div style='width:150px'><div class=g id=a></div><div class=g id=b></div></div><p></p>\
         <div style='width:150px'><div class=g id=c></div></div>",
        "a: 0 16 75 9
         b: 75 16 75 9
         c: 0 25 75 9",
    );
}

#[test]
fn a_box_held_by_an_inline_box_moves_with_the_content_of_the_cell() {
    let row = |align: &str, id: &str| {
        format!(
            "<table><tr><td style='vertical-align:{align}'><span><i></i><u id={id}></u></span>\
             <td style='height:100px'></table>"
        )
    };
    let dom = DomHandle::new(
        &format!(
            "{STYLE}<style>table{{border-spacing:0}}td{{padding:0;position:relative}}\
             u{{position:absolute;left:0;top:0;width:10px;height:10px}}span{{position:relative}}\
             </style>{}{}",
            row("top", "a"),
            row("middle", "b")
        ),
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let y = |id: &str| {
        let node = dom.query_selector(id).expect("query");
        dom.test_get_inline_aware_rect(node as u32).1
    };
    // The second row starts at 100 and its content is centered 40 lower.
    let moved = y("#b") - y("#a");
    assert!((moved - 140.0).abs() < 0.05, "moved {moved}");
}

#[test]
fn collapsed_rows_and_columns_take_no_spacing() {
    assert_boxes(
        "<style>td{padding:0}td b{width:10px;height:10px}.h{visibility:collapse}</style>\
         <table id=rows><tr><td><b></b><tr id=r1 class=h><td><b></b><td id=span rowspan=2><b></b>\
         <tr id=r2><td><b></b></table>\
         <table id=groups><tbody class=h id=g1><tr><td><b></b></tbody>\
         <tbody id=g2><tr><td><b></b></tbody></table>\
         <table id=cols><colgroup id=k1><col></colgroup><colgroup id=k2 class=h><col id=c2></colgroup>\
         <colgroup id=k3><col></colgroup><tr><td><b></b><td><b></b><td><b></b></table>",
        "rows: 0 0 26 26
         r1: 2 12 22 0
         span: 14 12 10 0
         r2: 2 14 22 10
         groups: 0 26 14 16
         g1: 2 28 10 0
         g2: 2 30 10 10
         cols: 0 42 26 14
         k1: 2 44 10 10
         k2: 12 42 0 0
         c2: 12 42 0 0
         k3: 14 44 10 10",
    );
}

#[test]
fn a_replaced_flex_item_with_a_percentage_limit_keeps_its_size() {
    assert_boxes(
        "<style>canvas{display:block}section{display:flex;width:100px}\
         section i{flex:none;width:30px}</style>\
         <section><canvas id=a width=200 height=50 style='max-width:100%'></canvas><i></i></section>\
         <section><canvas id=b width=200 height=50 style='max-width:100%;height:auto'></canvas>\
         <i></i></section>\
         <section><canvas id=c width=200 height=50 style='max-width:100%;min-width:0'></canvas>\
         <i></i></section>\
         <section><canvas id=d width=200 height=50 style='max-width:150px'></canvas><i></i></section>",
        "a: 0 0 100 25
         b: 0 25 100 25
         c: 0 50 70 17.5
         d: 0 67.5 150 37.5",
    );
}

#[test]
fn limits_can_name_the_size_of_the_content() {
    assert_boxes(
        "<style>.r{width:100px;font-size:0;line-height:10px}</style>\
         <div class=r><div id=a style='min-width:max-content;width:10px'><i></i><i></i><i></i></div></div>\
         <div class=r><div id=b style='max-width:min-content'><i></i><i></i><i></i></div></div>\
         <div class=r><div id=c style='max-width:max-content;margin:0 auto'><i></i><i></i><i></i></div></div>\
         <div class=r><div id=d style='max-width:fit-content;padding:0 5px'><i></i><i></i><i></i></div></div>\
         <div class=r style='display:flex'><div id=e style='flex:1;max-width:max-content'>\
         <i></i><i></i><i></i></div></div>\
         <div class=r style='display:grid'><div id=f style='max-width:min-content'>\
         <i></i><i></i><i></i></div></div>\
         <div class=r><div id=g style='height:50px;max-height:max-content'><i></i></div></div>\
         <div class=r><div id=h style='height:5px;min-height:min-content'><i></i></div></div>\
         <div class=r style='position:relative;height:20px'><div id=j style='position:absolute;left:0;\
         right:0;max-width:max-content;margin:auto'><i></i><i></i></div></div>",
        "a: 0 0 60 10
         b: 0 10 20 30
         c: 20 40 60 10
         d: 0 50 70 10
         e: 0 60 60 10
         f: 0 70 20 30
         g: 0 100 100 10
         h: 0 110 100 10
         j: 30 120 40 10",
    );
}

#[test]
fn percentage_edges_add_nothing_to_a_width_from_the_content() {
    assert_boxes(
        "<style>section{width:200px;height:10px;font-size:0;line-height:10px}.f{float:left}</style>\
         <section><div class=f id=a><div id=a1 style='margin-left:10%'><i></i></div></div></section>\
         <section><div class=f id=b><div id=b1 style='padding-left:calc(10% + 6px)'><i></i></div></div>\
         </section>\
         <section><div id=c style='width:max-content'><div id=c1 style='padding-left:10%'><i></i></div>\
         </div></section>",
        "a: 0 0 20 10
         a1: 2 0 18 10
         b: 0 10 26 10
         b1: 0 10 26 10
         c: 0 20 20 10
         c1: 0 20 20 10",
    );
}

#[test]
fn a_column_break_drops_the_spacing_between_rows() {
    assert_boxes(
        "<style>td{padding:0;font-size:0;line-height:20px}i{width:10px;height:20px}\
         .k{columns:2;width:200px;column-gap:0;margin-bottom:10px}</style>\
         <div class=k id=k5><table><tr id=a1><td><i></i><tr id=a2><td><i></i><tr id=a3><td><i></i>\
         <tr id=a4><td><i></i><tr id=a5><td><i></i></table></div>\
         <div class=k id=km><div style='height:40px'></div>\
         <table id=m><tr id=m1><td><i></i><tr id=m2><td><i></i></table></div>\
         <div class=k id=kf><table><tfoot><tr id=n4><td><i></i></tfoot><tr id=n1><td><i></i>\
         <tr id=n2><td><i></i><tr id=n3><td><i></i></table></div>",
        "k5: 0 0 200 64
         a1: 2 2 10 20
         a2: 2 24 10 20
         a3: 102 0 10 20
         a4: 102 22 10 20
         a5: 102 44 10 20
         km: 0 74 200 44
         m: 100 74 14 44
         m1: 102 76 10 20
         m2: 102 98 10 20
         kf: 0 128 200 45
         n4: 102 150 10 20
         n1: 2 130 10 20
         n2: 2 152 10 20
         n3: 102 128 10 20",
    );
}

#[test]
fn percentage_heights_in_a_cell_with_blocks_and_inline_content() {
    assert_boxes(
        "<style>table{border-spacing:0}td{padding:0;font-size:0;line-height:0}\
         i{width:9px;height:100%;vertical-align:baseline}u{display:block;width:3px;height:7px}</style>\
         <table id=a height=100><tr><td><u></u><i id=a2></i></table>\
         <table id=b height=100><tr><td><u></u>\
         <canvas id=b2 width=10 height=10 style='height:100%'></canvas></table>\
         <table id=c><tr style='height:50px'><td><u></u><i id=c2></i></table>\
         <table id=d><tr><td style='height:50px'><div id=d2 style='height:100%;width:4px'></div><u></u>\
         </table>\
         <table id=e><tr><td style='height:50px'><i id=e2><u style='height:70px'></u></i></table>\
         <table id=f height=100><tr><td><div><u></u><i id=f2></i></div></table>",
        "a: 0 0 9 100
         a2: 0 7 9 100
         b: 0 100 10 100
         b2: 0 107 100 100
         c: 0 200 9 50
         c2: 0 228.5 9 0
         d: 0 250 4 50
         d2: 0 250 4 50
         e: 0 300 9 70
         e2: 0 300 9 70
         f: 0 370 9 100
         f2: 0 423.5 9 0",
    );
}

#[test]
fn self_alignment_holds_a_positioned_box_at_its_static_position() {
    assert_boxes(
        "<style>.p{position:relative;width:200px;height:100px;box-sizing:border-box}\
         .a{position:absolute}.a u{display:block;width:40px;height:10px}</style>\
         <div class=p><div class=a id=a0 style='left:0;align-self:center'><u></u></div></div>\
         <div class=p><div class=a id=a1 style='left:10px;align-self:end'><u></u></div></div>\
         <div class=p><div class=a id=a2 style='top:10px;justify-self:center'><u></u></div></div>\
         <div class=p><div class=a id=a3 style='justify-self:end;margin:5px'><u></u></div></div>\
         <div class=p><div class=a id=a4 style='justify-self:center;width:300px'><u></u></div></div>\
         <div class=p style='padding:10px'><div class=a id=a5 style='justify-self:center'><u></u></div></div>\
         <div class=p><div style='width:120px'><div class=a id=a6 style='justify-self:center'><u></u></div>\
         </div></div>",
        "a0: 0 -5 40 10
         a1: 10 90 40 10
         a2: 80 210 40 10
         a3: 155 305 40 10
         a4: -50 400 300 10
         a5: 80 510 40 10
         a6: 40 600 40 10",
    );
}

#[test]
fn unsafe_alignment_and_stretch_between_insets() {
    assert_boxes(
        "<style>.p{position:relative;width:200px;height:100px}td{padding:0}\
         .a{position:absolute}.a u{display:block;width:40px;height:10px}</style>\
         <div class=p><div class=a id=b0 style='left:10px;right:20px;justify-self:unsafe end;width:300px'>\
         <u></u></div></div>\
         <div class=p><div class=a id=b1 style='left:10px;right:20px;justify-self:end;width:300px'>\
         <u></u></div></div>\
         <div class=p><div class=a id=b2 style='top:10px;bottom:10px;align-self:unsafe center;height:150px'>\
         <u></u></div></div>\
         <div class=p><div class=a id=b3 style='min-height:stretch;top:10px;margin:5px'><u></u></div></div>\
         <div class=p><div class=a id=b4 style='max-height:stretch;height:300px;top:20px'><u></u></div></div>\
         <div class=p><table class=a id=t1 style='inset:0;place-self:stretch'><tr><td id=c1></table></div>\
         <div class=p><table class=a id=t2 style='inset:10px;align-self:stretch'><tr><td id=c2></table></div>",
        "b0: -120 0 300 10
         b1: 0 100 300 10
         b2: 0 175 40 150
         b3: 5 315 40 80
         b4: 0 420 40 80
         t1: 0 500 200 100
         c1: 2 502 196 96
         t2: 10 610 4 80
         c2: 12 612 0 76",
    );
}

#[test]
fn a_scroller_with_a_percentage_height_adds_nothing_to_its_row() {
    assert_boxes(
        "<style>td{padding:0}table{border-spacing:0;margin-bottom:10px}u{display:block;width:5px;height:150px}\
         .s{height:100%;overflow:auto;width:9px}</style>\
         <table id=a style='height:100px'><tr><td><div class=s id=a1><u></u></div></table>\
         <table id=b style='height:100px'><tr><td><div style='height:7px'></div>\
         <div class=s id=b1><u></u></div></table>\
         <table id=c><tr><td><div class=s id=c1><u></u></div></table>\
         <table id=d style='height:100px'><tr><td><div class=s id=d1 style='overflow:hidden'><u></u></div></table>\
         <table id=e><tr><td style='height:50px'><div class=s id=e1><u></u></div></table>\
         <table id=f style='height:100px'><tr><td><div class=s id=f1 style='height:50%'><u></u></div></table>",
        "a: 0 0 9 100
         a1: 0 0 9 100
         b: 0 110 9 100
         b1: 0 117 9 100
         c: 0 220 9 150
         c1: 0 220 9 150
         d: 0 380 9 150
         d1: 0 380 9 150
         e: 0 540 9 50
         e1: 0 540 9 50
         f: 0 600 9 100
         f1: 0 625 9 50",
    );
}

#[test]
fn a_positioned_box_follows_the_spaces_as_they_are_drawn() {
    assert_boxes(
        "<style>.w{position:relative;width:100px;margin-bottom:5px;font-size:0;line-height:20px;word-spacing:4px}\
         u{position:absolute;width:5px;height:5px}.l{width:70px}s{float:left;width:10px;height:5px}\
         .j{text-align:justify}</style>\
         <div class=w style='text-align:center'><i></i> <u id=a></u><br><i></i></div>\
         <div class=w><i></i> <u id=b></u><s></s></div>\
         <div class='w j'><i></i> <i id=c1></i> <u id=c></u><i class=l></i></div>\
         <div class='w j'><i></i> <u id=d></u><i></i> <i class=l></i></div>\
         <div class='w j' style='direction:rtl'><i></i> <u id=e></u><i></i> <i class=l></i></div>\
         <div class=w style='white-space:pre-wrap'><i></i> <u id=f></u><br><i></i></div>\
         <div class=w><i></i> <u id=g></u><i></i></div>",
        "a: 60 0 5 5
         b: 30 45 5 5
         c1: 80 70 20 10
         c: 100 70 5 5
         d: 80 115 5 5
         e: 15 160 5 5
         f: 24 205 5 5
         g: 24 250 5 5",
    );
}

#[test]
fn a_fieldset_keeps_clear_of_floats() {
    assert_boxes(
        "<style>.w{width:100px;display:flow-root;margin-bottom:5px}.f{float:left;width:40px;height:30px}\
         fieldset{border:2px solid;margin:0;padding:5px}u{display:block;height:7px}</style>\
         <div class=w><div class=f></div><fieldset id=a><u style='width:3px'></u></fieldset></div>\
         <div class=w><div class=f></div><fieldset id=b style='margin:0 2px'><u style='width:3px'></u></fieldset></div>\
         <div class=w><div class=f></div><fieldset id=c><u style='width:70px'></u></fieldset></div>\
         <div class=w><div class=f></div><div id=d><u></u></div></div>\
         <div style='float:left'><div class=f></div><fieldset id=e><u style='width:30px'></u></fieldset></div>",
        "a: 40 0 60 21
         b: 40 35 58 21
         c: 0 100 100 21
         d: 0 126 100 7
         e: 40 161 44 21",
    );
}

#[test]
fn vertical_items_fit_the_maximum_height_of_a_flex_row() {
    assert_boxes(
        "<style>.r{display:flex;width:200px;align-items:center;margin-bottom:5px;font-size:0;line-height:20px}\
         .v{writing-mode:vertical-rl}i{width:20px;height:20px}.t{height:300px}</style>\
         <div class=r id=a style='max-height:50px'><div class=v id=a1><i></i><i></i><i></i></div></div>\
         <div class=r id=b style='height:50px'><div class=v id=b1><i></i><i></i><i></i></div></div>\
         <div class=r id=c><div class=v id=c1><i></i><i></i><i></i></div></div>\
         <div class=r id=d style='max-height:50px;padding:5px;box-sizing:border-box'>\
         <div class=v id=d1><i></i><i></i><i></i></div></div>\
         <div class=r id=e style='max-height:90px'><div class=v id=e1><i></i><i></i><i></i></div></div>\
         <div class=r id=f style='max-height:1000px'><div class=v id=f1>\
         <i class=t></i><i class=t></i><i class=t></i><i class=t></i></div></div>",
        "a: 0 0 200 50
         a1: 0 0 40 50
         b1: 0 55 40 50
         c1: 0 110 20 60
         d: 0 175 200 50
         d1: 5 180 40 40
         e1: 0 230 20 60
         f1: 0 295 40 600",
    );
}

#[test]
fn a_fit_content_function_is_no_width() {
    assert_boxes(
        "<div id=a style='width:fit-content(50px)'><i></i></div>\
         <div id=b style='max-width:fit-content(50px)'><i></i></div>\
         <div id=c style='min-width:fit-content(50px);width:20px'><i></i></div>\
         <div id=d style='width:fit-content'><i></i></div>",
        "a: 0 0 800 20
         b: 0 20 800 20
         c: 0 40 20 20
         d: 0 60 20 20",
    );
}
