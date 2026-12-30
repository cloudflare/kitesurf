// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Table cell content, vertical alignment, used sizes, and column fragments.

#![cfg(test)]

use crate::DomHandle;

/// Rects of the matched elements as `[x, y, width, height]`, relative to the page.
fn rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all(selector).expect("valid selector");
    ids.iter()
        .map(|id| {
            let node = dom.resolve_node_id(*id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height]
        })
        .collect()
}

/// Rects of the `<i>` elements as `[x, y, width, height]`, relative to the page.
fn items(html: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0'>{html}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all("i").expect("valid selector");
    ids.iter()
        .map(|id| {
            let node = dom.resolve_node_id(*id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height]
        })
        .collect()
}

#[allow(dead_code)]
fn grid(style: &str, children: &[&str]) -> Vec<[f32; 4]> {
    let children: String = children
        .iter()
        .map(|style| format!("<i style='{style}'></i>"))
        .collect();
    items(&format!(
        "<div style='display:grid;{style}'>{children}</div>"
    ))
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.6
}

fn inline_block_width(font: &str, text: &str) -> f32 {
    let html = format!(
        "<!DOCTYPE html><body style=\"margin:0;{font}\">\
         <span style=\"display:inline-block\">{text}</span></body>"
    );
    rects(&html, "span")[0][2]
}

#[test]
fn anonymous_cell_spans_keep_the_space_between_them() {
    let html = "<!DOCTYPE html><body style=\"margin:0;font:16px monospace\">\
                <div id=\"t\" style=\"display:table\"><div style=\"display:table-row\">\
                <span>Col </span><span>3</span></div></div></body>";
    let spans = rects(html, "span");
    assert_eq!(spans[0][1], spans[1][1], "the spans share one line");
    let table_width = rects(html, "#t")[0][2];
    let want = inline_block_width("font:16px monospace", "Col 3");
    assert!(
        close(table_width, want),
        "table width {table_width} vs inline-block {want}"
    );

    let alone = "<!DOCTYPE html><body style=\"margin:0;font:16px monospace\">\
                 <div id=\"t\" style=\"display:table\"><div style=\"display:table-row\">\
                 <span>Col </span></div></div></body>";
    let alone_width = rects(alone, "#t")[0][2];
    let want = inline_block_width("font:16px monospace", "Col");
    assert!(
        close(alone_width, want),
        "table width {alone_width} vs inline-block {want}"
    );
}

#[test]
fn max_content_trims_the_trailing_space_inside_an_inline_box() {
    let html = "<!DOCTYPE html><body style=\"margin:0;font:20px/20px monospace\">\
                <div id=\"m\" style=\"width:max-content\"><span>Col </span></div></body>";
    let width = rects(html, "#m")[0][2];
    let want = inline_block_width("font:20px/20px monospace", "Col");
    assert!(
        close(width, want),
        "max-content {width} vs inline-block {want}"
    );
}

fn aligned_flow(style: &str) -> [f32; 4] {
    let html = format!(
        "<!DOCTYPE html><body style=\"margin:0;font:20px/20px monospace\">\
         <div style=\"display:table\"><div style=\"display:table-row\">\
         <div style=\"display:table-cell;width:100px;{style}\">\
         <div id=\"flow\" style=\"height:20px;width:10px\"></div>\
         </div></div></div></body>"
    );
    rects(&html, "#flow")[0]
}

#[test]
fn vertical_align_uses_the_in_flow_content_height() {
    assert_eq!(aligned_flow("height:100px;vertical-align:middle")[1], 40.0);
    assert_eq!(aligned_flow("height:100px;vertical-align:bottom")[1], 80.0);
    assert_eq!(aligned_flow("height:100px;vertical-align:top")[1], 0.0);
    assert_eq!(
        aligned_flow("height:100px;padding:10px;vertical-align:middle")[1],
        50.0
    );
    assert_eq!(aligned_flow("vertical-align:middle")[1], 0.0);
}

