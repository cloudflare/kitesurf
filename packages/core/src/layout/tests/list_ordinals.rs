// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! List marker numbers and the CSS `list-item` counter are separate sequences.

#![cfg(test)]

use crate::DomHandle;

fn setup(body: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!(
            r#"<!DOCTYPE html><html><head><style>
              li::before,.i::before{{content:"[" counters(list-item,".") "]"}}
              ol,ul,menu{{list-style:decimal}}
              .i{{display:list-item;list-style:decimal}}
            </style></head><body>{body}</body></html>"#
        ),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn synthetic_texts(dom: &DomHandle) -> Vec<String> {
    let dump = dom.debug_dump_inline_layouts();
    dump.lines()
        .filter_map(|line| line.strip_prefix("synthetic text: "))
        .filter_map(|text| {
            text.strip_prefix('"')
                .and_then(|text| text.strip_suffix('"'))
                .map(str::to_string)
        })
        .collect()
}

fn bracketed_texts(dom: &DomHandle) -> Vec<String> {
    synthetic_texts(dom)
        .into_iter()
        .filter_map(|text| {
            text.strip_prefix('[')
                .and_then(|text| text.strip_suffix(']'))
                .map(str::to_string)
        })
        .collect()
}

fn marker_texts(dom: &DomHandle) -> Vec<String> {
    synthetic_texts(dom)
        .into_iter()
        .filter_map(|text| {
            let number = text.strip_suffix(". ")?;
            number.parse::<i32>().ok()?;
            Some(format!("{number}."))
        })
        .collect()
}

fn check(body: &str, markers: &[&str], brackets: &[&str]) {
    let dom = setup(body);
    assert_eq!(marker_texts(&dom), markers, "markers for {body}");
    assert_eq!(bracketed_texts(&dom), brackets, "brackets for {body}");
}

#[test]
fn reversed_list_starts_at_the_item_count_and_counts_down() {
    check(
        "<ol reversed><li></li><li></li><li></li></ol>",
        &["3.", "2.", "1."],
        &["3", "2", "1"],
    );
}

#[test]
fn reversed_list_follows_author_increments() {
    check(
        r#"<ol reversed>
          <li style="counter-increment:list-item 3"></li>
          <li style="counter-increment:list-item 1"></li>
          <li style="counter-increment:list-item 8"></li>
        </ol>"#,
        &["-17.", "-16.", "-8."],
        &["-17", "-16", "-8"],
    );
    check(
        r#"<ol reversed>
          <li style="counter-increment:list-item -2"></li>
          <li style="counter-increment:list-item -2"></li>
          <li style="counter-increment:list-item -2"></li>
        </ol>"#,
        &["6.", "4.", "2."],
        &["6", "4", "2"],
    );
}

#[test]
fn reversed_list_start_attribute_sets_both_sequences() {
    check(
        "<ol reversed start=10><li></li><li></li></ol>",
        &["10.", "9."],
        &["10", "9"],
    );
}

#[test]
fn reversed_item_increment_value_and_counter_set() {
    check(
        r#"<ol reversed><li></li>
          <li style="counter-increment:list-item 0"></li><li></li></ol>"#,
        &["2.", "2.", "1."],
        &["2", "2", "1"],
    );
    check(
        "<ol reversed><li></li><li value=7></li><li></li></ol>",
        &["8.", "7.", "6."],
        &["8", "7", "6"],
    );
    check(
        r#"<ol reversed><li></li>
          <li style="counter-set:list-item 7"></li><li></li></ol>"#,
        &["8.", "7.", "6."],
        &["8", "7", "6"],
    );
    check(
        "<ol reversed start=10><li></li><li value=5></li><li></li></ol>",
        &["10.", "5.", "4."],
        &["10", "5", "4"],
    );
}

#[test]
fn forward_item_value_and_counter_set() {
    check(
        "<ol><li></li><li value=7></li><li></li></ol>",
        &["1.", "7.", "8."],
        &["1", "7", "8"],
    );
    check(
        "<ol start=4><li></li><li value=9></li><li></li></ol>",
        &["4.", "9.", "10."],
        &["4", "9", "10"],
    );
    check(
        r#"<ol><li></li>
          <li style="counter-set:list-item 7"></li><li></li></ol>"#,
        &["1.", "7.", "8."],
        &["1", "7", "8"],
    );
}

#[test]
fn list_element_counter_properties_do_not_change_markers() {
    check(
        r#"<ol style="counter-reset:list-item 20"><li></li><li></li></ol>"#,
        &["1.", "2."],
        &["21", "22"],
    );
    check(
        r#"<ol reversed style="counter-reset:list-item 20"><li></li><li></li></ol>"#,
        &["2.", "1."],
        &["19", "18"],
    );
    check(
        r#"<ol style="counter-increment:list-item 5"><li></li><li></li></ol>"#,
        &["1.", "2."],
        &["6", "7"],
    );
    check(
        r#"<ol style="counter-set:list-item 5"><li></li><li></li></ol>"#,
        &["1.", "2."],
        &["6", "7"],
    );
}

#[test]
fn non_item_elements_in_a_list() {
    check(
        r#"<ol><li></li>
          <div style="counter-increment:list-item 5"></div><li></li></ol>"#,
        &["1.", "2."],
        &["1", "7"],
    );
}

#[test]
fn list_item_with_its_own_reset_does_not_increment_the_counter() {
    check(
        r#"<ol><li></li>
          <li style="counter-reset:list-item 30"></li><li></li></ol>"#,
        &["1.", "2.", "3."],
        &["1", "1.31", "1.32"],
    );
    check(
        r#"<ol><li></li>
          <div style="counter-reset:list-item 30"><li></li></div><li></li></ol>"#,
        &["1.", "2.", "3."],
        &["1", "1.31", "1.32"],
    );
}

#[test]
fn item_value_and_counter_properties_override_in_order() {
    check(
        r#"<ol><li value=3 style="counter-set:list-item 8"></li><li></li></ol>"#,
        &["8.", "9."],
        &["8", "9"],
    );
    check(
        r#"<ol><li value=3 style="counter-increment:list-item 4"></li><li></li></ol>"#,
        &["3.", "4."],
        &["3", "4"],
    );
}

#[test]
fn display_list_item_without_an_li_tag_gets_a_marker_only() {
    check(
        "<ol><li></li><div class=i value=9></div><li></li></ol>",
        &["1.", "2.", "3."],
        &["1", "2", "3"],
    );
    check(
        "<div><div class=i></div><div><div class=i></div></div></div>",
        &["1.", "1."],
        &["1", "2"],
    );
}

#[test]
fn hidden_and_non_item_elements_are_skipped() {
    check(
        r#"<ol reversed><li></li>
          <li style="display:none"></li><li></li></ol>"#,
        &["2.", "1."],
        &["2", "1"],
    );
    check(
        r#"<ol reversed><li></li>
          <li style="display:block"></li><li></li></ol>"#,
        &["2.", "1."],
        &["2", "2", "1"],
    );
}

#[test]
fn start_and_value_attributes_follow_html_integer_parsing() {
    check(
        r#"<ol start=x>
          <li value="4x"></li><li value=" 6"></li><li value=-3></li></ol>"#,
        &["4.", "6.", "-3."],
        &["4", "6", "-3"],
    );
}

#[test]
fn pseudo_element_list_items_take_a_number() {
    check(
        r#"<style>li::after{display:list-item;content:"P"}</style>
          <ol><li></li><li></li></ol>"#,
        &["1.", "2.", "3.", "4."],
        &["1", "3"],
    );
    check(
        r#"<style>li::after{display:list-item;content:"P"}</style>
          <ol reversed><li></li><li></li></ol>"#,
        &["4.", "3.", "2.", "1."],
        &["2", "0"],
    );
}

#[test]
fn list_item_reset_adds_to_the_step_only_with_an_increment() {
    for (attributes, markers) in [
        (
            r#"style="counter-reset:list-item 10;counter-increment:list-item""#,
            ["1.", "12.", "13."],
        ),
        (
            r#"style="counter-reset:list-item 10;counter-increment:list-item 5""#,
            ["1.", "16.", "17."],
        ),
        (
            r#"style="counter-reset:list-item 10;counter-increment:x""#,
            ["1.", "2.", "3."],
        ),
        (
            r#"value=7 style="counter-reset:list-item 10;counter-increment:list-item""#,
            ["1.", "7.", "8."],
        ),
    ] {
        let dom = setup(&format!(
            "<ol><li></li><li {attributes}></li><li></li></ol>"
        ));
        assert_eq!(marker_texts(&dom), markers, "{attributes}");
    }
}
