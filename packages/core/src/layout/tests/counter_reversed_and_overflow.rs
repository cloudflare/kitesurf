// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Lists 3 counter edge cases: the auto start of a reversed() reset on a
//! list-item origin, and increments that overflow i32.

use crate::DomHandle;

fn setup(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

/// Counter values rendered by `::before` in document order.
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

/// css-lists 3 §4.4.2: the origin's own implicit list-item increment counts
/// toward the auto start when the origin is itself a list item. Six following
/// list items therefore number 6 down to 1, with the origin on 7.
const REVERSED_ORIGIN_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  .item::before { content: "[" counter(list-item) "] "; }
</style></head><body>
<div class="item" style="display:list-item; counter-reset: reversed(list-item)"></div>
<div class="item" style="display:list-item"></div>
<div class="item" style="display:list-item"></div>
<div class="item" style="display:list-item"></div>
<div class="item" style="display:list-item"></div>
<div class="item" style="display:list-item"></div>
<div class="item" style="display:list-item"></div>
</body></html>"#;

#[test]
fn reversed_reset_on_a_list_item_origin_counts_its_own_increment() {
    let dom = setup(REVERSED_ORIGIN_PAGE);
    assert_eq!(counter_values(&dom), vec![7, 6, 5, 4, 3, 2, 1]);
}

/// Negative control: the origin is an <ol>, not a list item, so counting the
/// origin's implicit increment must stay inert and the list still ends on 1.
const OL_REVERSED_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  li::before { content: "[" counter(list-item) "] "; }
</style></head><body>
<ol reversed><li>a</li><li>b</li><li>c</li></ol>
</body></html>"#;

#[test]
fn ol_reversed_still_numbers_from_the_end() {
    let dom = setup(OL_REVERSED_PAGE);
    assert_eq!(counter_values(&dom), vec![3, 2, 1]);
}

/// 2100000000 + 50000000 overflows i32, so the third step keeps 2100000000
/// instead of clamping to i32::MAX.
const OVERFLOW_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  #box { counter-reset: c 2000000000; }
  .step { counter-increment: c 50000000; }
  .step::before { content: "[" counter(c) "] "; }
</style></head><body>
<div id="box"><p class="step">a</p><p class="step">b</p><p class="step">c</p></div>
</body></html>"#;

#[test]
fn overflowing_increment_leaves_the_counter_unchanged() {
    let dom = setup(OVERFLOW_PAGE);
    assert_eq!(
        counter_values(&dom),
        vec![2_050_000_000, 2_100_000_000, 2_100_000_000]
    );
}

/// -2100000000 + -50000000 underflows i32, so the third step keeps
/// -2100000000 instead of clamping to i32::MIN.
const UNDERFLOW_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  #box { counter-reset: c -2000000000; }
  .step { counter-increment: c -50000000; }
  .step::before { content: "[" counter(c) "] "; }
</style></head><body>
<div id="box"><p class="step">a</p><p class="step">b</p><p class="step">c</p></div>
</body></html>"#;

#[test]
fn underflowing_increment_leaves_the_counter_unchanged() {
    let dom = setup(UNDERFLOW_PAGE);
    assert_eq!(
        counter_values(&dom),
        vec![-2_050_000_000, -2_100_000_000, -2_100_000_000]
    );
}

/// Negative controls: increments that stay inside i32 keep accumulating,
/// both near the boundary (2000000000 + 50000000) and at ordinary values.
const IN_RANGE_PAGE: &str = r#"<!DOCTYPE html><html><head><style>
  #big { counter-reset: c 2000000000; }
  #big .step { counter-increment: c 50000000; }
  #big .step::before { content: "[" counter(c) "] "; }
  #small { counter-reset: n 0; }
  #small .step { counter-increment: n 1; }
  #small .step::before { content: "[" counter(n) "] "; }
</style></head><body>
<div id="big"><p class="step">a</p></div>
<div id="small"><p class="step">a</p><p class="step">b</p><p class="step">c</p></div>
</body></html>"#;

#[test]
fn in_range_increments_still_accumulate() {
    let dom = setup(IN_RANGE_PAGE);
    assert_eq!(counter_values(&dom), vec![2_050_000_000, 1, 2, 3]);
}