#[test]
fn absolute_percentage_table_cells_use_the_used_size() {
    let html = "<!DOCTYPE html><body style=\"margin:0;font:16px monospace\">\
                <div style=\"width:80px;height:76px;position:relative\">\
                <span style=\"display:table;position:absolute;left:0;top:0;width:50%;height:50%\">\
                <span id=\"cell\" style=\"display:table-cell\">abc</span></span></div></body>";
    let cell = rects(html, "#cell")[0];
    assert_eq!((cell[2], cell[3]), (40.0, 38.0));

    let fixed = "<!DOCTYPE html><body style=\"margin:0;font:16px monospace\">\
                 <div style=\"width:80px;height:76px;position:relative\">\
                 <span style=\"display:table;position:absolute;left:0;top:0;width:40px;height:38px\">\
                 <span id=\"cell\" style=\"display:table-cell\">abc</span></span></div></body>";
    let cell = rects(fixed, "#cell")[0];
    assert_eq!((cell[2], cell[3]), (40.0, 38.0));
}

#[test]
fn columns_and_column_groups_have_fragments() {
    let html = "<!DOCTYPE html><body style=\"margin:0;font:20px/20px monospace\">\
                <table style=\"border-spacing:0\"><colgroup><col><col></colgroup>\
                <tr><td style=\"width:40px;height:20px;padding:0\">\
                <td style=\"width:60px;padding:0\"></tr></table></body>";
    assert_eq!(rects(html, "colgroup"), vec![[0.0, 0.0, 100.0, 20.0]]);
    assert_eq!(
        rects(html, "col"),
        vec![[0.0, 0.0, 40.0, 20.0], [40.0, 0.0, 60.0, 20.0]]
    );
}

#[test]
fn collapsed_cell_content_starts_at_half_the_border() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
                table{border-collapse:collapse;font:20px/1 serif}\
                td{border-left:120px solid orange;border-right:0;padding:0;width:80px}\
                </style><table><tbody><tr><td id=\"t\">\
                <b style=\"display:inline-block;width:5px;height:5px\"></b>\
                </td></tr></tbody></table>";
    let td = rects(html, "#t")[0];
    let b = rects(html, "b")[0];
    assert_eq!((td[0], td[2]), (60.0, 140.0));
    assert_eq!(b[0], 120.0);

    let separate = "<!DOCTYPE html><style>body{margin:0}\
                    table{border-collapse:separate;font:20px/1 serif}\
                    td{border-left:120px solid orange;border-right:0;padding:0;width:80px}\
                    </style><table><tbody><tr><td id=\"t\">\
                    <b style=\"display:inline-block;width:5px;height:5px\"></b>\
                    </td></tr></tbody></table>";
    let td = rects(separate, "#t")[0];
    let b = rects(separate, "b")[0];
    assert_eq!(b[0] - td[0], 120.0);
}

#[test]
fn a_percentage_width_table_flex_item_shrinks() {
    let html = "<!DOCTYPE html><style>html,body{margin:0}.c{display:flex;width:200px}\
                .l{width:200px}table{border-spacing:0}td{padding:0}\
                i{display:inline-block;width:10px;height:10px}</style>\
                <div class=\"c\"><div class=\"l\" id=\"l\"></div>\
                <table id=\"t\" style=\"width:100%\"><tbody><tr>\
                <td id=\"d1\"><i></i><i></i></td><td id=\"d2\"><i></i><i></i></td>\
                </tr></tbody></table></div>";
    assert_eq!(rects(html, "#l")[0][2], 100.0);
    let table = rects(html, "#t")[0];
    assert_eq!((table[0], table[2]), (100.0, 100.0));
}

/// A row inside a row is a table of its own in an anonymous cell: it does not fill the column.
#[test]
fn a_row_inside_a_row_keeps_its_own_width() {
    let got = items(
        "<style>i,b,div{display:block}.r{display:table-row}.c{display:table-cell}</style>\
         <div style='display:table;line-height:0'><div class=r>\
         <div class=c><b style='width:100px;height:10px'></b></div>\
         <i class=r><div class=c><b style='width:100px;height:10px'></b></div></i></div>\
         <div class=r><div class=c></div>\
         <div class=c><b style='width:200px;height:10px'></b></div></div></div>",
    );
    assert_eq!(got, [[100.0, 0.0, 100.0, 10.0]]);
}

