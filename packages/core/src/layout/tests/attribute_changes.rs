// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Attributes that change the boxes of a page that is already laid out. Layout reads most of them
//! itself, and no computed style tells that they changed.

use crate::test_support::query_selector_id;
use crate::DomHandle;

const CASES: &[(&str, &str, &str)] = &[
    (TABLE, "colspan", "2"),
    (TABLE, "rowspan", "2"),
    (
        "<table><tr><th id=x ATTR>a<th>b<tr><td>cc<td>dd<td>e</table>",
        "colspan",
        "2",
    ),
    ("<table id=x ATTR><tr><td>a</table>", "cellpadding", "9"),
    (
        "<table id=x ATTR><tr><td>a<td>b</table>",
        "cellspacing",
        "9",
    ),
    (SELECT, "size", "3"),
    (SELECT, "multiple", ""),
    (
        "<select size=4><optgroup id=x ATTR><option>a</select>",
        "label",
        "group",
    ),
    ("<input id=x ATTR>", "type", "checkbox"),
    ("<input id=x ATTR>", "size", "40"),
    ("<input id=x type=submit ATTR>", "value", "a longer label"),
    ("<input id=x type=image ATTR>", "alt", "a longer label"),
    ("<textarea id=x ATTR></textarea>", "rows", "5"),
    ("<textarea id=x ATTR></textarea>", "cols", "40"),
    ("<object id=x ATTR>fallback</object>", "data", "data:,"),
    ("<object id=x ATTR></object>", "type", "image/png"),
    ("<canvas id=x ATTR></canvas>", "width", "90"),
    ("<canvas id=x ATTR></canvas>", "height", "90"),
    ("<svg id=x height=9 ATTR></svg>", "width", "90"),
    (
        "<fieldset><legend id=x ATTR>a</legend>b</fieldset>",
        "align",
        "right",
    ),
    (
        "<details id=x ATTR><summary>a</summary>b</details>",
        "open",
        "",
    ),
    ("<img id=x ATTR>", "alt", "a picture"),
    ("<img id=x ATTR>", "title", "a picture"),
    (LIST, "start", "9"),
    (LIST, "reversed", ""),
    (LIST, "type", "a"),
    ("<ul id=x ATTR><li>a</ul>", "type", "square"),
    ("<ol><li id=x ATTR>a<li>b</ol>", "value", "7"),
    ("<ol><li id=x ATTR>a<li>b</ol>", "type", "A"),
    // No rule here uses `:lang()`, so only layout reads this one. Japanese and Chinese can break
    // a line before a wave dash, other languages cannot.
    (
        "<div id=x ATTR><p style='width:1px'>\u{3042}\u{301c}\u{3044}</p></div>",
        "lang",
        "ja",
    ),
];
const TABLE: &str = "<table><tr><td id=x ATTR>a<td>b<tr><td>cc<td>dd<td>e</table>";
const SELECT: &str = "<select id=x ATTR><option>a<option>b<option>c</select>";
const LIST: &str = "<ol id=x ATTR><li>a<li>b</ol>";

fn page(body: &str, attribute: &str) -> DomHandle {
    let body = body.replace("ATTR", attribute);
    let html = format!(
        "<!doctype html><style>body{{margin:0;font:16px/20px monospace}}\
         legend{{text-align:left}}</style>{body}<p id=after>after</p>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(500, 400);
    dom.resolve_layout();
    dom
}

/// What the page shows, and where the element and the text after it are. Pages with the same
/// markup number their nodes alike, so the bytes can be compared.
fn view(dom: &DomHandle) -> (Vec<u8>, [Vec<(f32, f32, f32, f32)>; 2]) {
    let rects = ["#x", "#after"].map(|id| dom.test_client_rects(query_selector_id(dom, id)));
    (dom.render_scene(0, 0, 0, 0, false, true), rects)
}

#[test]
fn an_attribute_that_changes_after_a_layout_changes_the_boxes() {
    let mut failures = Vec::new();
    for &(body, name, value) in CASES {
        let live = page(body, "");
        let plain = view(&live);
        let fresh = view(&page(body, &format!("{name}='{value}'")));
        assert!(fresh != plain, "{name} shows in {body}");
        let node = query_selector_id(&live, "#x");
        assert!(live.set_attribute(node, name, value));
        live.resolve_layout();
        if view(&live) != fresh {
            failures.push(format!("set {name}: {body}"));
        }
        assert!(live.remove_attribute(node, name));
        live.resolve_layout();
        if view(&live) != plain {
            failures.push(format!("removed {name}: {body}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
