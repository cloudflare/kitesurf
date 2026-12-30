// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;

const XHTML: &str = "http://www.w3.org/1999/xhtml";
const SVG: &str = "http://www.w3.org/2000/svg";

fn node_id(dom: &DomHandle, selector: &str) -> u32 {
    u32::try_from(dom.query_selector(selector).expect("selector parses")).expect("node id")
}

#[test]
fn imported_subtree_uses_the_destination_name_table() {
    let source = DomHandle::new(
        "<!doctype html><x-thing><svg><foreignObject><div>t</div></foreignObject></svg></x-thing>",
        "https://example.test/",
    );
    let source_root = node_id(&source, "x-thing");
    // The destination names these tags in another order and lacks the custom one.
    let dest = DomHandle::new(
        "<!doctype html><p><span><em></em></span></p>",
        "https://example.test/",
    );
    let copied = dest.import_subtree(&source, source_root);
    assert_eq!(copied.len(), 4);
    assert_eq!(
        dest.element_name(copied[0]),
        Some(vec![
            XHTML.to_string(),
            String::new(),
            "x-thing".to_string()
        ])
    );
    assert_eq!(
        dest.element_name(copied[1]),
        Some(vec![SVG.to_string(), String::new(), "svg".to_string()])
    );
    assert_eq!(
        dest.element_name(copied[2]),
        Some(vec![
            SVG.to_string(),
            String::new(),
            "foreignObject".to_string()
        ])
    );
    assert_eq!(
        dest.element_name(copied[3]),
        Some(vec![XHTML.to_string(), String::new(), "div".to_string()])
    );
    assert_eq!(
        dest.outer_html(copied[0]),
        "<x-thing><svg><foreignObject><div>t</div></foreignObject></svg></x-thing>"
    );
    let body = node_id(&dest, "body");
    assert!(dest.append_child_node(body, copied[0]));
    assert_eq!(node_id(&dest, "x-thing"), copied[0]);
    assert_eq!(node_id(&dest, "foreignObject"), copied[2]);
}
