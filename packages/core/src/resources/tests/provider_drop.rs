// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;
use std::sync::Arc;

const PAGE: &str = r##"<!DOCTYPE html>
<html><head>
<link rel="stylesheet" href="https://test.example/a.css">
</head><body>
<img src="https://test.example/a.png">
</body></html>"##;

#[test]
fn dropping_a_page_releases_its_net_provider() {
    let dom = DomHandle::new(PAGE, "https://test.example/");
    assert!(
        dom.net_provider.pending_request_count() > 0,
        "page has pending requests"
    );
    let weak = Arc::downgrade(&dom.net_provider);
    drop(dom);
    assert!(weak.upgrade().is_none(), "provider must drop with the page");
}

#[test]
fn a_cloned_document_keeps_its_pending_requests() {
    let dom = DomHandle::new(PAGE, "https://test.example/");
    let pending = dom.net_provider.pending_request_count();
    assert!(pending > 0);
    let weak = Arc::downgrade(&dom.net_provider);
    let doc = dom.doc.clone();
    drop(dom);
    let provider = weak
        .upgrade()
        .expect("cloned document keeps provider alive");
    assert_eq!(provider.pending_request_count(), pending);
    drop(provider);
    drop(doc);
    assert!(
        weak.upgrade().is_none(),
        "last document drop releases provider"
    );
}

#[test]
fn a_late_delivery_after_drop_does_nothing() {
    let dom = DomHandle::new(PAGE, "https://test.example/");
    let provider = dom.net_provider.clone();
    let weak = Arc::downgrade(&provider);
    assert!(provider.pending_request_count() > 0);
    drop(dom);
    assert!(weak.upgrade().is_some(), "test still holds the provider");
    assert_eq!(
        provider.pending_request_count(),
        0,
        "pending requests clear with the page"
    );
    assert!(!crate::resources::net::deliver_bytes(
        &provider,
        1,
        vec![1],
        0,
        None
    ));
    drop(provider);
    assert!(weak.upgrade().is_none());
}
