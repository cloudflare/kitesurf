// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;

/// Border box size of a 1:1 item in a grid with one 100px row and one column of `column`.
fn item_size(column: &str, style: &str) -> [f32; 2] {
    let html = format!(
        "<!DOCTYPE html><div style='display:grid;grid-template:100px/{column}'>\
         <i id=i style='aspect-ratio:1/1;{style}'></i></div>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector("#i").expect("valid selector");
    let rect = dom.test_get_inline_aware_rect(id as u32);
    [rect.2, rect.3]
}

/// Column, `justify-self`, `align-self`, then the size without other limits, with
/// `height: 50px`, with `width: 50px` and with `min-height: 150px`.
#[test]
fn a_ratio_gives_way_to_sizes_and_explicit_stretching() {
    #[rustfmt::skip]
    let cases = [
        ("0px", "normal", "normal", [[0.0, 0.0], [50.0, 50.0], [50.0, 50.0], [150.0, 150.0]]),
        ("0px", "normal", "stretch", [[100.0, 100.0], [50.0, 50.0], [50.0, 100.0], [150.0, 150.0]]),
        ("0px", "normal", "start", [[0.0, 0.0], [50.0, 50.0], [50.0, 50.0], [150.0, 150.0]]),
        ("0px", "stretch", "normal", [[0.0, 0.0], [0.0, 50.0], [50.0, 50.0], [0.0, 150.0]]),
        ("0px", "stretch", "stretch", [[0.0, 100.0], [0.0, 50.0], [50.0, 100.0], [0.0, 150.0]]),
        ("0px", "stretch", "start", [[0.0, 0.0], [0.0, 50.0], [50.0, 50.0], [0.0, 150.0]]),
        ("0px", "start", "normal", [[100.0, 100.0], [50.0, 50.0], [50.0, 50.0], [150.0, 150.0]]),
        ("0px", "start", "stretch", [[100.0, 100.0], [50.0, 50.0], [50.0, 100.0], [150.0, 150.0]]),
        ("0px", "start", "start", [[0.0, 0.0], [50.0, 50.0], [50.0, 50.0], [150.0, 150.0]]),
        ("200px", "normal", "normal", [[200.0, 200.0], [50.0, 50.0], [50.0, 50.0], [200.0, 200.0]]),
        ("200px", "normal", "stretch", [[100.0, 100.0], [50.0, 50.0], [50.0, 100.0], [150.0, 150.0]]),
        ("200px", "normal", "start", [[200.0, 200.0], [50.0, 50.0], [50.0, 50.0], [200.0, 200.0]]),
        ("200px", "stretch", "normal", [[200.0, 200.0], [200.0, 50.0], [50.0, 50.0], [200.0, 200.0]]),
        ("200px", "stretch", "stretch", [[200.0, 100.0], [200.0, 50.0], [50.0, 100.0], [200.0, 150.0]]),
        ("200px", "stretch", "start", [[200.0, 200.0], [200.0, 50.0], [50.0, 50.0], [200.0, 200.0]]),
        ("200px", "start", "normal", [[100.0, 100.0], [50.0, 50.0], [50.0, 50.0], [150.0, 150.0]]),
        ("200px", "start", "stretch", [[100.0, 100.0], [50.0, 50.0], [50.0, 100.0], [150.0, 150.0]]),
        ("200px", "start", "start", [[0.0, 0.0], [50.0, 50.0], [50.0, 50.0], [150.0, 150.0]]),
    ];
    for (column, justify, align, want) in cases {
        for (limit, want) in ["", "height:50px", "width:50px", "min-height:150px"]
            .iter()
            .zip(want)
        {
            let style = format!("justify-self:{justify};align-self:{align};{limit}");
            assert_eq!(item_size(column, &style), want, "{column} {style}");
        }
    }
}

/// Tracks, item style, whether the item holds a 30x120 box, then the height of the grid and the
/// size of the item.
#[test]
fn a_ratio_item_gives_an_auto_row_its_height() {
    #[rustfmt::skip]
    let cases = [
        ("100px/200px", "", true, [100.0, 200.0, 200.0]),
        ("100px/200px", "padding:10px 20px", true, [100.0, 200.0, 180.0]),
        ("100px/200px", "padding:10px 20px;box-sizing:border-box", true, [100.0, 200.0, 200.0]),
        ("100px/200px", "align-self:stretch;padding:10px 20px", true, [100.0, 120.0, 100.0]),
        ("100px/200px", "height:50px", true, [100.0, 50.0, 50.0]),
        ("100px/200px", "width:50px", true, [100.0, 50.0, 120.0]),
        ("100px/200px", "align-self:start", true, [100.0, 200.0, 200.0]),
        ("100px/200px", "justify-self:start", true, [100.0, 100.0, 120.0]),
        ("100px/200px", "max-width:50px", true, [100.0, 50.0, 120.0]),
        ("100px/200px", "max-height:50px", true, [100.0, 50.0, 50.0]),
        ("100px/200px", "min-width:250px", true, [100.0, 250.0, 250.0]),
        ("100px/200px", "width:50%", true, [100.0, 100.0, 120.0]),
        ("auto/200px", "", false, [200.0, 200.0, 200.0]),
        ("auto/200px", "", true, [200.0, 200.0, 200.0]),
        ("auto/200px", "padding:10px 20px", false, [180.0, 200.0, 180.0]),
        ("auto/200px", "padding:10px 20px", true, [180.0, 200.0, 180.0]),
        ("auto/200px", "padding:10px 20px;box-sizing:border-box", false, [200.0, 200.0, 200.0]),
        ("auto/200px", "padding:10px 20px;box-sizing:border-box", true, [200.0, 200.0, 200.0]),
        ("auto/200px", "align-self:stretch;padding:10px 20px", false, [180.0, 200.0, 180.0]),
        ("auto/200px", "align-self:stretch;padding:10px 20px", true, [180.0, 200.0, 180.0]),
        ("auto/200px", "height:50px", false, [50.0, 50.0, 50.0]),
        ("auto/200px", "height:50px", true, [50.0, 50.0, 50.0]),
        ("auto/200px", "width:50px", false, [50.0, 50.0, 50.0]),
        ("auto/200px", "width:50px", true, [120.0, 50.0, 120.0]),
        ("auto/200px", "align-self:start", false, [200.0, 200.0, 200.0]),
        ("auto/200px", "align-self:start", true, [200.0, 200.0, 200.0]),
        ("auto/200px", "justify-self:start", false, [0.0, 0.0, 0.0]),
        ("auto/200px", "justify-self:start", true, [120.0, 120.0, 120.0]),
        ("auto/200px", "max-width:50px", false, [50.0, 50.0, 50.0]),
        ("auto/200px", "max-width:50px", true, [120.0, 50.0, 120.0]),
        ("auto/200px", "max-height:50px", false, [50.0, 50.0, 50.0]),
        ("auto/200px", "max-height:50px", true, [50.0, 50.0, 50.0]),
        ("auto/200px", "min-width:250px", false, [250.0, 250.0, 250.0]),
        ("auto/200px", "min-width:250px", true, [250.0, 250.0, 250.0]),
        ("auto/200px", "width:50%", false, [100.0, 100.0, 100.0]),
        ("auto/200px", "width:50%", true, [120.0, 100.0, 120.0]),
        ("auto/max-content", "", false, [0.0, 0.0, 0.0]),
        ("auto/max-content", "", true, [120.0, 120.0, 120.0]),
        ("auto/max-content", "padding:10px 20px", false, [20.0, 40.0, 20.0]),
        ("auto/max-content", "padding:10px 20px", true, [140.0, 160.0, 140.0]),
        ("auto/max-content", "padding:10px 20px;box-sizing:border-box", false, [40.0, 40.0, 40.0]),
        ("auto/max-content", "padding:10px 20px;box-sizing:border-box", true, [140.0, 140.0, 140.0]),
        ("auto/max-content", "align-self:stretch;padding:10px 20px", false, [20.0, 40.0, 20.0]),
        ("auto/max-content", "align-self:stretch;padding:10px 20px", true, [140.0, 160.0, 140.0]),
        ("auto/max-content", "height:50px", false, [50.0, 50.0, 50.0]),
        ("auto/max-content", "height:50px", true, [50.0, 50.0, 50.0]),
        ("auto/max-content", "width:50px", false, [50.0, 50.0, 50.0]),
        ("auto/max-content", "width:50px", true, [120.0, 50.0, 120.0]),
        ("auto/max-content", "align-self:start", false, [0.0, 0.0, 0.0]),
        ("auto/max-content", "align-self:start", true, [120.0, 30.0, 120.0]),
        ("auto/max-content", "justify-self:start", false, [0.0, 0.0, 0.0]),
        ("auto/max-content", "justify-self:start", true, [120.0, 120.0, 120.0]),
        ("auto/max-content", "max-width:50px", false, [0.0, 0.0, 0.0]),
        ("auto/max-content", "max-width:50px", true, [120.0, 50.0, 120.0]),
        ("auto/max-content", "max-height:50px", false, [0.0, 0.0, 0.0]),
        ("auto/max-content", "max-height:50px", true, [50.0, 50.0, 50.0]),
        ("auto/max-content", "min-width:250px", false, [250.0, 250.0, 250.0]),
        ("auto/max-content", "min-width:250px", true, [250.0, 250.0, 250.0]),
        ("auto/max-content", "width:50%", false, [0.0, 0.0, 0.0]),
        ("auto/max-content", "width:50%", true, [120.0, 60.0, 120.0]),
    ];
    for (tracks, style, filled, want) in cases {
        let content = if filled {
            "<b style='display:block;width:30px;height:120px'></b>"
        } else {
            ""
        };
        let html = format!(
            "<!DOCTYPE html><div id=g style='display:grid;width:300px;justify-content:start;\
             grid-template:{tracks}'><i id=i style='aspect-ratio:1/1;{style}'>{content}</i></div>"
        );
        let dom = DomHandle::new(&html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let rect = |selector: &str| {
            let id = dom.query_selector(selector).expect("valid selector");
            dom.test_get_inline_aware_rect(id as u32)
        };
        let (grid, item) = (rect("#g"), rect("#i"));
        assert_eq!([grid.3, item.2, item.3], want, "{tracks} {style} {filled}");
    }
}
