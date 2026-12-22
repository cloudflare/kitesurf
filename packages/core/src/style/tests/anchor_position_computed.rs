// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;

#[test]
fn anchor_placed_box_reports_zero_auto_insets() {
    let dom = DomHandle::new(
        r#"<html><head><style>
         #cb { position: relative; width: 200px; height: 200px; }
         #a { anchor-name: --a; position: absolute; left: 40px; top: 10px;
              width: 40px; height: 20px; }
         #t { position: absolute; position-anchor: --a; position-area: bottom right;
              inset: auto; }
         #u { position: absolute; position-anchor: --a; position-area: bottom right;
              inset: 10px; }
         </style></head><body>
         <div id=cb><div id=a></div><div id=t></div><div id=u></div></div>
         </body></html>"#,
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let t = dom.query_selector("#t").unwrap_or(-1) as u32;
    let u = dom.query_selector("#u").unwrap_or(-1) as u32;
    assert_eq!(dom.computed_style_value(t, "top").as_deref(), Some("0px"));
    assert_eq!(dom.computed_style_value(t, "left").as_deref(), Some("0px"));
    assert_eq!(dom.computed_style_value(u, "top").as_deref(), Some("10px"));
}
