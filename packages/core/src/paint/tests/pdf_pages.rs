// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pages of a print. The rows are those of the page content, without the page margins.

#![cfg(test)]

use crate::paint::pdf::{
    plan_pages, record_doc_pdf_page, BandPlanner, PageSize, PageSizes, PdfPageBuffer, PlannedPage,
};
use crate::paint::scene_decode::decode;
use crate::paint::scene_record::RecordingScene;
use crate::DomHandle;

use super::pdf_glyph_text::GlyphTexts;

const PAGE: PageSize = PageSize {
    width: 816,
    height: 1000,
};

fn print(html: &str, sizes: PageSizes) -> (DomHandle, Vec<PlannedPage>) {
    let style = "<!doctype html>\
                 <style>body{margin:0}table{border-spacing:0}td,th{padding:0}</style>";
    let dom = DomHandle::new(&format!("{style}{html}"), "https://test.example/");
    dom.set_viewport(sizes.first.width, sizes.first.height);
    dom.set_media_type("print");
    dom.doc
        .borrow_mut()
        .layout
        .set_inline_eviction_enabled(false);
    dom.resolve_layout();
    let pages = plan_pages(&mut dom.doc.borrow_mut(), &sizes);
    (dom, pages)
}

fn rows(count: usize, style: &str) -> String {
    format!("<tr style='{style}'><td></td></tr>").repeat(count)
}

/// The first and last document row of each part of each page, and its row on the page.
fn parts_of(html: &str) -> Vec<Vec<(f64, f64, f64)>> {
    let sizes = PageSizes {
        first: PAGE,
        later: None,
    };
    let (_, pages) = print(html, sizes);
    let parts = |page: &PlannedPage| {
        page.parts()
            .map(|part| (part.rows.0, part.rows.1, part.place))
            .collect()
    };
    pages.iter().map(parts).collect()
}

#[test]
fn a_header_and_a_footer_show_on_every_page_of_their_table() {
    let group = "<tr style='height:40px'><td></td></tr>";
    let rows_of_60 = rows(20, "height:60px");
    let spaced = parts_of(&format!(
        "<table style='border-spacing:10px'><thead>{group}</thead><tfoot>{group}</tfoot>\
         <tbody>{rows_of_60}</tbody></table>"
    ));
    assert_eq!(
        spaced,
        [
            vec![(0.0, 950.0, 0.0), (1460.0, 1510.0, 950.0)],
            vec![(10.0, 60.0, 0.0), (950.0, 1510.0, 50.0)],
        ]
    );

    let unbreakable = rows(12, "height:130px;break-inside:avoid");
    let whole_rows = parts_of(&format!(
        "<table><thead>{group}</thead><tfoot>{group}</tfoot><tbody>{unbreakable}</tbody></table>"
    ));
    assert_eq!(
        whole_rows,
        [
            vec![(0.0, 950.0, 0.0), (1600.0, 1640.0, 950.0)],
            vec![(0.0, 40.0, 0.0), (950.0, 1640.0, 40.0)],
        ]
    );
}

#[test]
fn a_breakable_or_tall_header_shows_once() {
    let rows = rows(20, "height:60px");
    for (header, height) in [
        ("<thead style='break-inside:auto'>", 40.0),
        ("<thead>", 251.0),
    ] {
        let pages = parts_of(&format!(
            "<table>{header}<tr style='height:{height}px'><td></td></tr></thead>\
             <tbody>{rows}</tbody></table>"
        ));
        let end = height + 1200.0;
        assert_eq!(pages, [vec![(0.0, 1000.0, 0.0)], vec![(1000.0, end, 0.0)]]);
    }
}

#[test]
fn a_header_does_not_end_a_page() {
    let rows = rows(3, "height:200px;break-inside:avoid");
    let pages = parts_of(&format!(
        "<div style='height:950px'></div><table><thead><tr style='height:40px'><td></td></tr>\
         </thead><tbody>{rows}</tbody></table>"
    ));
    assert_eq!(pages, [vec![(0.0, 950.0, 0.0)], vec![(950.0, 1590.0, 0.0)]]);
}

#[test]
fn each_page_is_laid_out_at_its_own_width() {
    let later = PageSize {
        width: 816,
        height: 1056,
    };
    let sizes = PageSizes {
        first: PageSize {
            width: 416,
            height: 656,
        },
        later: Some([later, later]),
    };
    let (dom, pages) = print(
        "<div style='height:700px'></div><div id=half style='width:50%;height:20px'></div>\
         <div id=vw style='width:50vw;height:20px'></div>",
        sizes,
    );
    let shown: Vec<_> = pages
        .iter()
        .map(|page| (page.width, page.main.rows))
        .collect();
    assert_eq!(shown, [(416, (0.0, 656.0)), (816, (656.0, 740.0))]);
    // The layout is now that of the second page, but viewport units keep to the first one.
    let width = |selector: &str| {
        let node = dom.query_selector(selector).unwrap() as u32;
        dom.test_get_inline_aware_rect(node).2
    };
    assert_eq!((width("#half"), width("#vw")), (408.0, 208.0));
}

