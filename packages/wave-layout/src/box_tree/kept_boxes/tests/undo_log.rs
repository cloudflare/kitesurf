// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Layouts with no mark that a rollback can reach keep no undo log.

use super::*;

#[test]
fn nested_blocks_keep_no_undo_log() {
    let body = "<div><div><div><div>hello <span>there</span></div></div></div></div>";
    let page = Page::new("", body);
    let tree = page.engine.fragments();
    assert_eq!(
        tree.inline_log_peak(),
        0,
        "the log grew while no mark was open"
    );
}

#[test]
fn a_block_laid_out_again_beside_a_float_keeps_its_node_lookups() {
    let css = "body{width:200px} .f{float:left;width:50px;height:20px} \
        .bfc{overflow:hidden;min-width:300px}";
    let body = "<div style='height:1px'></div><div class='f'></div>\
        <div class='bfc'>hello <b>world</b></div>";
    let page = Page::new(css, body);
    let block = page.select(".bfc")[0];
    let bold = page.select(".bfc b")[0];
    let tree = page.engine.fragments();
    assert!(tree.inline_log_peak() > 0, "the open mark logged nothing");
    assert!(
        !tree.fragments_for_node(block).is_empty(),
        "the block has no fragment"
    );
    let bold_fragment = tree.inline_fragment_for_node(bold);
    assert!(bold_fragment.is_some(), "the bold box has no fragment");
    assert!(
        bold_fragment.and_then(|id| tree.get(id)).is_some(),
        "the bold lookup points at a freed fragment"
    );
    let text = page.doc.links(block).and_then(|links| links.first_child());
    let text = text.expect("a text node");
    let inline = tree.inline_fragment_for_node(text);
    let inline = inline.expect("the text node is not registered");
    assert!(
        tree.get(inline).is_some(),
        "the lookup points at a freed fragment"
    );
}
