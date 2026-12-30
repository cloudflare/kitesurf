// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edits on a page with the parts of a wiki article, which must stay as cheap as on a plain one.

use super::text_edits::Edit;
use super::*;

const CSS: &str = "\
@font-face{font-family:Web;src:url(x.woff2)}
body{font:10px/12px Arimo;margin:0}
p{margin:0}
.left{float:left;width:30px;height:30px;margin:2px}
.cols{columns:2;width:300px}
.flex{display:flex}
td{padding:1px}
";

fn wiki_page() -> Page {
    let row =
        "<p class='row'>some words in a paragraph with a <a href='#'>link</a> and more words</p>";
    let long_link = "<p class='row'>words before <a class='long' href='#'>a link whose text is long enough to wrap over more than one line of the paragraph</a> after</p>";
    let table = "<table><tr><td>one</td><td id='cell'>two words</td></tr>\
                 <tr><td>three</td><td>four</td></tr></table>";
    let list = "<ul><li>first</li><li id='item'>second item</li><li>third</li></ul>";
    let columns =
        "<div class='cols'><p id='column'>column words that need several lines in a column</p>\
                   <p>more words in the second column of the section</p></div>";
    let flex = "<div class='flex'><p>flex start</p><p id='flexitem'>flex item</p></div>";
    let float = "<div class='left'></div><p id='beside'>text beside a float</p>";
    let body = format!(
        "{columns}{flex}{float}{table}{list}<p id='para'>an editable paragraph</p>{long_link}{}",
        row.repeat(4_067)
    );
    Page::new(CSS, &body)
}

#[test]
fn wiki_edits_build_no_boxes() {
    let targets = [
        ("paragraph", "#para"),
        ("link", ".row a"),
        ("wrapping link", ".long"),
        ("table cell", "#cell"),
        ("list item", "#item"),
        ("beside float", "#beside"),
        ("flex item", "#flexitem"),
        ("column", "#column"),
    ];
    let page = wiki_page();
    assert!(
        page.engine.boxes().len() > 4096,
        "{}",
        page.engine.boxes().len()
    );
    for (name, selector) in targets {
        let mut page = wiki_page();
        let element = page.select(selector)[0];
        page.edit(element, Edit::Set, "changed words");
        let (builds, laid_out) = page.work_of_layout();
        assert_eq!(builds, 0, "{name}: boxes are built again");
        assert!(laid_out <= 12, "{name}: {laid_out} boxes laid out");
        page.edit(element, Edit::Set, "");
        let (empty_builds, empty_laid_out) = page.work_of_layout();
        page.edit(element, Edit::Set, "again words");
        let (back_builds, back_laid_out) = page.work_of_layout();
        eprintln!(
            "{name}: empty={empty_builds}/{empty_laid_out} back={back_builds}/{back_laid_out}"
        );
        page.assert_fresh(name);
    }
}
