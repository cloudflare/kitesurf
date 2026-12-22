// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Lists 3 negative controls for counter scope, `reversed()` auto-start
//! prescan, and predefined counter styles. The WPT cases are covered by
//! `css/css-lists/counters-scope-001`, `li-value-reversed-006d`,
//! `li-value-reversed-024`, and `counter-set-001`.

#![cfg(test)]

use crate::{test_support::query_selector_id, DomHandle};

fn setup(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

/// Text rendered between `[` and `]` by pseudo content, in document order.
/// The tests put every value they care about inside these markers.
fn bracketed_texts(dom: &DomHandle) -> Vec<String> {
    let dump = dom.debug_dump_inline_layouts();
    let mut out = Vec::new();
    let mut rest = dump.as_str();
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            break;
        };
        out.push(after_open[..close].to_string());
        rest = &after_open[close + 1..];
    }
    out
}

/// Numeric counter values rendered by `::before`/`::after`, in document order.
fn counter_values(dom: &DomHandle) -> Vec<i32> {
    bracketed_texts(dom)
        .iter()
        .filter_map(|text| text.parse::<i32>().ok())
        .collect()
}

#[test]
fn reset_without_an_ancestor_scope_lives_for_following_siblings() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          .reset { counter-reset: c 5; }
          .c::before { content: "[" counter(c) "]"; }
        </style></head><body><div>
          <span class="reset"><span class="c"></span></span>
          <span class="c"></span>
        </div></body></html>"#,
    );
    // Negative control for the subtree rule: with no ancestor counter in
    // scope, the reset stays sibling-scoped and the following sibling sees
    // it too.
    assert_eq!(counter_values(&dom), vec![5, 5]);
}

#[test]
fn before_reset_inside_an_outer_scope_ends_with_the_pseudo() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          .parent { counter-reset: c 1; }
          .c::before { content: "[" counter(c) "]"; }
          .one::before { counter-reset: c 9; }
        </style></head><body><div class="parent">
          <span class="one c"><span class="c"></span></span>
          <span class="c"></span>
        </div></body></html>"#,
    );
    assert_eq!(counter_values(&dom), vec![9, 1, 1]);
}

#[test]
fn an_increment_after_a_closed_pseudo_scope_reaches_the_outer_counter() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          .outer { counter-reset: c 2; }
          .own::before { counter-reset: c 5; content: "[" counter(c) "]"; }
          .show::before { content: "[" counter(c) "]"; }
          .next::before { counter-increment: c; content: "[" counter(c) "]"; }
        </style></head><body>
          <div class="outer">
            <div class="own"><i class="show"></i><i class="next"></i></div><i class="next"></i>
          </div>
        </body></html>"#,
    );
    assert_eq!(counter_values(&dom), vec![5, 2, 3, 4]);
}

#[test]
fn after_reset_is_scoped_to_the_pseudo() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          .parent { counter-reset: c 1; }
          .c::before { content: "[" counter(c) "]"; }
          .one::after { counter-reset: c 9; content: "[" counter(c) "]"; }
        </style></head><body><div class="parent">
          <span class="one"></span>
          <span class="c"></span>
        </div></body></html>"#,
    );
    // The ::after reset (9) must not leak to the element's following
    // sibling, which still sees the parent's 1.
    assert_eq!(counter_values(&dom), vec![9, 1]);
}

#[test]
fn implicit_counter_is_scoped_to_the_creating_element() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          .step { counter-increment: n 1; }
          .step::before { content: "[" counter(n) "]"; }
        </style></head><body>
          <div><span class="step"></span><span class="step"></span></div>
          <div><span class="step"></span></div>
        </body></html>"#,
    );
    // counter-set/increment create a missing counter at the creating
    // element's depth: increments in one parent accumulate (1, 2), but the
    // next parent starts a fresh counter instead of continuing at 3.
    assert_eq!(counter_values(&dom), vec![1, 2, 1]);
}

