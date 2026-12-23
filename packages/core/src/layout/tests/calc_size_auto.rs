// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `calc-size(auto, ...)` sizes as `auto` in its context before the sum.

use super::sizing_rules::assert_page;

const STYLE: &str = "<!DOCTYPE html><style>body{margin:0;font-size:0;line-height:0}\
    .i{display:inline-block;width:20px;height:20px;vertical-align:top}.c{margin-bottom:3px}\
    </style>";

const BLOCKS: &str = "<i class=i></i><i class=i></i>";

fn page(body: &str) -> String {
    format!("{STYLE}{body}")
}

#[test]
fn calc_size_auto_sizes_from_the_auto_size() {
    let blocks = BLOCKS;
    let body = format!(
        "<div class=c><div id=block style='width:calc-size(auto,size + 10px)'>{blocks}</div></div>\
         <div class=c><div style='display:grid;width:300px'><div id=grid style='width:calc-size(auto,size + 10px)'>{blocks}</div></div></div>\
         <div class=c><div style='display:grid;width:300px;justify-items:start'><div id=gridstart style='width:calc-size(auto,size + 10px)'>{blocks}</div></div></div>\
         <div class=c><div style='display:flex;flex-direction:column;width:300px'><div id=colflex style='width:calc-size(auto,size + 10px)'>{blocks}</div></div></div>\
         <div class=c><div style='display:flex;width:300px'><div id=rowflex style='width:calc-size(auto,size + 10px)'>{blocks}</div></div></div>\
         <div class=c><div style='display:flex;width:300px'><div id=flexbasis style='flex-basis:calc-size(auto,size + 10px)'>{blocks}</div></div></div>\
         <div class=c><div><div id=inlineblock style='display:inline-block;width:calc-size(auto,size + 10px)'>{blocks}</div></div></div>\
         <div class=c><div><div id=float style='float:left;width:calc-size(auto,size + 10px)'>{blocks}</div></div></div>\
         <div class=c><div style='position:relative;height:20px'><div id=absolute style='position:absolute;left:0;right:50px;width:calc-size(auto,size + 10px)'>{blocks}</div></div></div>\
         <div class=c><div id=blockheight style='height:calc-size(auto,size + 10px)'>{blocks}</div></div>\
         <div class=c><div style='display:flex;height:50px'><div id=rowflexheight style='height:calc-size(auto,size + 10px)'>{blocks}</div></div></div>\
         <div class=c><div style='display:grid;width:300px'><div id=gridhalf style='width:calc-size(auto,size * .5)'>{blocks}</div></div></div>\
         <div class=c><div style='display:flex;width:300px'><div id=rowflexhalf style='width:calc-size(auto,size * .5)'>{blocks}</div></div></div>\
         <div class=c><div style='width:300px'><div id=minwidth style='width:20px;min-width:calc-size(auto,50% + 10px)'>{blocks}</div></div></div>\
         <div class=c><div style='width:300px'><div id=maxwidth style='width:800px;max-width:calc-size(auto,50% + 10px)'>{blocks}</div></div></div>"
    );
    assert_page(
        &page(&body),
        "block: 0 0 810 20
         grid: 0 23 310 20
         gridstart: 0 46 50 20
         colflex: 0 69 310 20
         rowflex: 0 92 50 20
         flexbasis: 0 115 50 20
         inlineblock: 0 138 50 20
         float: 0 161 50 20
         absolute: 0 161 760 20
         blockheight: 0 184 800 30
         rowflexheight: 0 217 40 60
         gridhalf: 0 270 150 20
         rowflexhalf: 0 293 20 40
         minwidth: 0 336 160 20
         maxwidth: 0 359 800 20",
    );
}

#[test]
fn calc_size_other_bases_keep_their_basis() {
    let blocks = BLOCKS;
    let body = format!(
        "<div class=c><div id=negmax style='width:calc-size(max-content,size + 10px)'>{blocks}</div></div>\
         <div class=c><div id=plainauto>{blocks}</div></div>"
    );
    assert_page(
        &page(&body),
        "negmax: 0 0 50 20
         plainauto: 0 23 800 20",
    );
}
