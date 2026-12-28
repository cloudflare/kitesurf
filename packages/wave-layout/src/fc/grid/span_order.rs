// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::LayoutEngine;
use wave_dom::Document;
use wave_text::TextContext;

/// `(start line, end line, width)` of an item.
type Item = (usize, usize, u32);

fn column_widths(columns: &str, items: &[Item], count: usize) -> Vec<f32> {
    let mut html = format!(
        "<!doctype html><body><div style='display:grid;width:max-content;\
         grid-template-columns:{columns}'>"
    );
    for (start, end, width) in items {
        html += &format!(
            "<div style='grid-column:{start}/{end}'>\
             <div style='width:{width}px;height:5px'></div></div>"
        );
    }
    for column in 1..=count {
        html += &format!("<p id=c{column} style='grid-column:{column};grid-row:9;margin:0'></p>");
    }
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut TextContext::new());
    (1..=count)
        .map(|column| {
            let probe = doc
                .query_selector(doc.root(), &format!("#c{column}"))
                .expect("valid selector")
                .expect("probe");
            engine.bounding_client_rect(probe).expect("rect").width
        })
        .collect()
}

/// Items of one span grow their columns together, so their order does not matter. The widths are
/// from Chrome 159.
#[test]
fn spanning_items_size_columns_the_same_in_any_order() {
    let cases: &[(&str, &[Item], &[f32])] = &[
        (
            "auto auto auto",
            &[(1, 3, 100), (2, 4, 60)],
            &[50.0, 50.0, 30.0],
        ),
        (
            "auto auto auto",
            &[(1, 3, 100), (2, 4, 200), (1, 2, 10)],
            &[55.0, 100.0, 100.0],
        ),
        (
            "minmax(0,max-content) max-content minmax(20px,auto) auto",
            &[(1, 3, 100), (2, 4, 90), (3, 5, 70)],
            &[0.0, 100.0, 20.0, 50.0],
        ),
        (
            "auto minmax(auto,40px) auto",
            &[(1, 3, 100), (2, 4, 60)],
            &[60.0, 40.0, 20.0],
        ),
        (
            "auto auto auto auto",
            &[(1, 4, 90), (2, 5, 150), (2, 4, 40)],
            &[16.65625, 56.65625, 56.671875, 36.671875],
        ),
        (
            "auto minmax(min-content,1fr) minmax(min-content,2fr)",
            &[(1, 3, 100), (2, 4, 90)],
            &[0.0, 100.0, 200.0],
        ),
        (
            "fit-content(30px) auto auto",
            &[(1, 3, 100), (2, 4, 60)],
            &[50.0, 50.0, 30.0],
        ),
    ];
    for (columns, items, expected) in cases {
        let reversed: Vec<Item> = items.iter().rev().copied().collect();
        for items in [*items, &reversed] {
            let widths = column_widths(columns, items, expected.len());
            let matches = widths
                .iter()
                .zip(*expected)
                .all(|(a, b)| (a - b).abs() < 0.02);
            assert!(
                matches,
                "{columns} {items:?}: expected {expected:?}, got {widths:?}"
            );
        }
    }
}
