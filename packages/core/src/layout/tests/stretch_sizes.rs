// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The `stretch` keyword fills the room minus margins in flex, grid, inline and float boxes.

use super::sizing_rules::assert_page;

const STYLE: &str = "<!DOCTYPE html><style>body{margin:0;font-size:0;line-height:0}\
    s{display:inline-block;width:40px;height:10px;vertical-align:top}\
    .c{margin-bottom:3px}</style>";

fn assert_boxes(html: &str, want: &str) {
    assert_page(&format!("{STYLE}{html}"), want);
}

#[test]
fn stretch_fills_the_room_minus_margins() {
    assert_boxes(
        "<div class=c style='display:flex;width:300px'><div id=a1 style='width:stretch'><s></s></div></div>\
         <div class=c style='display:flex;width:300px'><div id=a2 style='width:auto;flex-basis:stretch'><s></s></div></div>\
         <div class=c style='display:grid;width:300px;justify-items:start'><div id=a3 style='width:stretch'><s></s></div></div>\
         <div class=c><div id=a4 style='display:inline-block;width:stretch'><s></s></div></div>\
         <div class=c style='overflow:hidden'><div id=a5 style='float:left;width:stretch'><s></s></div></div>\
         <div class=c style='width:300px'><div id=a6 style='display:inline-block;width:stretch;margin:0 10px;padding:0 5px'><s></s></div></div>\
         <div class=c style='display:flex;flex-direction:column;width:300px;align-items:start'><div id=a7 style='width:stretch'><s></s></div></div>\
         <div class=c style='position:relative;width:300px;height:20px'><div id=a8 style='position:absolute;width:stretch'><s></s></div></div>\
         <div class=c style='width:max-content'><div id=a9 style='display:inline-block;width:stretch'><s></s></div></div>",
        "a1: 0 0 300 10
         a2: 0 13 300 10
         a3: 0 26 300 10
         a4: 0 39 800 10
         a5: 0 52 800 10
         a6: 10 65 280 10
         a7: 0 78 300 10
         a8: 0 91 300 10
         a9: 0 114 40 10",
    );
}

#[test]
fn auto_boxes_keep_their_content_width() {
    assert_boxes(
        "<div class=c style='display:flex;width:300px'><div id=b1 style='width:auto'><s></s></div></div>\
         <div class=c style='display:grid;width:300px;justify-items:start'><div id=b2 style='width:auto'><s></s></div></div>\
         <div class=c><div id=b3 style='display:inline-block;width:auto'><s></s></div></div>\
         <div class=c style='overflow:hidden'><div id=b4 style='float:left;width:auto'><s></s></div></div>\
         <div class=c style='width:300px'><div id=b5 style='display:inline-block;width:auto;margin:0 10px;padding:0 5px'><s></s></div></div>\
         <div class=c style='width:max-content'><div id=b6 style='display:inline-block;width:auto'><s></s></div></div>",
        "b1: 0 0 40 10
         b2: 0 13 40 10
         b3: 0 26 40 10
         b4: 0 39 40 10
         b5: 10 52 50 10
         b6: 0 65 40 10",
    );
}
