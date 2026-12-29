// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use html5ever::local_name;
use wave_dom::{Document, NamespaceId};

use crate::wave_doc::WaveDoc;

pub(super) fn offline_document(html: &str) -> WaveDoc {
    crate::style::cssom::init_style_prefs();
    let base = url::Url::parse("https://template.test/").expect("base url parses");
    let dom = Document::parse_html_parts_deferred(
        &[html],
        base,
        wave_dom::Viewport {
            width: 1280.0,
            height: 720.0,
            hidpi_scale: 1.0,
        },
        true,
    );
    let fonts = wave_text::fonts::FontRegistry::new();
    let mut doc = WaveDoc::from_document(dom, fonts);
    doc.scan_initial_resources();
    doc.handle_messages();
    doc
}

#[test]
fn template_images_stay_inert_until_inserted_into_the_document() {
    const TEMPLATE_URL: &str = "https://template.test/template.png";
    const UPDATED_URL: &str = "https://template.test/updated.png";
    const FRAGMENT_URL: &str = "https://template.test/fragment.png";
    let mut doc = offline_document(&format!(
        r#"<template><img src="{TEMPLATE_URL}"></template>"#
    ));

    let mut template_id = None;
    let mut image_id = None;
    for (id, _) in doc.iter_nodes() {
        if let Some(element) = doc.element(id) {
            match &**doc.tag_name(element) {
                "template" => template_id = Some(id),
                "img" => image_id = Some(id),
                _ => {}
            }
        }
    }
    let template_id = template_id.expect("parsed template exists");
    let image_id = image_id.expect("parsed template image exists");

    assert!(
        doc.is_in_document(template_id),
        "template element must remain connected"
    );
    assert!(
        doc.pending_image_nodes(TEMPLATE_URL).is_empty(),
        "parsing template contents must not start an image request"
    );

    doc.set_attr(
        image_id,
        local_name!("src"),
        NamespaceId::None,
        None,
        UPDATED_URL,
    );
    assert!(
        doc.pending_image_nodes(UPDATED_URL).is_empty(),
        "changing a template image's src must not start a request"
    );

    let fragment = doc.create_element(
        html5ever::LocalName::from("#document-fragment"),
        NamespaceId::Html,
        None,
    );
    doc.append_child(fragment, image_id);
    doc.set_attr(
        image_id,
        local_name!("src"),
        NamespaceId::None,
        None,
        FRAGMENT_URL,
    );
    assert!(
        doc.pending_image_nodes(FRAGMENT_URL).is_empty(),
        "changing a template image's src in its content fragment must not start a request"
    );

    let root = doc.root();
    doc.append_child(root, image_id);
    assert_eq!(
        doc.pending_image_nodes(FRAGMENT_URL),
        [image_id],
        "inserting the image into the document must start its request"
    );
}

#[test]
fn inserting_a_detached_template_keeps_its_contents_inert() {
    const IMAGE_URL: &str = "https://template.test/detached.png";
    let mut doc = offline_document("");

    let root = doc.root();
    let host = doc.create_element(local_name!("div"), NamespaceId::Html, None);
    assert!(doc.set_inner_html(
        host,
        &format!(r#"<template><p><img src="{IMAGE_URL}"></p></template>"#)
    ));
    doc.append_child(root, host);

    assert!(
        doc.pending_image_nodes(IMAGE_URL).is_empty(),
        "inserting a subtree must not start requests for its template contents"
    );
}