/// Number of glyphs and of filled shapes, such as images, that each page draws.
fn drawn_on(html: &str, sizes: PageSizes) -> Vec<(u64, u32)> {
    let (dom, pages) = print(html, sizes);
    let (mut fonts, mut images) = Default::default();
    let mut scene = RecordingScene::for_pdf();
    let count = |page: &PlannedPage| {
        let mut doc = dom.doc.borrow_mut();
        let buffer = PdfPageBuffer {
            scene: &mut scene,
            out: &mut Vec::new(),
            cache: None,
        };
        record_doc_pdf_page(
            &mut doc,
            page,
            &mut fonts,
            &mut images,
            &mut Vec::new(),
            buffer,
        );
        (scene.glyph_count(), scene.fill_count())
    };
    pages.iter().map(count).collect()
}

fn glyphs_of(html: &str, sizes: PageSizes) -> Vec<u64> {
    let pages = drawn_on(html, sizes);
    pages.into_iter().map(|(glyphs, _)| glyphs).collect()
}

#[test]
fn an_image_that_starts_a_page_is_not_on_the_page_before() {
    let one_size = PageSizes {
        first: PAGE,
        later: None,
    };
    let image = "<img style='display:block;width:512px;height:512px' src='data:image/png;base64,\
                 iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='>";
    for above in ["0", "80.25px"] {
        let html = format!("<div style='height:{above}'></div>{}", image.repeat(2));
        assert_eq!(drawn_on(&html, one_size), [(0, 1), (0, 1)], "{above}");
    }
}

#[test]
fn every_line_is_on_one_page_only() {
    let one_size = PageSizes {
        first: PAGE,
        later: None,
    };
    let later = PageSize {
        width: 716,
        height: 956,
    };
    let two_widths = PageSizes {
        first: PageSize {
            width: 816,
            height: 1056,
        },
        later: Some([later, later]),
    };
    let blocks = "<p style='height:100px;margin:0'>block</p>".repeat(40);
    assert_eq!(glyphs_of(&blocks, two_widths), [55, 45, 50, 45, 5]);

    let lines = "block<br>".repeat(60);
    let paragraph = format!("<p style='margin:0;font-size:16px;line-height:40px'>{lines}</p>");
    assert_eq!(glyphs_of(&paragraph, one_size), [125, 125, 50]);
}

/// Top margins of the first page, the even pages and the odd pages.
fn top_margins(html: &str, css: &str) -> Vec<f64> {
    let html = format!("{html}<head><style>{css}</style></head><body>x</body></html>");
    let dom = DomHandle::new(&html, "https://test.example/");
    let json = dom.page_box_json();
    let first: serde_json::Value = serde_json::from_str(&json).unwrap();
    let top = |page: &serde_json::Value| page["marginTopPt"].as_f64().unwrap() / 0.75;
    let later = first["laterPages"].as_array();
    let later = later.into_iter().flatten().map(top);
    std::iter::once(top(&first)).chain(later).collect()
}

#[test]
fn page_pseudo_classes_select_pages() {
    let first_and_right = "@page :first{margin:10px}@page{margin:50px}@page :right{margin:20px}";
    assert_eq!(top_margins("<html>", first_and_right), [10.0, 50.0, 20.0]);
    let sides = "@page{margin:50px}@page :left{margin:100px}@page :right{margin:10px}";
    assert_eq!(top_margins("<html>", sides), [10.0, 100.0, 10.0]);
    assert_eq!(top_margins("<html dir=rtl>", sides), [100.0, 10.0, 100.0]);
    let important = "@page :first{margin-top:30px}@page{margin:50px !important}";
    assert_eq!(top_margins("<html>", important), [50.0, 50.0, 50.0]);
    assert_eq!(top_margins("<html>", "@page{margin:50px}"), [50.0]);
}

#[test]
fn page_rules_leave_the_other_margins_unset() {
    let html = "<style>@page{margin-top:30px;margin-left:0}</style>x";
    let json = DomHandle::new(html, "https://test.example/").page_box_json();
    let page: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(page["marginTopPt"], 22.5);
    assert_eq!(page["marginLeftPt"].as_f64(), Some(0.0));
    assert!(page["marginRightPt"].is_null() && page["marginBottomPt"].is_null());
}

/// Sixty blocks far below a 600px viewport, tall enough for layout to free their children.
fn far_blocks() -> String {
    (0..60)
        .map(|index| format!("<div><p id=p{index}>paragraph {index}</p><p>more</p></div>"))
        .collect()
}

fn far_document(html: &str, evict: bool) -> DomHandle {
    let style = "<!doctype html><style>body{margin:0}p{margin:20px 0;height:30px}</style>";
    let dom = DomHandle::new(&format!("{style}{html}"), "https://test.example/");
    dom.set_viewport(600, 600);
    dom.set_media_type("print");
    dom.doc
        .borrow_mut()
        .layout
        .set_inline_eviction_enabled(evict);
    dom.resolve_layout();
    dom
}

const FAR_SIZES: PageSizes = PageSizes {
    first: PageSize {
        width: 600,
        height: 600,
    },
    later: None,
};

