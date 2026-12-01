// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Lists 3 negative controls for counter scope, marker positioning, and
//! counter-style content. The WPT cases themselves are covered by
//! `css/css-lists/counters-scope-*`, `counter-*`, `marker-*`, and the
//! `inline-list` tests.

use crate::DomHandle;
use blitz_dom::node::ListItemLayoutPosition;

fn setup(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

/// Counter values rendered by `::before` as `[n]`, in document order.
fn counter_values(dom: &DomHandle) -> Vec<i32> {
    let text = dom.debug_dump_inline_layouts();
    let mut values = Vec::new();
    let mut rest = text.as_str();
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            break;
        };
        if let Ok(value) = after_open[..close].parse::<i32>() {
            values.push(value);
        }
        rest = &after_open[close + 1..];
    }
    values
}

fn list_item_layout<'a>(
    dom: &DomHandle,
    doc: &'a blitz_dom::BaseDocument,
    selector: &str,
) -> Option<&'a blitz_dom::node::ListItemLayout> {
    // `query_selector` reports "no match" as -1 rather than an error.
    let external = u32::try_from(dom.query_selector(selector).ok()?).ok()?;
    let id = dom.resolve_node_id(external)?;
    doc.get_node(id)?.element_data()?.list_item_data()
}

fn marker_position(dom: &DomHandle, selector: &str) -> Option<ListItemLayoutPosition> {
    let doc = dom.doc.borrow();
    list_item_layout(dom, doc.as_ref(), selector).map(|layout| layout.position.clone())
}

/// Negative control: without an ancestor counter, a `counter-reset` is
/// sibling-scoped and stays visible to the following siblings.
const SIBLING_RESET_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  .s { counter-increment: c; }
  .s::before { content: "[" counter(c) "]"; }
</style></head><body>
  <span class="s" style="counter-reset: c 5"></span>
  <span class="s"></span>
  <span class="s"></span>
</body></html>"#;

#[test]
fn sibling_counter_reset_is_visible_to_following_siblings() {
    let dom = setup(SIBLING_RESET_PAGE);
    assert_eq!(counter_values(&dom), vec![6, 7, 8]);
}

/// Negative control: an ordinary reversed list still counts 3, 2, 1.
const REVERSED_OL_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  li::before { content: "[" counter(list-item) "]"; }
</style></head><body>
<ol reversed><li>a</li><li>b</li><li>c</li></ol>
</body></html>"#;

#[test]
fn ordinary_reversed_ol_counts_down() {
    let dom = setup(REVERSED_OL_PAGE);
    assert_eq!(counter_values(&dom), vec![3, 2, 1]);
}

/// Negative control: an ordinary ordered list counts 1, 2, 3.
const PLAIN_OL_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  li::before { content: "[" counter(list-item) "]"; }
</style></head><body>
<ol><li>a</li><li>b</li><li>c</li></ol>
</body></html>"#;

#[test]
fn plain_ol_counts_up() {
    let dom = setup(PLAIN_OL_PAGE);
    assert_eq!(counter_values(&dom), vec![1, 2, 3]);
}

/// The same predefined systems in `counter()` content go through the counter
/// pass's formatter.
const COUNTER_CONTENT_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  .n::before { content: "[" counter(c, armenian) "]"; }
  #box { counter-reset: c 1; }
</style></head><body>
<div id="box"><span class="n"></span></div>
</body></html>"#;

#[test]
fn predefined_counter_styles_format_counter_content() {
    let dom = setup(COUNTER_CONTENT_PAGE);
    assert!(
        dom.debug_dump_inline_layouts().contains("Ա"),
        "counter(c, armenian) renders the Armenian symbol"
    );
}

/// Negative control: a block list item keeps its outside marker.
const BLOCK_LIST_ITEM_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  li { list-style-position: outside; }
</style></head><body>
<ul><li id="a">x</li></ul>
</body></html>"#;

#[test]
fn block_list_item_keeps_an_outside_marker() {
    let dom = setup(BLOCK_LIST_ITEM_PAGE);
    assert!(matches!(
        marker_position(&dom, "#a"),
        Some(ListItemLayoutPosition::Outside { .. })
    ));
}

/// Negative control for the subtree scope: a list item's reset inside a
/// wrapper is popped when the wrapper closes, so the wrapper's following
/// sibling resumes the outer list's counter.
const WRAPPED_LIST_ITEM_RESET_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  li::before { content: "[" counter(list-item) "]"; }
</style></head><body>
<ol><div><li style="counter-reset: list-item 10"></li></div><li></li></ol>
</body></html>"#;

#[test]
fn wrapped_list_item_reset_pops_with_its_wrapper() {
    let dom = setup(WRAPPED_LIST_ITEM_RESET_PAGE);
    assert_eq!(counter_values(&dom), vec![11, 1]);
}