#[test]
fn table_parts_resolve_percentage_offsets_against_their_direct_parent() {
    const R: &str = "position:relative;top:50%";
    // Styles of the table, group, row and cell, and the shift of the part with the offset.
    let cases = [
        ("height:200px", "", R, "", 0.0),
        ("height:200px", "", "", R, 0.0),
        ("", "height:200px", "", R, 0.0),
        ("", "", "height:200px", R, 100.0),
        ("height:200px", "height:100px", R, "", 50.0),
        ("height:200px", "", "height:100px", R, 50.0),
        ("height:200px", R, "", "", 100.0),
        (
            "height:200px;border:10px solid;box-sizing:border-box",
            R,
            "",
            "",
            90.0,
        ),
        ("min-height:200px", R, "", "", 0.0),
        ("", "", "height:20px", R, 10.0),
    ];
    for (table, group, row, cell, shift) in cases {
        let page = |offset: &str| {
            let html = format!(
                "<!DOCTYPE html><style>body{{margin:0}}table{{border-spacing:0}}td{{padding:0}}\
                 td>div{{width:50px;height:50px}}</style><table style='{table}'>\
                 <tbody style='{group}'><tr style='{row}'><td style='{cell}'><div></div></table>"
            );
            rects(&html.replace("top:50%", offset), "td")[0][1]
        };
        let case = format!("{table}|{group}|{row}|{cell}");
        assert_eq!(page("top:50%") - page("top:0"), shift, "{case}");
    }
}

#[test]
fn table_captions_sit_outside_the_definite_height() {
    let html = "<!DOCTYPE html><body style=\"margin:0\"><style>table{border-collapse:separate;border-spacing:0}td{padding:0;width:20px}</style>\
        <table id=\"t\" style=\"height:100px\"><caption id=\"cap\">cap</caption><tr><td id=\"c\" style=\"height:20px\"></td></tr></table></body>";
    let table = rects(html, "#t")[0];
    let cap = rects(html, "#cap")[0];
    let cell = rects(html, "#c")[0];
    assert_eq!(cell[3], 100.0);
    assert_eq!(table[3], cap[3] + 100.0);
    assert_eq!(cell[1], cap[1] + cap[3]);
}

#[test]
fn captions_follow_the_writing_mode_of_the_table() {
    let html = "<!DOCTYPE html><body style=\"margin:0\"><style>\
        .t{display:table;border-spacing:5px;border:2px solid;inline-size:100px}\
        .c{display:table-caption}.d{display:table-cell;block-size:10px}</style>\
        <div id=\"t\" class=\"t\" style=\"writing-mode:vertical-lr\">\
        <div id=\"cap\" class=\"c\" style=\"block-size:20px;margin:3px 4px 5px 6px\"></div>\
        <div style=\"display:table-column;inline-size:15px\"></div>\
        <div style=\"display:table-row\"><div id=\"d\" class=\"d\"></div><div class=\"d\"></div></div></div>";
    assert_eq!(rects(html, "#t")[0], [0.0, 0.0, 54.0, 104.0]);
    assert_eq!(rects(html, "#cap")[0], [6.0, 3.0, 20.0, 96.0]);
    assert_eq!(rects(html, "#d")[0], [37.0, 7.0, 10.0, 15.0]);
    let rtl = "<!DOCTYPE html><body style=\"margin:0\">\
        <div dir=\"rtl\" style=\"display:table;width:200px\"><div id=\"cap\" \
        style=\"display:table-caption;width:60px;height:10px;margin:3px 4px 5px 6px\"></div>\
        <div style=\"display:table-cell;height:10px\"></div></div>";
    // The body is as wide as the page, and the table is at its left edge.
    let cap = rects(rtl, "#cap")[0];
    assert_eq!(cap, [136.0, 3.0, 60.0, 10.0]);
}