/// The glyph text of each planned page, recorded as PDF page scenes.
fn page_texts(dom: &DomHandle, pages: &[PlannedPage]) -> Vec<String> {
    let (mut fonts, mut images) = Default::default();
    let mut scene = RecordingScene::for_pdf();
    pages
        .iter()
        .map(|page| {
            let mut doc = dom.doc.borrow_mut();
            let mut out = Vec::new();
            let buffer = PdfPageBuffer {
                scene: &mut scene,
                out: &mut out,
                cache: None,
            };
            record_doc_pdf_page(
                &mut doc,
                page,
                &mut fonts,
                &mut images,
                &mut Vec::new(),
                buffer,
            );
            let mut texts = GlyphTexts::default();
            decode(&out, &mut texts).unwrap();
            let runs = texts.runs.into_iter();
            runs.filter_map(|(_, text)| text).flatten().collect()
        })
        .collect()
}

#[test]
fn a_pdf_of_freed_blocks_matches_one_without_them() {
    let html = far_blocks();
    let freed = far_document(&html, true);
    let kept = far_document(&html, false);
    assert!(
        freed.doc.borrow().layout.has_freed_blocks(),
        "the fixture must free far blocks"
    );
    assert!(!kept.doc.borrow().layout.has_freed_blocks());
    let freed_pages = plan_pages(&mut freed.doc.borrow_mut(), &FAR_SIZES);
    let kept_pages = plan_pages(&mut kept.doc.borrow_mut(), &FAR_SIZES);
    assert_eq!(freed_pages.len(), kept_pages.len());
    let texts = page_texts(&freed, &freed_pages);
    assert!(
        texts.iter().any(|text| text.contains("paragraph 59")),
        "the last block is missing: {texts:?}"
    );
    assert_eq!(texts, page_texts(&kept, &kept_pages));
}

#[test]
fn a_pdf_after_a_far_text_edit_matches_one_without_freed_blocks() {
    let html = far_blocks();
    let freed = far_document(&html, true);
    let kept = far_document(&html, false);
    assert!(freed.doc.borrow().layout.has_freed_blocks());
    for dom in [&freed, &kept] {
        let last = dom.query_selector("#p59").unwrap() as u32;
        assert!(dom.set_node_text(last, "edited 59"));
        dom.resolve_layout();
    }
    assert!(
        freed.doc.borrow().layout.has_freed_blocks(),
        "the edit must leave far blocks freed"
    );
    let freed_pages = plan_pages(&mut freed.doc.borrow_mut(), &FAR_SIZES);
    let kept_pages = plan_pages(&mut kept.doc.borrow_mut(), &FAR_SIZES);
    assert_eq!(freed_pages.len(), kept_pages.len());
    let texts = page_texts(&freed, &freed_pages);
    assert!(
        texts.iter().any(|text| text.contains("edited 59")),
        "the edited block is missing: {texts:?}"
    );
    assert_eq!(texts, page_texts(&kept, &kept_pages));
}

const SMALL: PageSizes = PageSizes {
    first: PageSize {
        width: 400,
        height: 300,
    },
    later: None,
};

/// Page main rows of `html`, planned one shaped band at a time and with every line kept.
fn rows_banded_and_kept(html: &str) -> (Vec<(f64, f64)>, Vec<(f64, f64)>) {
    let (_, kept) = print(html, SMALL);
    let style = "<!doctype html><style>body{margin:0}</style>";
    let dom = DomHandle::new(&format!("{style}{html}"), "https://test.example/");
    dom.set_viewport(400, 300);
    dom.set_media_type("print");
    dom.resolve_layout();
    let mut doc = dom.doc.borrow_mut();
    doc.lay_out_freed_blocks();
    let mut planner = BandPlanner::new(&doc, SMALL);
    let mut banded = Vec::new();
    while let Some(page) = planner.next_page(&mut doc) {
        banded.push(page.main.rows);
        let end = page.main.rows.1;
        planner.evict_if_due(&mut doc, Some((end, end + 300.0)));
    }
    let rows = |pages: &[PlannedPage]| pages.iter().map(|page| page.main.rows).collect();
    (banded, rows(&kept))
}

fn assert_same_rows(html: &str) {
    let (banded, kept) = rows_banded_and_kept(html);
    assert_eq!(banded, kept);
}

/// Past four viewports and 256 lines, far below the first page, so print reshapes it per page.
#[test]
fn a_giant_paragraph_reshaped_per_page_breaks_the_rows_a_kept_one_does() {
    let lines = "x<br>".repeat(260);
    let html = format!(
        "<div style='height:2000px'></div>\
         <p style='margin:0;font-size:10px;line-height:21px;orphans:1;widows:1'>{lines}</p>"
    );
    assert_same_rows(&html);
}

#[test]
fn a_short_paragraph_breaks_the_rows_a_kept_one_does() {
    let html = "<div style='height:2000px'></div>\
                <p style='margin:0;font-size:10px;line-height:21px;orphans:1;widows:1'>\
                x<br>short</p>";
    assert_same_rows(html);
}
