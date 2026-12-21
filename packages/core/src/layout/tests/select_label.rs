// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A select paints its label from control state, so the page's own DOM stays as written.

use crate::DomHandle;

fn select_html(dom: &DomHandle) -> String {
    let ids = dom.query_selector_all("body").expect("valid selector");
    dom.inner_html(ids[0] as u32)
}

#[test]
fn labels_do_not_add_text_to_the_document() {
    for body in [
        "<select><option selected>A</option></select>",
        "<select size=\"2\">\n<option selected=\"\">A</option>\n</select>",
    ] {
        let dom = DomHandle::new(
            &format!("<!DOCTYPE html><body>{body}</body>"),
            "https://test.example/",
        );
        dom.resolve_layout();
        let before = select_html(&dom);
        assert_eq!(before.matches('A').count(), 1, "{before}");
        assert_eq!(before.matches('\n').count(), body.matches('\n').count());

        let select = dom.query_selector_all("select").expect("valid selector")[0] as u32;
        assert!(dom.set_select_label(select, Some("B".to_owned())));
        assert_eq!(select_html(&dom), before);
        assert!(dom.set_select_label(select, None));
        assert_eq!(select_html(&dom), before);
    }
}
