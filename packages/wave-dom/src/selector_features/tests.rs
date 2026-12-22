// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::LocalName;

use super::SelectorFeatures;
use crate::stylo_bridge::{reset_restyle_count, restyle_count};
use crate::{Document, NamespaceId};

/// A resolved document, because the first resolution turns on the selectors that are behind a
/// preference.
fn resolved(html: &str) -> Document {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    doc
}

#[test]
fn only_selectors_count() {
    let doc = resolved("<!doctype html><p>x</p>");
    let nothing = SelectorFeatures::default();
    let sibling = SelectorFeatures {
        has_sibling: true,
        ..nothing
    };
    let relative = SelectorFeatures {
        has_relative: true,
        ..nothing
    };
    for (css, expected) in [
        ("a{width:calc(1px + 2px)}", nothing),
        ("a{background:url(data:image/png;base64,a+b~c)}", nothing),
        ("a::before{content:'a + b ~ c :has(d)'}", nothing),
        ("/* a + b:has(c) */a{color:red}", nothing),
        ("@media (width > calc(1px + 1px)){a{color:red}}", nothing),
        ("@supports (width:calc(1px + 1px)){a{color:red}}", nothing),
        ("a[title='b + c']{color:red}", nothing),
        ("li:nth-child(2n + 1){color:red}", nothing),
        ("li:first-child,li:last-of-type{color:red}", nothing),
        ("li:nth-child(2 of .a){color:red}", sibling),
        ("a + b{color:red}", sibling),
        ("a~b{color:red}", sibling),
        ("a + b c{color:red}", sibling),
        ("p :is(a ~ b){color:red}", sibling),
        ("p:not(a + b){color:red}", sibling),
        ("@media print{a + b{color:red}}", sibling),
        ("@supports (no:way){a + b{color:red}}", sibling),
        ("@scope (a + b){p{color:red}}", sibling),
        (".a{color:red;& + .b{color:red}}", sibling),
        (".a{+ .b{color:red}}", sibling),
        ("a:has(b){color:red}", relative),
        ("p :is(a:has(b)){color:red}", relative),
        (".a{&:has(b){color:red}}", relative),
    ] {
        let sheet = doc.build_stylesheet(css, None, None);
        assert_eq!(doc.selector_features(&sheet), expected, "{css}");
    }
}

/// An element without a style has no snapshot, so a change of it marks by hand what it can reach.
/// Scripts do that a lot, in menus and dialogs that are not open.
#[test]
fn a_plus_in_a_value_does_not_restyle_the_siblings_of_a_hidden_change() {
    let rows = "<p>row</p>".repeat(100);
    let mut doc = resolved(&format!(
        "<!doctype html><style>p{{width:calc(1px + 2px)}}</style>\
         <div style='display:none'><b id=in>x</b></div>{rows}"
    ));
    let node = doc.get_element_by_id("in").expect("the hidden element");
    reset_restyle_count();
    let class = LocalName::from("class");
    assert!(doc.set_attr(node, class, NamespaceId::None, None, "on"));
    doc.resolve_styles();
    let count = restyle_count();
    assert!(count < 10, "restyled {count} elements");
}