#[test]
fn reversed_prescan_stops_at_a_real_list_item_reset() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          .item::before { content: "[" counter(list-item) "]"; }
        </style></head><body><div>
          <div class="item" style="display:list-item; counter-reset: reversed(list-item)"></div>
          <ol style="counter-reset: list-item 3">
            <li style="counter-increment: list-item -2"></li>
            <li style="counter-increment: list-item -2"></li>
          </ol>
        </div></body></html>"#,
    );
    // Negative control: a following reset that does mention list-item still
    // shadows the prescan, so only the origin's own -1 counts and it lands
    // on 1.
    assert_eq!(counter_values(&dom), vec![1]);
}

#[test]
fn reversed_without_an_author_reset_still_counts_down() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          li::before { content: "[" counter(list-item) "]"; }
        </style></head><body>
          <ol reversed><li>a</li><li>b</li><li>c</li></ol>
        </body></html>"#,
    );
    // Negative control for the author-reset rule: without an author reset
    // the HTML reversed attribute still drives the auto-start.
    assert_eq!(counter_values(&dom), vec![3, 2, 1]);
}

#[test]
fn predefined_counter_styles_render() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          .a::before { content: "[" counter(c, armenian) "]"; }
          .b::before { content: "[" counter(c, georgian) "]"; }
          .g::before { content: "[" counter(c, lower-greek) "]"; }
          .arm::before { content: "[" counter(c, armenian) "]"; }
          .geo::before { content: "[" counter(c, georgian) "]"; }
          .ga::before { content: "[" counter(c, lower-greek) "]"; }
        </style></head><body>
          <div class="a" style="counter-reset: c 1"></div>
          <div class="b" style="counter-reset: c 2"></div>
          <div class="g" style="counter-reset: c 24"></div>
          <div class="arm" style="counter-reset: c 11"></div>
          <div class="geo" style="counter-reset: c 10"></div>
          <div class="ga" style="counter-reset: c 25"></div>
        </body></html>"#,
    );
    // armenian 1 = Ա, 11 = ԺԱ; georgian 2 = ბ, 10 = ი; lower-greek 24 = ω
    // and 25 = αα (bijective base 24 over the 24 minuscules).
    assert_eq!(bracketed_texts(&dom), vec!["Ա", "ბ", "ω", "ԺԱ", "ი", "αα"]);
}

#[test]
fn out_of_range_counter_styles_fall_back_to_decimal() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          .over::before { content: "[" counter(c, armenian) "]"; }
          .under::before { content: "[" counter(c, lower-greek) "]"; }
        </style></head><body>
          <div class="over" style="counter-reset: c 10000"></div>
          <div class="under" style="counter-reset: c 0"></div>
        </body></html>"#,
    );
    // Negative control: armenian's range is 1..9999 and lower-greek is
    // alphabetic (>= 1), so values outside them render as decimal.
    assert_eq!(bracketed_texts(&dom), vec!["10000", "0"]);
}

#[test]
fn shadow_trees_count_and_quote_in_flat_tree_order() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><head><style>
          body { counter-reset: c; quotes: "a" "z" "b" "y"; }
          #host::before, p::before {
            counter-increment: c; content: "[" attr(id) counter(c) open-quote "]";
          }
          #host::after, p::after {
            counter-increment: c; content: "[" attr(id) counter(c) close-quote "]";
          }
        </style></head><body><div id="host">
          <p id="last" slot="two"></p><p id="first" slot="one"></p><p id="lost" slot="none"></p>
        </div></body></html>"#,
        "https://test.example/",
    );
    let host = query_selector_id(&dom, "#host");
    let root = dom.attach_shadow(host, "open") as u32;
    for name in ["one", "two"] {
        let slot = dom.create_element("slot");
        assert!(dom.set_attribute(slot, "name", name));
        assert!(dom.append_child_node(root, slot));
    }
    // DOM order would number `last` before `first`, and an unassigned child, which has no
    // boxes, must not count at all.
    assert_eq!(
        bracketed_texts(&dom),
        ["host1a", "first2b", "first3y", "last4b", "last5y", "host6z"]
    );
}
