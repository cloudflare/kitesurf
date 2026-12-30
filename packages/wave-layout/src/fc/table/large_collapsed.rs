// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::LayoutEngine;
use wave_dom::Document;
use wave_text::TextContext;

/// The size of a table with collapsed 4px borders around 2px boxes, with `columns` cells in the
/// first row and one cell across all columns in each other row.
fn table_size(rows: usize, columns: usize) -> (f32, f32) {
    let first = "<td><p></p></td>".repeat(columns);
    let others = format!("<tr><td colspan={columns}><p></p></td></tr>").repeat(rows - 1);
    let mut doc = Document::from_html(&format!(
        "<!doctype html><style>p{{margin:0;width:2px;height:2px}}\
         table{{border-collapse:collapse}}td{{padding:0;border:4px solid red}}</style>\
         <table><tr>{first}</tr>{others}</table>"
    ));
    doc.resolve_styles();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut TextContext::new());
    let table = doc
        .query_selector(doc.root(), "table")
        .expect("valid selector")
        .expect("table");
    let rect = engine.bounding_client_rect(table).expect("rect");
    (rect.width, rect.height)
}

#[test]
fn a_large_table_keeps_its_collapsed_borders() {
    assert_eq!(table_size(300, 160), (964.0, 1804.0));
    assert_eq!(table_size(320, 160), (964.0, 1924.0));
}
