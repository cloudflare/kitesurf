// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text that goes empty and comes back, and other shapes of a paragraph's content.

use super::text_edits::Edit;
use super::*;

/// Rows below the edited block reach past the band that keeps shaped text, so moving them across
/// its edge must leave the same lines as a fresh page.
const ROWS: usize = 152;

fn rows() -> String {
    "<p class='row'>some words in a paragraph</p>".repeat(ROWS)
}

fn rows_after(element: &str) -> String {
    format!("{element}{}", rows())
}

fn edited_matches_fresh(css: &str, body: &str, selector: &str, label: &str, builds_zero: bool) {
    let mut page = Page::new(css, body);
    let element = page.only(selector);
    page.edit(element, Edit::Set, "changed words");
    let (builds, _) = page.work_of_layout();
    if builds_zero {
        assert_eq!(builds, 0, "{label}: text to text builds boxes");
    }
    page.assert_fresh(&format!("{label} changed"));
    for (value, step) in [("", "empty"), ("again words", "back")] {
        page.edit(element, Edit::Set, value);
        page.work_of_layout();
        page.assert_fresh(&format!("{label} {step}"));
    }
}

#[test]
fn a_paragraph_that_goes_empty_and_back_matches_a_fresh_page() {
    edited_matches_fresh(
        "",
        &rows_after("<p id='para'>an editable paragraph</p>"),
        "#para",
        "paragraph",
        true,
    );
}

#[test]
fn an_edit_that_grows_text_matches_a_fresh_page() {
    let body = rows_after("<p id='para' style='width:40px'>one</p>");
    let mut page = Page::new("", &body);
    let element = page.only("#para");
    for (value, label) in [
        ("one two three four five six seven eight", "grown"),
        ("one", "shrunk"),
    ] {
        page.edit(element, Edit::Set, value);
        let (builds, _) = page.work_of_layout();
        assert_eq!(builds, 0, "{label}: text to text builds boxes");
        page.assert_fresh(label);
    }
}

#[test]
fn whitespace_only_text_matches_a_fresh_page() {
    let mut page = Page::new("", &rows_after("<p id='para'> </p>"));
    let element = page.only("#para");
    for (value, label) in [
        ("changed words", "from whitespace"),
        ("   ", "to whitespace"),
    ] {
        page.edit(element, Edit::Set, value);
        page.work_of_layout();
        page.assert_fresh(label);
    }
}

#[test]
fn a_paragraph_with_only_a_break_matches_a_fresh_page() {
    edited_matches_fresh(
        "",
        &rows_after("<p id='para'><br></p>"),
        "#para",
        "break",
        false,
    );
}

#[test]
fn a_paragraph_with_an_empty_inline_child_matches_a_fresh_page() {
    edited_matches_fresh(
        "",
        &rows_after("<p id='para'><span></span>an editable paragraph</p>"),
        "#para",
        "empty inline child",
        true,
    );
}

#[test]
fn a_paragraph_with_before_content_matches_a_fresh_page() {
    edited_matches_fresh(
        "#para::before{content:'before '}",
        &rows_after("<p id='para'>an editable paragraph</p>"),
        "#para",
        "before content",
        true,
    );
}

#[test]
fn a_list_item_with_a_marker_matches_a_fresh_page() {
    edited_matches_fresh(
        "",
        &rows_after("<ul><li id='item'>an editable paragraph</li></ul>"),
        "#item",
        "list item",
        true,
    );
}