#[test]
fn collapsed_row_and_column_cells_keep_their_other_axis() {
    let html = "<!DOCTYPE html><body style=\"margin:0\"><style>table{display:table;border-collapse:separate;border-spacing:0}tr{display:table-row}td{display:table-cell;padding:0}</style>\
        <table id=\"t\"><tr id=\"r1\" style=\"visibility:collapse\"><td id=\"a\" style=\"height:50px;width:100px\"></td></tr>\
        <tr><td id=\"b\" style=\"height:50px;width:20px\"></td></tr></table></body>";
    let table = rects(html, "#t")[0];
    let r1 = rects(html, "#r1")[0];
    let a = rects(html, "#a")[0];
    let b = rects(html, "#b")[0];
    assert_eq!(table[2], 100.0);
    assert_eq!(r1[3], 0.0);
    assert_eq!((a[2], a[3]), (100.0, 0.0));
    assert_eq!((b[2], b[3]), (100.0, 50.0));
}

#[test]
fn empty_row_group_sits_at_grid_origin() {
    let html = "<!DOCTYPE html><body style=\"margin:0\"><style>\
        x-table{display:table;border-spacing:10px;position:relative}\
        x-tbody{display:table-row-group}x-tr{display:table-row}x-td{display:table-cell}</style>\
        <x-table id=\"t\"><x-tbody id=\"e\"></x-tbody><x-tbody id=\"b\"><x-tr><x-td id=\"c\" style=\"padding:50px\"></x-td></x-tr></x-tbody></x-table></body>";
    let table = rects(html, "#t")[0];
    let empty = rects(html, "#e")[0];
    let body = rects(html, "#b")[0];
    assert_eq!(empty, [table[0] + 10.0, table[1], 100.0, 0.0]);
    assert_eq!(body, [table[0] + 10.0, table[1] + 10.0, 100.0, 100.0]);
}

#[test]
fn percentage_offsets_look_through_anonymous_blocks() {
    let page = |outer_height: &str, top: &str| {
        format!(
            "<!DOCTYPE html><body style=\"margin:0\">\
             <div id=\"outer\" style=\"height:{outer_height};width:100px\">\
             <span style=\"position:relative;top:100px;left:100px\">\
             <div id=\"inner\" style=\"position:relative;top:{top};left:-100%;width:100px;height:100px\"></div>\
             </span></div></body>"
        )
    };
    let html = page("100px", "-100%");
    let outer = rects(&html, "#outer")[0];
    let inner = rects(&html, "#inner")[0];
    assert_eq!(outer[1], 0.0);
    assert_eq!(inner[1], 0.0);
    let html = page("200px", "-100%");
    let outer = rects(&html, "#outer")[0];
    let inner = rects(&html, "#inner")[0];
    assert_eq!(outer[1], 0.0);
    assert_eq!(inner[1], -100.0);
    let html = "<!DOCTYPE html><body style=\"margin:0\">\
         <div id=\"outer\" style=\"width:100px\">\
         <span style=\"position:relative\">\
         <div id=\"inner\" style=\"position:relative;top:-100%;width:100px;height:100px\"></div>\
         </span></div></body>";
    let inner = rects(html, "#inner")[0];
    assert_eq!(inner[1], 0.0);
}

#[test]
fn nested_tables_with_overflow_auto_fill_the_viewport() {
    let html = r#"<!DOCTYPE html><style>
    ::-webkit-scrollbar { width:.75rem; height:.75rem }
    html, body, x-table, table, div { width: 100%; height: 100%; }
    x-table { display: table; }
    </style><body id="target" style="overflow: auto;">
      <x-table>
        <div style="position: relative; overflow: auto;">
          <div style="position: absolute; top: 0; left: 0;">
            <x-table><x-table><x-table><x-table><x-table><x-table><x-table><x-table><x-table><x-table>
              <table><tr></tr><tr><td>
                <div style="position: relative; overflow: auto;">
                  <div style="position: absolute; top: 0; left: 0;">
                    <x-table><x-table></x-table></x-table>
                  </div>
                </div>
              </td></tr></table>
            </x-table></x-table></x-table></x-table></x-table></x-table></x-table></x-table></x-table></x-table>
          </div>
        </div>
      </x-table>
    </body>"#;
    let tables = rects(html, "x-table");
    let body = rects(html, "body")[0];
    assert!(body[3] > 500.0, "body height {}", body[3]);
    assert!(
        close(tables[0][3], body[3]),
        "outer {:?}, body {:?}",
        tables[0],
        body
    );
    assert!(
        tables.last().expect("tables")[3] > 400.0,
        "innermost {:?}",
        tables.last()
    );
}
